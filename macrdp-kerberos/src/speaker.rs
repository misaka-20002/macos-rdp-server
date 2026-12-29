//! `--remote-speaker`: while a client takes the sound, the Mac plays on a speaker
//! of its own, "Remote Audio", as Windows does in a session. The Mac's speakers
//! are silent, and its volume is the volume of the session.
//!
//! The speaker is in the app's audio driver, and only there while this
//! connection is open. When it goes, also because the server crashed, macOS goes
//! back to the output device from before.

use std::time::{Duration, Instant};

use tracing::{info, warn};

use crate::audio_driver::{Connection, IN_USE};

/// See `createSpeaker` in `MicrophoneDriver.cpp`.
const UID: &str = "macrdp-speaker";

/// `kIOReturnUnsupported`, what a driver from before the speaker answers. macOS
/// keeps an updated driver's old version running while Core Audio uses it.
const UNSUPPORTED: i32 = 0xE000_02C7_u32 as i32;

pub struct Speaker(Connection);

impl Speaker {
    /// Show the speaker and make it the Mac's output. `None` without the driver.
    /// Waits for Core Audio, which takes a moment to find the device.
    pub fn open() -> Option<Self> {
        let connection = Connection::open()?;
        // The session before this one may be giving it back right now.
        let give_up = Instant::now() + Duration::from_secs(1);
        let mut shown = connection.show_speaker();
        while shown == Err(IN_USE) && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(50));
            shown = connection.show_speaker();
        }
        if let Err(status) = shown {
            if status == IN_USE {
                warn!("speaker: another person's session on this Mac has it");
            } else if status == UNSUPPORTED {
                warn!("speaker: macOS still runs an older audio driver; restart this Mac");
            } else {
                warn!(status, "speaker: the driver doesn't show it");
            }
            return None;
        }
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if let Some(device) = crate::core_audio::device(UID) {
                if crate::core_audio::play_on(device) {
                    info!("speaker: the Mac plays on Remote Audio");
                    return Some(Self(connection));
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        warn!("speaker: Core Audio doesn't have it");
        None
    }

    /// Append what was played since the last call, in stereo 16-bit frames at
    /// 44.1 kHz. An error when the driver is gone.
    pub fn read(&self, sound: &mut Vec<u8>) -> Result<(), i32> {
        self.0.read_speaker(sound)
    }
}
