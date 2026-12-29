//! Captures the Mac's main display, encodes it and sends it. What is on the screen when the client has caught up is
//! sent last, however many pictures were left out before.

use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{anyhow, Context as _, Result};
use core_graphics::display::CGDisplay;
use link::control::Pin;
use link::{FromAgent, ToAgent, IN_FLIGHT};
use screencapturekit::cm::CMSampleBuffer;
use screencapturekit::cv::CVPixelBuffer;
use screencapturekit::prelude::{
    CMTime, PixelFormat, SCContentFilter, SCStream, SCStreamConfiguration, SCStreamOutputType,
};
use screencapturekit::shareable_content::SCShareableContent;
use screencapturekit::stream::delegate_trait::ErrorHandler;
use tracing::{info, warn};

use crate::client::Client;
use crate::videotoolbox::{EncodedFrame, Encoder};
use agent::serve::{Desktop, Outgoing, Wanted};

const FPS: u32 = 60;
const BITRATE: u32 = 30_000_000;
/// What H.264 level 5.2 and mstsc can show.
const LARGEST: (u16, u16) = (4096, 2304);

struct Pipeline {
    encoder: Encoder,
    /// Pictures that the client hasn't seen.
    in_flight: usize,
    /// The newest one that had to wait.
    waiting: Option<CVPixelBuffer>,
}

impl Pipeline {
    fn picture(&mut self, picture: CVPixelBuffer) {
        if self.in_flight >= IN_FLIGHT {
            self.waiting = Some(picture);
            return;
        }
        self.waiting = None;
        match self.encoder.encode_pixel_buffer(&picture, false) {
            Ok(()) => self.in_flight += 1,
            Err(error) => warn!(error = format!("{error:#}"), "can't encode a picture"),
        }
    }

    fn seen(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
        if let Some(picture) = self.waiting.take() {
            self.picture(picture);
        }
    }
}

/// A desktop that is being sent.
struct Shown {
    stream: SCStream,
    pipeline: Arc<Mutex<Pipeline>>,
    /// macOS stopped the capture.
    stopped: Arc<AtomicBool>,
    /// The display that is captured.
    display: u32,
    size: (u16, u16),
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

fn start(show: u32, (width, height): (u16, u16), to: &Outgoing) -> Result<Shown> {
    let main = CGDisplay::main();
    let content = SCShareableContent::get().map_err(|error| anyhow!("{error:?} (is Screen Recording allowed?)"))?;
    let display = content.displays().into_iter().find(|display| display.display_id() == main.id);
    let display = display.context("no main display")?;
    // The encoder takes even sizes only.
    let (width, height) = (width.min(LARGEST.0) & !1, height.min(LARGEST.1) & !1);

    let mut encoder = Encoder::new(width, height, FPS, BITRATE, 60.0)?;
    let encoded = encoder.take_receiver().context("no output")?;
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
    let pipeline = Arc::new(Mutex::new(Pipeline { encoder, in_flight: 0, waiting: None }));

    let config = SCStreamConfiguration::new()
        .with_width(width.into())
        .with_height(height.into())
        .with_pixel_format(PixelFormat::YCbCr_420f)
        .with_minimum_frame_interval(&CMTime::new(1, FPS as i32))
        // The client draws its own pointer.
        .with_shows_cursor(false)
        .with_scales_to_fit(true)
        .with_preserves_aspect_ratio(true)
        // The encoder and `waiting` hold some.
        .with_queue_depth(8);
    let filter = SCContentFilter::create().with_display(&display).with_excluding_windows(&[]).build();
    let stopped = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stopped);
    let failed = ErrorHandler::new(move |error| {
        warn!(?error, "macOS stopped the capture");
        flag.store(true, Ordering::Relaxed);
    });
    let mut stream = SCStream::new_with_delegate(&filter, &config, failed);
    let pictures = Arc::clone(&pipeline);
    stream.add_output_handler(
        move |sample: CMSampleBuffer, _| {
            if sample.frame_status().is_some_and(|status| !status.has_content()) {
                return;
            }
            if let Some(picture) = sample.image_buffer() {
                pictures.lock().unwrap_or_else(PoisonError::into_inner).picture(picture);
            }
        },
        SCStreamOutputType::Screen,
    );
    stream.start_capture().map_err(|error| anyhow!("the capture doesn't start: {error:?}"))?;
    Ok(Shown { stream, pipeline, stopped, display: main.id, size: (width, height) })
}

pub struct ThisDesktop {
    shown: Option<Shown>,
    /// The capture starts on a thread of its own: macOS may take long, and a lock must not wait for that.
    starting: Option<(Wanted, Receiver<Result<Shown>>)>,
    client: Client,
    /// Keeps the display on.
    awake: Option<Child>,
}

impl ThisDesktop {
    pub fn new(options: &[String]) -> Result<Self> {
        Ok(Self { shown: None, starting: None, client: Client::new(options)?, awake: None })
    }
}

/// The agent of the login window runs as root.
fn at_login_window() -> bool {
    // SAFETY: it can't fail.
    unsafe { libc::geteuid() == 0 }
}

impl Desktop for ThisDesktop {
    fn show(&mut self, wanted: &Wanted, to: &Outgoing) {
        self.hide();
        let _ = Command::new("/usr/bin/caffeinate").args(["-u", "-t", "1"]).spawn().map(|mut child| {
            std::thread::spawn(move || child.wait());
        });
        let me = std::process::id().to_string();
        self.awake = Command::new("/usr/bin/caffeinate").args(["-d", "-w", &me]).spawn().ok();
        let (show, size, to) = (wanted.show, wanted.size, to.clone());
        let (done, started) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let since = std::time::Instant::now();
            let shown = start(show, size, &to);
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
                    self.client.start(shown.size, wanted.keyboard, wanted.fingers);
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
        anyhow::ensure!(!shown.stopped.load(Ordering::Relaxed), "macOS stopped the capture");
        anyhow::ensure!(shown.display == CGDisplay::main().id, "another display is the main one now");
        Ok(())
    }

    fn hide(&mut self) {
        self.starting = None;
        if self.shown.take().is_some() {
            self.client.stop();
            info!("the desktop isn't shown any more");
        }
        if let Some(mut awake) = self.awake.take() {
            let _ = awake.kill();
            let _ = awake.wait();
        }
    }

    fn lock(&mut self) {
        self.client.left();
        if at_login_window() {
            return;
        }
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

    fn state(&self) -> (bool, bool) {
        if at_login_window() {
            return (true, true);
        }
        (crate::virtual_display::screen_is_locked() == Some(true), crate::console::on_console())
    }

    fn show_login_window(&mut self) {
        self.client.left();
        std::thread::spawn(|| {
            if !crate::console::switch_to_login_window() {
                warn!("macOS doesn't show the login window");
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
        if let Some(shown) = &self.shown {
            shown.pipeline.lock().unwrap_or_else(PoisonError::into_inner).seen();
        }
    }

    fn input(&mut self, message: &ToAgent) {
        if self.shown.is_some() {
            self.client.post(message);
        }
    }
}
