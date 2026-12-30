//! Captures the client's display, encodes it and sends it. What is on the screen when the client has caught up is
//! sent last, however many pictures were left out before.

use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context as _, Result};
use core_graphics::display::CGDisplay;
use link::control::Pin;
use link::{FromAgent, ToAgent};
use screencapturekit::cm::CMSampleBuffer;
use screencapturekit::cv::CVPixelBuffer;
use screencapturekit::prelude::{
    CMTime, PixelFormat, SCContentFilter, SCStream, SCStreamConfiguration, SCStreamOutputType,
};
use screencapturekit::shareable_content::{SCDisplay, SCShareableContent};
use screencapturekit::stream::delegate_trait::ErrorHandler;
use tracing::{info, warn};

use crate::client::Client;
use crate::devices::Devices;
use crate::pointer::Pointer;
use crate::screen::{fit_or_main, Screen};
use crate::videotoolbox::{EncodedFrame, Encoder};
use agent::flow::Flow;
use agent::serve::{Desktop, Outgoing, Wanted};

const FPS: u32 = 60;
const BITRATE: u32 = 30_000_000;
/// What H.264 level 5.2 and mstsc can show.
const LARGEST: (u16, u16) = (4096, 2304);

/// How long a new display may take to be known everywhere.
const APPEARS: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Pipeline {
    /// None until the capture starts.
    encoder: Option<Encoder>,
    flow: Flow<CVPixelBuffer>,
}

impl Pipeline {
    /// What `next` gives goes to the encoder.
    fn send(&mut self, next: impl FnOnce(&mut Flow<CVPixelBuffer>) -> Option<CVPixelBuffer>) {
        let (Some(picture), Some(encoder)) = (next(&mut self.flow), &mut self.encoder) else { return };
        if let Err(error) = encoder.encode_pixel_buffer(&picture, false) {
            warn!(error = format!("{error:#}"), "can't encode a picture");
        }
    }
}

/// Of the capture that runs or is about to. The client's answers count from its first picture on, which comes before
/// the capture is known to have started.
type SharedPipeline = Arc<Mutex<Pipeline>>;

fn lock(pipeline: &SharedPipeline) -> MutexGuard<'_, Pipeline> {
    pipeline.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A desktop that is being sent.
struct Shown {
    stream: SCStream,
    /// macOS stopped the capture.
    stopped: Arc<AtomicBool>,
    /// The display that is captured.
    display: u32,
    size: (u16, u16),
    /// How many pictures macOS has given.
    pictures: Arc<AtomicU32>,
    since: Instant,
    _pointer: Pointer,
}

impl Drop for Shown {
    fn drop(&mut self) {
        // macOS may take its time to confirm, and nothing has to wait for that.
        let stream = self.stream.clone();
        std::thread::spawn(move || {
            if let Err(error) = stream.stop_capture() {
                warn!(?error, "the capture doesn't stop");
            }
        });
    }
}

/// H.264 with start codes and parameter sets, which mstsc needs.
fn annex_b(frame: &EncodedFrame) -> Vec<u8> {
    const START: [u8; 4] = [0, 0, 0, 1];
    let mut out = Vec::with_capacity(frame.data.len() + 128);
    for set in &frame.parameter_sets {
        out.extend(START);
        out.extend(set);
    }
    let mut rest = frame.data.as_slice();
    while let Some((length, after)) = rest.split_first_chunk::<4>() {
        let Some(unit) = after.get(..u32::from_be_bytes(*length) as usize) else { break };
        out.extend(START);
        out.extend(unit);
        rest = &after[unit.len()..];
    }
    out
}

/// The encoder takes even sizes only.
fn picture_size((width, height): (u16, u16)) -> (u16, u16) {
    (width.min(LARGEST.0) & !1, height.min(LARGEST.1) & !1)
}

