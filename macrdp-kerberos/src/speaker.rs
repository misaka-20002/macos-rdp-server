//! `--remote-speaker`: while a client takes the sound, the Mac plays on a speaker
//! of its own, "Remote Audio", as Windows does in a session. The Mac's speakers
//! are silent, and its volume is the volume of the session.
//!
//! The speaker is in the app's audio driver, and only there while this
//! connection is open. When it goes, also because the server crashed, macOS goes
//! back to the output device from before.

use std::time::{Duration, Instant};

use tracing::{info, warn};

use crate::audio_driver::Connection;

/// See `createSpeaker` in `MicrophoneDriver.cpp`.
const UID: &str = "macrdp-speaker";

pub struct Speaker(Connection);

impl Speaker {
    /// Show the speaker and make it the Mac's output. `None` without the driver.
    /// Waits for Core Audio, which takes a moment to find the device.
    pub fn open() -> Option<Self> {
        let connection = Connection::open()?;
        if let Err(status) = connection.show_speaker() {
            warn!(status, "speaker: the driver doesn't show it");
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
