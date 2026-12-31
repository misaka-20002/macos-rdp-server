//! Captures the client's displays, encodes them and sends them, each on its own. What is on the screen when the client has caught up is
//! sent last, however many pictures were left out before. Text that stays the same follows without loss, see [`Sharp`].

use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::Thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context as _, Result};
use core_graphics::display::CGDisplay;
use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
use link::control::Pin;
use link::{FromAgent, ToAgent};
use screencapturekit::cm::CMSampleBuffer;
use screencapturekit::cv::{CVPixelBuffer, CVPixelBufferLockGuard};
use screencapturekit::prelude::{
    CMTime, PixelFormat, SCContentFilter, SCStream, SCStreamConfiguration, SCStreamOutputType,
};
use screencapturekit::screenshot_manager::SCScreenshotManager;
use screencapturekit::shareable_content::{SCDisplay, SCShareableContent};
use screencapturekit::stream::delegate_trait::ErrorHandler;
use tracing::{debug, info, warn};

use crate::choices::Choices;
use crate::client::Client;
use crate::devices::Devices;
use crate::pointer::Pointer;
use crate::monitor_layout::Layout;
use crate::screen::{fit_or_main, places, Screen};
use crate::videotoolbox::{EncodedFrame, Encoder};
use agent::flow::Flow;
use agent::serve::{Desktop, Outgoing, Wanted};
use agent::sharp::{Pixels, Planes, Sharp, Tiles};

const FPS: u32 = 60;
/// What H.264 level 5.2 and mstsc can show.
const LARGEST: (u16, u16) = (4096, 2304);

/// How long a new display may take to be known everywhere.
const APPEARS: Duration = Duration::from_secs(2);

/// mstsc shows a picture only when more of them follow, so the last one is sent this often again.
const REPEATS: u32 = 2;
/// How long after the last picture, and how often tiles that stay the same are looked for.
const SOON: Duration = Duration::from_millis(20);
/// macOS isn't asked for single pictures more often than this.
const BETWEEN: Duration = Duration::from_millis(100);
/// How often a capture that is over is noticed.
const RARELY: Duration = Duration::from_secs(1);

type SharedSharp = Arc<Mutex<Sharp>>;

struct Encoding {
    encoder: Encoder,
    sharp: SharedSharp,
    /// Runs [`sharpen`].
    sharpener: Thread,
}

#[derive(Default)]
struct Pipeline {
    /// None until the capture starts.
    encoding: Option<Encoding>,
    /// Bits per second.
    bitrate: u32,
    flow: Flow<CVPixelBuffer>,
    /// The picture that was sent last, when, and how often again.
    last: Option<(CVPixelBuffer, Instant, u32)>,
}

impl Pipeline {
    /// What `next` gives goes to the encoder.
    fn send(&mut self, next: impl FnOnce(&mut Flow<CVPixelBuffer>) -> Option<CVPixelBuffer>) {
        let (Some(picture), Some(Encoding { encoder, sharp, sharpener })) = (next(&mut self.flow), &mut self.encoding) else {
            return;
        };
        let mut sharp = lock(sharp);
        let new = compare(&sharp, self.last.as_ref().map(|(last, ..)| last), &picture);
        if !sharp.is_news(&new) {
            return self.flow.not_sent();
        }
        let again = self.last.as_ref().filter(|_| !new.contains(&true)).map_or(0, |(.., again)| again + 1);
        sharp.encodes(encoder.next_pts(), new);
        if let Err(error) = encoder.encode_pixel_buffer(&picture, false) {
            warn!(error = format!("{error:#}"), "can't encode a picture");
        }
        self.last = Some((picture, Instant::now(), again));
        sharpener.unpark();
    }

    /// Sends the last picture again if nothing new has come.
    fn repeat(&mut self) {
        let last = self.last.as_ref().filter(|(_, at, again)| *again < REPEATS && at.elapsed() >= SOON);
        if let Some((picture, ..)) = last.filter(|_| !self.flow.is_full()) {
            let picture = picture.clone();
            self.send(|flow| flow.picture(picture));
        }
    }

