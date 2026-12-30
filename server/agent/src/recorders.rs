//! Whether apps on this Mac use its camera and its microphone, which show the client's. The client's are on only that long.

use std::io::{BufRead as _, BufReader, Write as _};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use agent::serve::Outgoing;
use anyhow::{Context as _, Result};
use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop};
use link::{FromAgent, Recorder};
use tracing::{info, warn};

pub const CAMERA_ARG: &str = "--internal-camera-use";
pub const MICROPHONE_ARG: &str = "--internal-microphone-use";
const EVERY: Duration = Duration::from_millis(500);

/// None if macOS doesn't say, as without the driver.
fn is_used(recorder: Recorder) -> Option<bool> {
    match recorder {
        Recorder::Camera => crate::camera::in_use(),
        // What the driver gets for it doesn't go through Core Audio, so only apps count.
        Recorder::Microphone => crate::core_audio::is_running(crate::core_audio::device("macrdp-microphone")?),
    }
}

/// In a process of its own: that a camera comes or goes, as when its extension is replaced, reaches a process only through
/// the run loop of its main thread, and the agent's doesn't have one. Writes 0 or 1 each time that it changes, until
/// nobody reads it.
pub fn run(recorder: Recorder) -> i32 {
    let mut last = None;
    loop {
        let now = objc2::rc::autoreleasepool(|_| is_used(recorder)).unwrap_or(false);
        if last != Some(now) && writeln!(std::io::stdout(), "{}", u8::from(now)).is_err() {
            return 0;
        }
        last = Some(now);
        // SAFETY: a constant, and a call that can't fail. Without its agent, launchd is the parent.
        let (mode, alone) = unsafe { (kCFRunLoopDefaultMode, libc::getppid() == 1) };
        if alone {
            return 0;
        }
        let since = std::time::Instant::now();
        CFRunLoop::run_in_mode(mode, EVERY, false);
        // It returns at once if there is nothing to wait for.
        std::thread::sleep(EVERY.saturating_sub(since.elapsed()));
    }
}

/// Tells the client's side at first and each time that it changes, until it goes.
pub struct Watched {
    pub permit: u32,
    reads: Option<JoinHandle<()>>,
    used: Arc<AtomicBool>,
    process: Child,
}

impl Watched {
    pub fn new(recorder: Recorder, permit: u32, to: &Outgoing) -> Result<Self> {
        let what = match recorder {
            Recorder::Camera => CAMERA_ARG,
            Recorder::Microphone => MICROPHONE_ARG,
        };
        let mut process = Command::new(std::env::current_exe()?)
            .arg(what)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .context("its process doesn't start")?;
        let says = BufReader::new(process.stdout.take().context("no output")?);
        let used = Arc::new(AtomicBool::new(false));
        let (now, to) = (Arc::clone(&used), to.clone());
        let reads = std::thread::spawn(move || {
            for line in says.lines() {
                let Ok(line) = line else { break };
                let used = line == "1";
                info!(?recorder, used, "whether an app uses it");
                now.store(used, Ordering::Relaxed);
                if to.send((FromAgent::InUse { permit, recorder, used }, Vec::new())).is_err() {
                    return;
                }
            }
            // Nobody knows any more. Of a desktop that is gone, this means nothing.
            now.store(false, Ordering::Relaxed);
            let _ = to.send((FromAgent::InUse { permit, recorder, used: false }, Vec::new()));
        });
        Ok(Self { permit, reads: Some(reads), used, process })
    }

    pub fn is_used(&self) -> bool {
        self.used.load(Ordering::Relaxed)
    }
}

impl Drop for Watched {
    fn drop(&mut self) {
        if let Err(error) = self.process.kill().and_then(|()| self.process.wait()) {
            warn!(%error, "a process that watches a device doesn't end");
            return;
        }
        if let Some(reads) = self.reads.take() {
            let _ = reads.join();
        }
    }
}
