//! The connection to the app's own audio driver
//! (`packaging-kerberos/microphone-driver`), which has the microphone that
//! `audin::driver_sink` feeds and the speaker that `speaker` listens to. It takes
//! connections from this app only.

use std::ffi::{c_char, c_void};
use std::ptr;

use tracing::warn;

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

/// The driver's calls (see `MicrophoneClient.cpp`).
const SOUND: u32 = 0;
const SHOW_SPEAKER: u32 = 1;
const PLAYED: u32 = 2;
/// `kIOReturnExclusiveAccess`: another session has the microphone or the speaker.
pub const IN_USE: i32 = 0xE000_02C5_u32 as i32;
/// The most that IOKit copies in one call.
const MAX_CALL: usize = 4096;

/// A connection to the driver. When it closes, also because this program ended,
/// the driver forgets the microphone's sound and takes the speaker away.
pub struct Connection(Port);

impl Connection {
    /// `None` while the driver isn't running.
    pub fn open() -> Option<Self> {
        // SAFETY: the arguments are live objects of the declared types;
        // `IOServiceGetMatchingService` takes over the matching dictionary.
        unsafe {
            let matching = IOServiceNameMatching(c"MicrophoneDriver".as_ptr());
            let service = IOServiceGetMatchingService(0, matching);
            if service == 0 {
                warn!("audio driver: not running");
                return None;
            }
            let mut connection = 0;
            let status = IOServiceOpen(service, mach_task_self_, 0, &mut connection);
            IOObjectRelease(service);
            if status != 0 {
                warn!(status, "audio driver: refused the connection");
                return None;
            }
            Some(Self(connection))
        }
    }

    fn call(&self, selector: u32, input: &[u8], output: &mut [u8]) -> Result<usize, i32> {
        let mut size = output.len();
        let output = if output.is_empty() {
            ptr::null_mut()
        } else {
            output.as_mut_ptr()
        };
        let input_start = if input.is_empty() {
            ptr::null()
        } else {
            input.as_ptr()
        };
        // SAFETY: the connection lives until `drop`; the input is copied, and at
        // most `size` bytes are written to the output, which is that long.
        let status = unsafe {
            IOConnectCallStructMethod(
                self.0,
                selector,
                input_start.cast(),
                input.len(),
                output.cast(),
                &mut size,
            )
        };
        if status == 0 {
            Ok(size)
        } else {
            Err(status)
        }
    }

    /// Sound for the microphone, in stereo 16-bit frames.
    pub fn send(&self, sound: &[u8]) -> Result<(), i32> {
        for part in sound.chunks(MAX_CALL) {
            self.call(SOUND, part, &mut [])?;
        }
        Ok(())
    }

    /// Show the speaker to the Mac, for as long as this connection is open.
    pub fn show_speaker(&self) -> Result<(), i32> {
        self.call(SHOW_SPEAKER, &[], &mut []).map(|_| ())
    }

    /// Append what was played on the speaker since the last call.
    pub fn read_speaker(&self, sound: &mut Vec<u8>) -> Result<(), i32> {
        let mut part = [0; MAX_CALL];
        loop {
            let size = self.call(PLAYED, &[], &mut part)?.min(part.len());
            sound.extend_from_slice(&part[..size]);
            if size < part.len() {
                return Ok(());
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: closed once, here.
        unsafe { IOServiceClose(self.0) };
    }
}