    fn set_bitrate(&mut self, bitrate: u32) {
        self.bitrate = bitrate;
        if let Some(Err(error)) = self.encoding.as_ref().map(|encoding| encoding.encoder.set_bitrate(bitrate)) {
            warn!(error = format!("{error:#}"), "the pictures stay as large as they are");
        }
    }
}

/// Of a capture that runs or is about to. The client's answers count from its first picture on, which comes before
/// the capture is known to have started.
type SharedPipeline = Arc<Mutex<Pipeline>>;

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

fn planes<'a>(picture: &'a CVPixelBufferLockGuard<'a>) -> Option<Planes<'a>> {
    Some(Planes {
        light: picture.plane_data(0)?,
        light_row: picture.bytes_per_row_of_plane(0),
        color: picture.plane_data(1)?,
        color_row: picture.bytes_per_row_of_plane(1),
    })
}

/// The tiles that differ. All of them if that can't be told.
fn compare(sharp: &Sharp, before: Option<&CVPixelBuffer>, now: &CVPixelBuffer) -> Tiles {
    let nothing = Planes { light: &[], light_row: 0, color: &[], color_row: 0 };
    let (before, now) = (before.and_then(|before| before.lock_read_only().ok()), now.lock_read_only().ok());
    sharp.compare(before.as_ref().and_then(planes), now.as_ref().and_then(planes).unwrap_or(nothing))
}

/// Sends the tiles that stay the same without loss, until the capture is over.
fn sharpen(
    (show, monitor): (u32, u8),
    (width, height): (u16, u16),
    pipeline: Weak<Mutex<Pipeline>>,
    sharp: SharedSharp,
    (filter, config): (SCContentFilter, SCStreamConfiguration),
    to: Outgoing,
) {
    let mut taken: Option<(CMSampleBuffer, Instant, Tiles)> = None;
    let mut asked = Instant::now();
    loop {
        let (full, bitrate, again) = {
            let Some(pipeline) = pipeline.upgrade() else { return };
            let mut pipeline = lock(&pipeline);
            pipeline.repeat();
            let again = pipeline.last.as_ref().is_some_and(|(.., again)| *again < REPEATS);
            (pipeline.flow.is_full(), pipeline.bitrate, again)
        };
        if !full && lock(&sharp).may_send() {
            if taken.is_none() && asked.elapsed() >= BETWEEN {
                let quiet = lock(&sharp).quiet();
                if let Some(tiles) = quiet {
                    asked = Instant::now();
                    match SCScreenshotManager::capture_sample_buffer(&filter, &config) {
                        Ok(picture) => taken = Some((picture, asked, tiles)),
                        Err(error) => {
                            warn!(?error, monitor, "macOS gives no single pictures: colored text stays blurred");
                            return lock(&sharp).give_up();
                        }
                    }
                    debug!(monitor, ms = asked.elapsed().as_millis(), "took a picture without loss");
                }
            }
            if let Some((picture, since, tiles)) = &mut taken {
                let picture = picture.image_buffer();
                let picture = picture.as_ref().and_then(|picture| picture.lock_read_only().ok());
                let pixels = picture.as_ref().map(|picture| Pixels { bytes: picture.as_slice(), row: picture.bytes_per_row() });
                // Still locked while it is sent, so that no picture gets in between.
                let mut sharp = lock(&sharp);
                if let Some(part) = pixels.and_then(|pixels| sharp.part(tiles, (*since).into(), pixels, bitrate)) {
                    let message = FromAgent::Sharp { show, monitor, width, height, areas: part.areas };
                    if to.send((message, part.bytes)).is_err() {
                        return;
                    }
                    continue;
                }
            }
            taken = None;
        }
        let busy = again || lock(&sharp).is_blurred();
        std::thread::park_timeout(if busy { SOON } else { RARELY });
    }
}