fn find_display(id: u32) -> Result<SCDisplay> {
    let since = Instant::now();
    loop {
        // Only the displays matter here, and a list of all windows can take macOS seconds.
        let content = SCShareableContent::create()
            .with_exclude_desktop_windows(true)
            .with_on_screen_windows_only(true)
            .get()
            .map_err(|error| anyhow!("{error:?} (is Screen Recording allowed?)"))?;
        if let Some(display) = content.displays().into_iter().find(|display| display.display_id() == id) {
            return Ok(display);
        }
        anyhow::ensure!(since.elapsed() < APPEARS, "macOS doesn't let display {id} be captured");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Sends a display in this size.
fn start(show: u32, id: u32, (width, height): (u16, u16), pipeline: SharedPipeline, to: &Outgoing) -> Result<Shown> {
    let display = find_display(id)?;
    let mut encoder = Encoder::new(width, height, FPS, BITRATE, 60.0)?;
    let encoded = encoder.take_receiver().context("no output")?;
    let for_pointer = to.clone();
    let to = to.clone();
    std::thread::Builder::new().name("encoded".into()).spawn(move || {
        // Ends with the encoder, or with the connection service.
        for frame in encoded {
            let message = FromAgent::Picture { show, width, height, key: frame.is_keyframe };
            if to.send((message, annex_b(&frame))).is_err() {
                return;
            }
        }
    })?;
    lock(&pipeline).encoder = Some(encoder);

    let config = SCStreamConfiguration::new()
        .with_width(width.into())
        .with_height(height.into())
        .with_pixel_format(PixelFormat::YCbCr_420f)
        .with_minimum_frame_interval(&CMTime::new(1, FPS as i32))
        // The client draws the pointer, in the shape that `pointer` tells it.
        .with_shows_cursor(false)
        .with_scales_to_fit(true)
        .with_preserves_aspect_ratio(true)
        // The encoder and `waiting` hold some.
        .with_queue_depth(8);
    let filter = SCContentFilter::create().with_display(&display).with_excluding_windows(&[]).build();
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stopped);
    let pictures = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&pictures);
    let failed = ErrorHandler::new(move |error| {
        warn!(?error, "macOS stopped the capture");
        flag.store(true, Ordering::Relaxed);
    });
    let mut stream = SCStream::new_with_delegate(&filter, &config, failed);
    stream.add_output_handler(
        move |sample: CMSampleBuffer, _| {
            if sample.frame_status().is_some_and(|status| !status.has_content()) {
                return;
            }
            if let Some(picture) = sample.image_buffer() {
                count.fetch_add(1, Ordering::Relaxed);
                lock(&pipeline).send(|flow| flow.picture(picture));
            }
        },
        SCStreamOutputType::Screen,
    );
    stream.start_capture().map_err(|error| anyhow!("the capture doesn't start: {error:?}"))?;
    let pointer = Pointer::new(show, id, (width, height), for_pointer);
    Ok(Shown { stream, stopped, display: id, size: (width, height), pictures, since: Instant::now(), _pointer: pointer })
}

pub struct ThisDesktop {
    shown: Option<Shown>,
    /// The capture starts on a thread of its own: macOS may take long, and a lock must not wait for that.
    starting: Option<(Wanted, Receiver<Result<Shown>>)>,
    pipeline: SharedPipeline,
    screen: Screen,
    client: Client,
    devices: Devices,
    /// Keeps the display on.
    awake: Option<Child>,
}

impl ThisDesktop {
    pub fn new(options: &[String]) -> Result<Self> {
        Ok(Self {
            shown: None,
            starting: None,
            pipeline: SharedPipeline::default(),
            screen: Screen::default(),
            client: Client::new(options)?,
            devices: Devices::new(at_login_window()),
            awake: None,
        })
    }

    /// The display stays.
    fn stop(&mut self) {
        self.starting = None;
        self.pipeline = SharedPipeline::default();
        if let Some(shown) = self.shown.take() {
            self.client.stop();
            let (pictures, seconds) = (shown.pictures.load(Ordering::Relaxed), shown.since.elapsed().as_secs());
            info!(pictures, seconds, "the desktop isn't shown any more");
        }
        if let Some(mut awake) = self.awake.take() {
            let _ = awake.kill();
            let _ = awake.wait();
        }
    }
}

/// The agent of the login window runs as root.
fn at_login_window() -> bool {
    // SAFETY: it can't fail.
    unsafe { libc::geteuid() == 0 }
}

fn lock_desktop() {
    let path = c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login";
    // SAFETY: a system library that stays loaded, and a function without arguments.
    let status = unsafe {
        let library = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
        let lock = if library.is_null() {
            std::ptr::null_mut()
        } else {
            libc::dlsym(library, c"SACLockScreenImmediate".as_ptr())
        };
        (!lock.is_null()).then(|| std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn() -> i32>(lock)())
    };
    match status {
        Some(0) => info!("asked macOS to lock the desktop"),
        _ => tracing::error!(?status, "THE DESKTOP MAY BE OPEN: macOS doesn't lock it"),
    }
}

