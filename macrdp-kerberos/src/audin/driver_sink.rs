//! Mic feed for the app's own microphone driver
//! (`packaging-kerberos/microphone-driver`, installed by `system_extension`).
//! Unlike the plug-in that `shm_sink` feeds, the driver is inside the app, needs
//! no administrator's password, and takes sound from this app only.

use ironrdp_rdpsnd::pdu::AudioFormat;
use ironrdp_server::AudinSampleSink;
use tracing::{info, warn};

use crate::audio_driver::{Connection, IN_USE};

/// Connects once the client has negotiated its microphone, and disconnects when
/// the session ends.
#[derive(Default)]
pub struct DriverSink {
    connection: Option<Connection>,
    mono: bool,
    /// Another session has the microphone, and the log says so.
    in_use: bool,
}

impl AudinSampleSink for DriverSink {
    fn on_format(&mut self, format: &AudioFormat) {
        // The protocol layer accepts only 16-bit PCM at the driver's rate.
        self.mono = format.n_channels < 2;
        if self.connection.is_none() {
            self.connection = Connection::open();
        }
        info!(
            channels = format.n_channels,
            rate = format.n_samples_per_sec,
            feeding = self.connection.is_some(),
            "mic feed: negotiated capture format (microphone driver)"
        );
    }

    fn on_data(&mut self, data: &[u8]) {
        let Some(connection) = &self.connection else {
            return;
        };
        match connection.send(&stereo(data, self.mono)) {
            Ok(()) => self.in_use = false,
            Err(IN_USE) => {
                if !std::mem::replace(&mut self.in_use, true) {
                    warn!("mic feed: another session on this Mac has the microphone");
                }
            }
            Err(status) => {
                warn!(status, "mic feed: the microphone driver stopped");
                self.connection = None;
            }
        }
    }
}

/// Whole stereo frames, a mono sample going to both sides.
fn stereo(data: &[u8], mono: bool) -> Vec<u8> {
    if mono {
        data.chunks_exact(2)
            .flat_map(|s| [s[0], s[1], s[0], s[1]])
            .collect()
    } else {
        data[..data.len() - data.len() % 4].to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::stereo;

    #[test]
    fn sound_goes_to_the_driver_in_whole_stereo_frames() {
        assert_eq!(stereo(&[1, 2, 3, 4, 5], true), [1, 2, 1, 2, 3, 4, 3, 4]);
        assert_eq!(stereo(&[1, 2, 3, 4, 5, 6], false), [1, 2, 3, 4]);
        assert!(stereo(&[1], true).is_empty());
    }
}