/// A display that is being sent.
struct Capture {
    stream: SCStream,
    /// macOS stopped the capture.
    stopped: Arc<AtomicBool>,
    /// How many pictures macOS has given.
    pictures: Arc<AtomicU32>,
}

/// A desktop that is being sent.
struct Shown {
    captures: Vec<Capture>,
    layout: Layout,
    /// The display for each monitor. Where there is none, it is the main one.
    displays: Vec<u32>,
    main: u32,
    /// Of the rectangle around all monitors.
    size: (u16, u16),
    since: Instant,
    _pointer: Pointer,
}

impl Drop for Capture {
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

/// Sends a display as this monitor, in this size.
fn capture(
    (show, monitor): (u32, u8),
    id: u32,
    (width, height): (u16, u16),
    pipeline: SharedPipeline,
    to: &Outgoing,
) -> Result<Capture> {
    let display = find_display(id)?;
    let bitrate = lock(&pipeline).bitrate;
    let mut encoder = Encoder::new(width, height, FPS, bitrate, 60.0)?;
    let encoded = encoder.take_receiver().context("no output")?;
    let sharp = Arc::new(Mutex::new(Sharp::new((width, height))));
    let (pictures_to, tiles) = (to.clone(), Arc::clone(&sharp));
    std::thread::Builder::new().name("encoded".into()).spawn(move || {
        // Ends with the encoder, or with the connection service.
        for frame in encoded {
            let h264 = annex_b(&frame);
            // Still locked while it is sent, so that nothing gets in between.
            let mut tiles = lock(&tiles);
            let (key, areas) = (frame.is_keyframe, tiles.encoded(frame.pts));
            if pictures_to.send((FromAgent::Picture { show, monitor, width, height, key, areas }, h264)).is_err() {
                return;
            }
        }
    })?;

    let config = |format| {
        SCStreamConfiguration::new()
            .with_width(width.into())
            .with_height(height.into())
            .with_pixel_format(format)
            // The client draws the pointer, in the shape that `pointer` tells it.
            .with_shows_cursor(false)
            .with_scales_to_fit(true)
            .with_preserves_aspect_ratio(true)
    };
    let filter = SCContentFilter::create().with_display(&display).with_excluding_windows(&[]).build();
    let sharpener = {
        let (sharp, single, to) = (Arc::clone(&sharp), (filter.clone(), config(PixelFormat::BGRA)), to.clone());
        let pipeline = Arc::downgrade(&pipeline);
        let sharpener = std::thread::Builder::new().name("sharp".into());
        sharpener.spawn(move || sharpen((show, monitor), (width, height), pipeline, sharp, single, to))?.thread().clone()
    };
    {
        let mut pipeline = lock(&pipeline);
        pipeline.encoding = Some(Encoding { encoder, sharp, sharpener });
        // It may have changed in between.
        if pipeline.bitrate != bitrate {
            let bitrate = pipeline.bitrate;
            pipeline.set_bitrate(bitrate);
        }
    }

    let config = config(PixelFormat::YCbCr_420f)
        .with_minimum_frame_interval(&CMTime::new(1, FPS as i32))
        // The encoder, `waiting` and `last` hold some.
        .with_queue_depth(8);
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
    Ok(Capture { stream, stopped, pictures })
}

/// The client's monitors as [`Layout`] knows them.
fn layout(monitors: &[link::Monitor]) -> Result<Layout> {
    let monitor = |monitor: &link::Monitor| Monitor {
        left: monitor.left,
        top: monitor.top,
        right: monitor.left + i32::from(monitor.width) - 1,
        bottom: monitor.top + i32::from(monitor.height) - 1,
        flags: if (monitor.left, monitor.top) == (0, 0) { MonitorFlags::PRIMARY } else { MonitorFlags::empty() },
    };
    let layout = Layout::from_client(&monitors.iter().map(monitor).collect::<Vec<_>>()).context("no monitors")?;
    Ok(layout.with_scales(monitors.iter().map(|monitor| monitor.scale)))
}

/// Sends the displays of these monitors. Only the main one has to work.
fn start(show: u32, layout: Layout, displays: &[Option<u32>], pipelines: &[SharedPipeline], to: &Outgoing) -> Result<Shown> {
    let main = layout.primary();
    let main_display = displays.get(main).copied().flatten().context("no main display")?;
    let sizes: Vec<_> = layout.monitors().iter().map(|monitor| picture_size((monitor.width, monitor.height))).collect();
    // Each on its own, since macOS takes a moment for every one.
    let started: Vec<_> = std::thread::scope(|scope| {
        let starts: Vec<_> = (0u8..)
            .zip(displays)
            .zip(sizes.iter().zip(pipelines))
            .filter_map(|((number, display), (size, pipeline))| {
                let (display, pipeline) = ((*display)?, Arc::clone(pipeline));
                Some((number, scope.spawn(move || capture((show, number), display, *size, pipeline, to))))
            })
            .collect();
        starts.into_iter().map(|(number, start)| (number, start.join())).collect()
    });
    let (mut captures, mut shown) = (Vec::new(), vec![main_display; sizes.len()]);
    for (number, start) in started {
        let monitor = usize::from(number);
        match start.unwrap_or_else(|_| Err(anyhow!("the capture crashed"))) {
            Ok(capture) => {
                captures.push(capture);
                shown[monitor] = displays[monitor].unwrap_or(main_display);
            }
            Err(error) if monitor == main => return Err(error),
            Err(error) => warn!(monitor, error = format!("{error:#}"), "this monitor stays black"),
        }
    }
    let size = if sizes.len() == 1 { sizes[0] } else { layout.desktop() };
    let pointer = Pointer::new(show, main_display, sizes[main], to.clone());
    Ok(Shown { captures, layout, displays: shown, main: main_display, size, since: Instant::now(), _pointer: pointer })
}

pub struct ThisDesktop {
    shown: Option<Shown>,
    /// The capture starts on a thread of its own: macOS may take long, and a lock must not wait for that.
    starting: Option<(Wanted, Receiver<Result<Shown>>)>,
    /// One for each monitor.
    pipelines: Vec<SharedPipeline>,
    /// Of the same monitors. Each gets as much of the bitrate.
    areas: Vec<u64>,
    screen: Screen,
    client: Client,
    choices: Choices,
    devices: Devices,
    /// Keeps the display on.
    awake: Option<Child>,
}

impl ThisDesktop {
    pub fn new(options: &[String]) -> Result<Self> {
        Ok(Self {
            shown: None,
            starting: None,
            pipelines: Vec::new(),
            areas: Vec::new(),
            screen: Screen::default(),
            client: Client::new()?,
            choices: Choices::new(options, !at_login_window()),
            devices: Devices::new(at_login_window()),
            awake: None,
        })
    }