impl Desktop for ThisDesktop {
    fn show(&mut self, wanted: &Wanted, to: &Outgoing) {
        self.stop();
        let _ = Command::new("/usr/bin/caffeinate").args(["-u", "-t", "1"]).spawn().map(|mut child| {
            std::thread::spawn(move || child.wait());
        });
        let me = std::process::id().to_string();
        self.awake = Command::new("/usr/bin/caffeinate").args(["-d", "-w", &me]).spawn().ok();
        let (show, size, to) = (wanted.show, picture_size(wanted.size), to.clone());
        let (pipeline, screen, asked) = (Arc::clone(&self.pipeline), self.screen.clone(), self.screen.ask());
        let login_window = at_login_window();
        let (done, started) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let since = Instant::now();
            // Off the screen, a new display would go to the person who is on it.
            let display = if login_window || crate::console::on_console() {
                fit_or_main(&screen, asked, size, !login_window)
            } else {
                Ok(CGDisplay::main().id)
            };
            let shown = display.and_then(|display| start(show, display, size, pipeline, &to));
            info!(show, ?size, ok = shown.is_ok(), ms = since.elapsed().as_millis(), "the capture started");
            // If nobody wants it any more, it ends here.
            let _ = done.send(shown);
        });
        self.starting = Some((*wanted, started));
    }

    fn check(&mut self) -> Result<()> {
        if let Some((wanted, started)) = &self.starting {
            match started.try_recv() {
                Ok(shown) => {
                    let wanted = *wanted;
                    self.starting = None;
                    let shown = shown?;
                    self.client.start(shown.display, shown.size, wanted.keyboard, wanted.fingers);
                    self.shown = Some(shown);
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => {
                    self.starting = None;
                    anyhow::bail!("the capture didn't start");
                }
            }
        }
        let shown = self.shown.as_ref().context("nothing is shown")?;
        lock(&self.pipeline).send(Flow::lost);
        anyhow::ensure!(!shown.stopped.load(Ordering::Relaxed), "macOS stopped the capture");
        anyhow::ensure!(shown.display == CGDisplay::main().id, "another display is the main one now");
        Ok(())
    }

    fn hide(&mut self) {
        self.stop();
        self.devices.client_goes();
        // Its touch screen is for this display.
        self.client.left();
        self.screen.remove();
    }

    fn lock(&mut self) {
        self.client.left();
        if !at_login_window() {
            crate::input::end_screenshot();
            lock_desktop();
        }
    }

    fn state(&self) -> (bool, bool) {
        if at_login_window() {
            return (true, true);
        }
        (crate::virtual_display::screen_is_locked() == Some(true), crate::console::on_console())
    }

    fn allowed(&self) -> (bool, bool) {
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGPreflightScreenCaptureAccess() -> bool;
        }
        // SAFETY: it has no arguments or preconditions, and doesn't ask the person.
        (unsafe { CGPreflightScreenCaptureAccess() }, crate::input::accessibility_access(false))
    }

    fn show_login_window(&mut self) {
        self.client.left();
        let (screen, asked) = (self.screen.clone(), self.screen.ask());
        std::thread::spawn(move || {
            // A display made now would go to the person who is on the screen.
            if !crate::console::on_console() {
                return;
            }
            // Without any display, macOS makes a login window but doesn't change to it.
            if !screen.with_any(asked, crate::console::switch_to_login_window) {
                warn!("macOS doesn't show the login window");
                lock_desktop();
            }
        });
    }

    fn ask(&self, name: &str, withdrawn: Arc<AtomicBool>, answer: Box<dyn FnOnce(bool) + Send>) {
        let name = crate::ask_dialog::readable(name);
        std::thread::spawn(move || {
            if let Some(yes) = crate::ask_dialog::ask(&name, &withdrawn) {
                answer(yes);
            }
        });
    }

    fn type_pin(&self, pin: Pin) {
        std::thread::spawn(move || crate::type_pin::type_pin(&pin.0));
    }

    fn seen(&mut self) {
        lock(&self.pipeline).send(Flow::seen);
    }

    fn input(&mut self, message: &ToAgent) {
        if self.shown.is_some() {
            self.client.post(message);
        }
    }
    fn device(&mut self, message: ToAgent, bytes: Vec<u8>, permit: u32, to: &Outgoing) {
        match message {
            ToAgent::Clipboard(message) => self.devices.clipboard(message, bytes, permit, to),
            ToAgent::Sound if !at_login_window() => self.devices.sound(CGDisplay::main().id, permit, to),
            ToAgent::Microphone { stereo } => self.devices.microphone(stereo, &bytes),
            ToAgent::Camera { width, height } => self.devices.camera((width, height), &bytes),
            ToAgent::Drives => self.devices.drives(&bytes, permit, to),
            ToAgent::Printers => self.devices.printers(&bytes, permit, to),
            ToAgent::Worked { ask, refused } => self.devices.worked(ask, refused, bytes),
            ToAgent::Authenticator if !at_login_window() => self.devices.authenticator(permit, to),
            ToAgent::Authenticated { ask, done } => self.devices.authenticated(ask, done.then_some(bytes)),
            _ => {}
        }
    }
}
