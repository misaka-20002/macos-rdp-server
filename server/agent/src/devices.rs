//! What the client shares with this desktop besides picture and input. The work is done by the code of macrdp, each
//! device on threads of its own; this connects it with the client while the desktop is shown.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ironrdp_cliprdr::backend::{CliprdrBackend, CliprdrBackendFactory as _};
use ironrdp_rdpsnd::pdu::{AudioFormat, WaveFormat};
use ironrdp_server::{AudinSampleSink, AudioWave, CameraSampleSink, ServerEvent, ServerEventSender as _};
use link::clipboard::Message;
use link::drive::Refusal;
use link::{FromAgent, Recorder};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{channel, unbounded_channel, Receiver};
use tracing::{error, info, warn};

use agent::serve::Outgoing;

use crate::aac::AacEncoder;
use crate::audio::Tap;
use crate::asks::Asks;
use crate::authenticator::Authenticator;
use crate::clipboard::MacCliprdr;
use crate::drives::Drives;
use crate::printers::Printers;
use crate::recorders::Watched;

/// Something that goes wrong in one device must not end the others.
fn alone<T>(what: &str, work: impl FnOnce() -> T) -> Option<T> {
    let done = catch_unwind(AssertUnwindSafe(work));
    if done.is_err() {
        error!("the {what} failed, and is off");
    }
    done.ok()
}

/// Sends the sound to the client until there is no more. What can't be compressed goes as it is.
fn send_sound(mut sound: Receiver<AudioWave>, compress: &AtomicBool, permit: u32, to: &Outgoing) {
    let (mut encoder, mut fails) = (None, false);
    while let Some((pcm, ..)) = sound.blocking_recv() {
        if fails || !compress.load(Ordering::Relaxed) {
            encoder = None;
        } else if encoder.is_none() {
            encoder = AacEncoder::new(44_100, 2, link::SOUND).inspect_err(|_| fails = true).ok();
            info!(works = !fails, "compressing the sound");
        }
        let (compressed, parts) = match encoder.as_mut().map(|encoder| encoder.encode(&pcm)) {
            Some(Ok(packets)) => (true, packets),
            Some(Err(error)) => {
                warn!(%error, "the sound can't be compressed");
                fails = true;
                (false, vec![pcm])
            }
            None => (false, vec![pcm]),
        };
        for part in parts {
            if to.send((FromAgent::Sound { permit, compressed }, part)).is_err() {
                return;
            }
        }
    }
}

/// Who gets what the desktop's clipboard says.
type Client = Arc<Mutex<Option<(u32, Outgoing)>>>;

struct Clipboard {
    /// Other apps can take long to hand over what they copied, which nothing else here has to wait for.
    threads: Runtime,
    /// It also notices what is copied while no client is there.
    mac: MacCliprdr,
    client: Client,
    /// For the client that is there.
    channel: Option<Box<dyn CliprdrBackend>>,
}

impl Clipboard {
    fn new() -> std::io::Result<Self> {
        // What an agent that was killed left behind.
        std::thread::spawn(|| {
            crate::file_promise::reap_stale();
            crate::file_promise_lazy::reap_stale();
        });
        let threads =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("clipboard").enable_all().build()?;
        let client = Client::default();
        let (events, mut said) = unbounded_channel();
        let to = Arc::clone(&client);
        threads.spawn(async move {
            while let Some(event) = said.recv().await {
                let ServerEvent::Clipboard(message) = event else { continue };
                let Some((message, bytes)) = clip::outgoing(message) else { continue };
                if let Some((permit, to)) = &*to.lock().unwrap_or_else(PoisonError::into_inner) {
                    let _ = to.send((FromAgent::Clipboard { permit: *permit, message }, bytes));
                }
            }
        });
        let mut mac = MacCliprdr::new(true, true);
        let inside = threads.enter();
        mac.set_sender(events);
        drop(inside);
        Ok(Self { threads, mac, client, channel: None })
    }