    /// The displays stay.
    fn stop(&mut self) {
        self.starting = None;
        self.pipelines.clear();
        if let Some(shown) = self.shown.take() {
            self.client.stop();
            let pictures: Vec<_> = shown.captures.iter().map(|one| one.pictures.load(Ordering::Relaxed)).collect();
            let seconds = shown.since.elapsed().as_secs();
            info!(?pictures, seconds, "the desktop isn't shown any more");
        }
        if let Some(mut awake) = self.awake.take() {
            let _ = awake.kill();
            let _ = awake.wait();
        }
    }
}

/// This display for the main monitor, and none for the others.
fn only_main(layout: &Layout, display: u32) -> Vec<Option<u32>> {
    (0..layout.monitors().len()).map(|monitor| (monitor == layout.primary()).then_some(display)).collect()
}

/// Displays for the client's monitors. The login window is only on the main one.
fn own_displays(screen: &Screen, asked: u32, layout: &Layout, login_window: bool) -> Result<Vec<Option<u32>>> {
    let main = layout.primary();
    let sizes: Vec<_> = layout.monitors().iter().map(|monitor| picture_size((monitor.width, monitor.height))).collect();
    let wanted = || {
        let mut wanted = places(layout, &sizes);
        // The main one is the first there.
        wanted[..=main].rotate_right(1);
        if login_window {
            wanted.truncate(1);
        }
        wanted
    };
    let mut displays = fit_or_main(screen, asked, wanted, !login_window)?;
    displays.resize(sizes.len(), None);
    displays[..=main].rotate_left(1);
    Ok(displays)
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
        self.pipelines = wanted.monitors.iter().map(|_| SharedPipeline::default()).collect();
        self.areas = wanted.monitors.iter().map(|monitor| u64::from(monitor.width) * u64::from(monitor.height)).collect();
        self.set_bitrate(wanted.bitrate);
        let (show, monitors, to) = (wanted.show, wanted.monitors.clone(), to.clone());
        let (pipelines, screen, asked) = (self.pipelines.clone(), self.screen.clone(), self.screen.ask());
        let login_window = at_login_window();
        let (done, started) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let since = Instant::now();
            let shown = layout(&monitors).and_then(|layout| {
                let displays = if login_window || crate::console::on_console() {
                    own_displays(&screen, asked, &layout, login_window)?
                } else {
                    // A new display would go to the person who is on the screen.
                    only_main(&layout, CGDisplay::main().id)
                };
                start(show, layout, &displays, &pipelines, &to)
            });
            info!(show, ?monitors, ok = shown.is_ok(), ms = since.elapsed().as_millis(), "the capture started");
            // If nobody wants it any more, it ends here.
            let _ = done.send(shown);
        });
        self.starting = Some((wanted.clone(), started));
    }

    fn check(&mut self) -> Result<()> {
        self.devices.check();
        if let Some((wanted, started)) = &self.starting {
            match started.try_recv() {
                Ok(shown) => {
                    let (keyboard, fingers) = (wanted.keyboard, wanted.fingers);
                    self.starting = None;
                    let shown = shown?;
                    self.choices.look();
                    self.client.start(&shown.layout, &shown.displays, shown.size, keyboard, fingers);
                    self.shown = Some(shown);
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => {
                    self.starting = None;
                    anyhow::bail!("the capture didn't start");
                }
            }
        }
        self.choices.look();
        let shown = self.shown.as_ref().context("nothing is shown")?;
        for pipeline in &self.pipelines {
            lock(pipeline).send(Flow::lost);
        }
        let stopped = shown.captures.iter().any(|capture| capture.stopped.load(Ordering::Relaxed));
        anyhow::ensure!(!stopped, "macOS stopped the capture");
        anyhow::ensure!(shown.main == CGDisplay::main().id, "another display is the main one now");
        Ok(())
    }

    fn set_bitrate(&mut self, bitrate: u32) {
        let all = self.areas.iter().sum::<u64>().max(1);
        for (pipeline, area) in self.pipelines.iter().zip(&self.areas) {
            lock(pipeline).set_bitrate((u64::from(bitrate) * area / all) as u32);
        }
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

    fn seen(&mut self, monitor: usize) {
        if let Some(pipeline) = self.pipelines.get(monitor) {
            lock(pipeline).send(Flow::seen);
        }
    }

    fn seen_sharp(&mut self, monitor: usize) {
        let pipeline = self.pipelines.get(monitor).map(|pipeline| lock(pipeline));
        if let Some(Encoding { sharp, sharpener, .. }) = pipeline.as_ref().and_then(|pipeline| pipeline.encoding.as_ref()) {
            lock(sharp).seen();
            sharpener.unpark();
        }
    }

    fn input(&mut self, message: &ToAgent) {
        if self.shown.is_some() {
            self.client.post(message);
        }
    }
    fn device(&mut self, message: ToAgent, bytes: Vec<u8>, permit: u32, to: &Outgoing) {
        match message {
            ToAgent::Clipboard(message) => self.devices.clipboard(message, bytes, permit, to),
            ToAgent::Sound { compressed } if !at_login_window() => self.devices.sound(CGDisplay::main().id, compressed, permit, to),
            ToAgent::Watch(recorder) if !at_login_window() => self.devices.watch(recorder, permit, to),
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
