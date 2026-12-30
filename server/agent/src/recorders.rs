//! Whether apps on this Mac use its camera and its microphone, which show the client's. The client's are on only that long.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agent::serve::Outgoing;
use link::{FromAgent, Recorder};
use tracing::{info, warn};

const EVERY: Duration = Duration::from_millis(500);

/// None if macOS doesn't say.
fn is_used(recorder: Recorder) -> Option<bool> {
    match recorder {
        Recorder::Camera => crate::camera::in_use(),
        // What the driver gets for it doesn't go through Core Audio, so only apps count.
        Recorder::Microphone => crate::core_audio::is_running(crate::core_audio::device("macrdp-microphone")?),
    }
}

/// Tells the client's side each time that it changes, until it goes.
pub struct Watched(Arc<AtomicBool>);

impl Watched {
    pub fn new(recorder: Recorder, permit: u32, to: &Outgoing) -> Self {
        let used = Arc::new(AtomicBool::new(false));
        let (wanted, to) = (Arc::downgrade(&used), to.clone());
        // macOS may take long to answer.
        let started = std::thread::Builder::new().name("recorder".into()).spawn(move || {
            while let Some(used) = wanted.upgrade() {
                let now = objc2::rc::autoreleasepool(|_| is_used(recorder)).unwrap_or(used.load(Ordering::Relaxed));
                if used.swap(now, Ordering::Relaxed) != now {
                    info!(?recorder, used = now, "an app starts or stops using it");
                    if to.send((FromAgent::InUse { permit, recorder, used: now }, Vec::new())).is_err() {
                        return;
                    }
                }
                drop(used);
                std::thread::sleep(EVERY);
            }
        });
        if let Err(error) = started {
            warn!(?recorder, %error, "it stays off");
        }
        Self(used)
    }

    pub fn is_used(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}
