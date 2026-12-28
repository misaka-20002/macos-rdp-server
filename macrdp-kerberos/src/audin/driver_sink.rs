//! Mic feed for the app's own microphone driver
//! (`packaging-kerberos/microphone-driver`, installed by `system_extension`).
//! Unlike the plug-in that `shm_sink` feeds, the driver is inside the app, needs
//! no administrator's password, and takes sound from this app only.

use std::ffi::{c_char, c_void};
use std::ptr;

use ironrdp_rdpsnd::pdu::AudioFormat;
use ironrdp_server::AudinSampleSink;
use tracing::{info, warn};

type Port = u32;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceNameMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(main_port: Port, matching: *mut c_void) -> Port;
    fn IOServiceOpen(service: Port, task: Port, kind: u32, connection: *mut Port) -> i32;
    fn IOServiceClose(connection: Port) -> i32;
    fn IOObjectRelease(object: Port) -> i32;
    fn IOConnectCallStructMethod(
        connection: Port,
        selector: u32,
        input: *const c_void,
        input_size: usize,
        output: *mut c_void,
        output_size: *mut usize,
    ) -> i32;
}

extern "C" {
    static mach_task_self_: Port;
}

/// The driver's call (see `MicrophoneClient.cpp`).
const SOUND: u32 = 0;
/// The most that IOKit copies in one call.
const MAX_CALL: usize = 4096;

/// A connection to the driver. The driver forgets the sound when it closes.
struct Connection(Port);

impl Connection {
    /// `None` while the driver isn't running.
    fn open() -> Option<Self> {
        // SAFETY: the arguments are live objects of the declared types;
        // `IOServiceGetMatchingService` takes over the matching dictionary.
        unsafe {
            let matching = IOServiceNameMatching(c"MicrophoneDriver".as_ptr());
            let service = IOServiceGetMatchingService(0, matching);
            if service == 0 {
                warn!("mic feed: the microphone driver isn't running");
                return None;
            }
            let mut connection = 0;
            let status = IOServiceOpen(service, mach_task_self_, 0, &mut connection);
            IOObjectRelease(service);
            if status != 0 {
                warn!(
                    status,
                    "mic feed: the microphone driver refused the connection"
                );
                return None;
            }
            Some(Self(connection))
        }
    }

    fn send(&self, sound: &[u8]) -> Result<(), i32> {
        for part in sound.chunks(MAX_CALL) {
            // SAFETY: the connection lives until `drop`; the bytes are copied.
            let status = unsafe {
                IOConnectCallStructMethod(
                    self.0,
                    SOUND,
                    part.as_ptr().cast(),
                    part.len(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if status != 0 {
                return Err(status);
            }
        }
        Ok(())
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: closed once, here.
        unsafe { IOServiceClose(self.0) };
    }
}

/// Connects once the client has negotiated its microphone, and disconnects when
/// the session ends.
#[derive(Default)]
pub struct DriverSink {
    connection: Option<Connection>,
    mono: bool,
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
        if let Err(status) = connection.send(&stereo(data, self.mono)) {
            warn!(status, "mic feed: the microphone driver stopped");
            self.connection = None;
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