    fn client_says(&mut self, message: Message, bytes: Vec<u8>, permit: u32, to: &Outgoing) {
        let _inside = self.threads.enter();
        if self.channel.is_none() {
            // It is only useful once the client has said what it has.
            if message != Message::Copied {
                return;
            }
            info!("the clipboard is shared with the client");
            *self.client.lock().unwrap_or_else(PoisonError::into_inner) = Some((permit, to.clone()));
            let mut channel = self.mac.build_cliprdr_backend();
            channel.on_ready();
            self.channel = Some(channel);
        }
        if let Some(channel) = &mut self.channel {
            clip::deliver(channel.as_mut(), message, bytes);
        }
    }

    fn client_goes(&mut self) {
        *self.client.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let _inside = self.threads.enter();
        // Takes away what can't be read any more without the client.
        self.channel = None;
    }
}

pub struct Devices {
    clipboard: Option<Clipboard>,
    /// With whether it has to be compressed.
    sound: Option<(Tap, Arc<AtomicBool>)>,
    asks: Asks,
    drives: Option<Drives>,
    printers: Option<Printers>,
    camera_watch: Option<Watched>,
    microphone_watch: Option<Watched>,
    /// Only while an app uses it, as the camera. With the number of channels.
    microphone: Option<(Box<dyn AudinSampleSink>, u16)>,
    /// With the size of its pictures.
    camera: Option<(Box<dyn CameraSampleSink>, (u32, u32))>,
    authenticator: Option<Authenticator>,
}

impl Devices {
    /// The login window has no clipboard, drives or printers.
    pub fn new(login_window: bool) -> Self {
        let clipboard = if login_window { None } else { alone("clipboard", Clipboard::new) };
        let clipboard = clipboard.and_then(|made| made.inspect_err(|error| warn!(%error, "no clipboard")).ok());
        let drives = if login_window { None } else { alone("drives", Drives::new) };
        let drives = drives.and_then(|made| made.inspect_err(|error| warn!(%error, "no drives")).ok());
        let printers = if login_window { None } else { alone("printers", Printers::new) };
        let printers = printers.and_then(|made| made.inspect_err(|error| warn!(%error, "no printers")).ok());
        Self {
            clipboard,
            sound: None,
            asks: Asks::new(),
            drives,
            printers,
            camera_watch: None,
            microphone_watch: None,
            microphone: None,
            camera: None,
            authenticator: None,
        }
    }

    pub fn clipboard(&mut self, message: Message, bytes: Vec<u8>, permit: u32, to: &Outgoing) {
        let Some(clipboard) = &mut self.clipboard else { return };
        if alone("clipboard", || clipboard.client_says(message, bytes, permit, to)).is_none() {
            self.clipboard_fails();
        }
    }

    fn clipboard_fails(&mut self) {
        // Its threads may hang, and dropping them waits.
        std::mem::forget(self.clipboard.take());
    }

    /// `list` says which ones the client has.
    pub fn drives(&mut self, list: &[u8], permit: u32, to: &Outgoing) {
        let Some(drives) = &mut self.drives else { return };
        let Ok(list) = serde_json::from_slice(list) else { return };
        if alone("drives", || drives.client_has(list, &self.asks.client(permit, to))).is_none() {
            self.drives_fail();
        }
    }

    pub fn worked(&mut self, ask: u32, refused: Option<Refusal>, bytes: Vec<u8>) {
        self.asks.answer(ask, refused.map_or(Ok(bytes), Err));
    }

    /// As for the drives.
    pub fn printers(&mut self, list: &[u8], permit: u32, to: &Outgoing) {
        let Some(printers) = &mut self.printers else { return };
        let Ok(list) = serde_json::from_slice(list) else { return };
        if alone("printers", || printers.client_has(list, &self.asks.client(permit, to))).is_none() {
            self.printers_fail();
        }
    }

    fn printers_fail(&mut self) {
        std::mem::forget(self.printers.take());
    }

    fn drives_fail(&mut self) {
        // As above.
        std::mem::forget(self.drives.take());
    }

    /// The Mac's sound goes to the client from now on. `display` is the one that is shown.
    pub fn sound(&mut self, display: u32, compressed: bool, permit: u32, to: &Outgoing) {
        if let Some((_, compress)) = &self.sound {
            compress.store(compressed, Ordering::Relaxed);
            return;
        }
        let (out, sound) = channel(50);
        let compress = Arc::new(AtomicBool::new(compressed));
        let (wanted, to) = (Arc::clone(&compress), to.clone());
        self.sound = alone("sound", || Tap::new(display, out)).map(|tap| (tap, compress));
        std::thread::spawn(move || send_sound(sound, &wanted, permit, &to));
    }

    /// The client may have it, and wants to know when it is used.
    pub fn watch(&mut self, recorder: Recorder, permit: u32, to: &Outgoing) {
        let watch = match recorder {
            Recorder::Camera => &mut self.camera_watch,
            Recorder::Microphone => &mut self.microphone_watch,
        };
        // It goes on when the same desktop is shown anew, as in another size.
        if watch.as_ref().is_some_and(|watch| watch.permit == permit) {
            return;
        }
        // The old one says something last.
        *watch = None;
        let watched = Watched::new(recorder, permit, to);
        *watch = watched.inspect_err(|error| warn!(?recorder, error = format!("{error:#}"), "it stays off")).ok();
    }

    /// What no app uses any more ends here.
    pub fn check(&mut self) {
        let used = |watched: &Option<Watched>| watched.as_ref().is_some_and(Watched::is_used);
        if !used(&self.camera_watch) {
            self.camera = None;
        }
        if !used(&self.microphone_watch) {
            self.microphone = None;
        }
    }

    /// The work is done on a thread of its own, as for the camera.
    pub fn microphone(&mut self, stereo: bool, sound: &[u8]) {
        // The last of it may come late.
        if !self.microphone_watch.as_ref().is_some_and(Watched::is_used) {
            return;
        }
        let channels = if stereo { 2 } else { 1 };
        if self.microphone.as_ref().is_none_or(|(_, now)| *now != channels) {
            // The installed app brings the driver.
            let mut microphone = self.microphone.take().map(|(microphone, _)| microphone).or_else(|| crate::audin::sink(true));
            if let Some(microphone) = &mut microphone {
                microphone.on_format(&AudioFormat {
                    format: WaveFormat::PCM,
                    n_channels: channels,
                    n_samples_per_sec: 44_100,
                    n_avg_bytes_per_sec: 88_200 * u32::from(channels),
                    n_block_align: 2 * channels,
                    bits_per_sample: 16,
                    data: None,
                });
            }
            self.microphone = microphone.map(|microphone| (microphone, channels));
        }
        if let Some((microphone, _)) = &mut self.microphone {
            microphone.on_data(sound);
        }
    }

    pub fn camera(&mut self, size: (u32, u32), picture: &[u8]) {
        if !self.camera_watch.as_ref().is_some_and(Watched::is_used) {
            return;
        }
        if self.camera.as_ref().is_none_or(|(_, now)| *now != size) {
            let mut camera = self.camera.take().map_or_else(crate::camera::sink, |(camera, _)| camera);
            camera.on_media_type(crate::camera::FORMAT_H264, size.0, size.1);
            self.camera = Some((camera, size));
        }
        if let Some((camera, _)) = &mut self.camera {
            camera.on_sample(picture);
        }
    }

    pub fn authenticator(&mut self, permit: u32, to: &Outgoing) {
        let made = alone("authenticator", || Authenticator::new(permit, to));
        self.authenticator = made.and_then(|made| made.inspect_err(|error| warn!(%error, "no authenticator")).ok());
    }

    pub fn authenticated(&mut self, ask: u32, answer: Option<Vec<u8>>) {
        if let Some(authenticator) = &self.authenticator {
            authenticator.answered(ask, answer);
        }
    }

    /// The desktop isn't shown any more.
    pub fn client_goes(&mut self) {
        self.sound = None;
        self.camera_watch = None;
        self.microphone_watch = None;
        self.microphone = None;
        self.camera = None;
        self.authenticator = None;
        self.asks.client_goes();
        if let Some(printers) = &mut self.printers {
            if alone("printers", || printers.client_goes()).is_none() {
                self.printers_fail();
            }
        }
        if let Some(drives) = &mut self.drives {
            if alone("drives", || drives.client_goes()).is_none() {
                self.drives_fail();
            }
        }
        let Some(clipboard) = &mut self.clipboard else { return };
        if alone("clipboard", || clipboard.client_goes()).is_none() {
            self.clipboard_fails();
        }
    }
}
