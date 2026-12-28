//! The virtual security key made by the app's own DriverKit driver
//! (`packaging-kerberos/security-key-driver`): installing it and talking to it.
//! Unlike `device`, it needs no entitlement that only Apple can grant, but the
//! user has to allow the driver once in System Settings.

use tokio::sync::mpsc;

use super::Report;

#[cfg(target_os = "macos")]
pub use macos::{install, Device};

#[cfg(not(target_os = "macos"))]
pub struct Device;

#[cfg(not(target_os = "macos"))]
impl Device {
    pub fn new(_reports: mpsc::UnboundedSender<Report>) -> Option<Self> {
        None
    }

    pub fn send(&self, _report: &Report) {}
}

#[cfg(not(target_os = "macos"))]
pub fn install() -> bool {
    false
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_int, c_void, CStr};
    use std::ptr;

    use super::{mpsc, Report};

    type Port = u32;
    type Queue = *mut c_void;
    type NotificationPort = *mut c_void;
    type Callback = unsafe extern "C" fn(*mut c_void, i32, *const u64, u32);
    type Reports = mpsc::UnboundedSender<Report>;

    /// The driver's calls (see `SecurityKeyClient.cpp`).
    const PLUG_IN: u32 = 0;
    const SEND_REPORT: u32 = 1;
    /// A report arrives as this many 64-bit numbers.
    const NUMBERS: usize = size_of::<Report>() / size_of::<u64>();

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOServiceNameMatching(name: *const c_char) -> *mut c_void;
        fn IOServiceGetMatchingService(main_port: Port, matching: *mut c_void) -> Port;
        fn IOServiceOpen(service: Port, task: Port, kind: u32, connection: *mut Port) -> i32;
        fn IOServiceClose(connection: Port) -> i32;
        fn IOObjectRelease(object: Port) -> i32;
        fn IONotificationPortCreate(main_port: Port) -> NotificationPort;
        fn IONotificationPortDestroy(port: NotificationPort);
        fn IONotificationPortSetDispatchQueue(port: NotificationPort, queue: Queue);
        fn IONotificationPortGetMachPort(port: NotificationPort) -> Port;
        fn IOConnectCallAsyncScalarMethod(
            connection: Port,
            selector: u32,
            wake_port: Port,
            reference: *mut u64,
            reference_count: u32,
            input: *const u64,
            input_count: u32,
            output: *mut u64,
            output_count: *mut u32,
        ) -> i32;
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
        fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> Queue;
        fn dispatch_async_f(
            queue: Queue,
            context: *mut c_void,
            work: unsafe extern "C" fn(*mut c_void),
        );
        fn dispatch_release(queue: Queue);
        fn macrdp_install_security_key_driver(report: extern "C" fn(c_int, *const c_char)) -> bool;
    }

    /// Ask macOS to install the driver, or to update it. `false` when this
    /// program has none. The outcome goes to the log.
    pub fn install() -> bool {
        // SAFETY: `installed` is a plain function, callable from any thread.
        unsafe { macrdp_install_security_key_driver(installed) }
    }

    extern "C" fn installed(status: c_int, detail: *const c_char) {
        match status {
            0 => tracing::info!("security key: the driver is installed"),
            1 => tracing::warn!(
                "security key: allow the driver in System Settings > General > Login Items & \
                 Extensions > Driver Extensions"
            ),
            2 => tracing::warn!("security key: the driver will work after this Mac restarts"),
            _ => {
                // SAFETY: a C string that lives for this call.
                let detail = unsafe { CStr::from_ptr(detail) }.to_string_lossy();
                tracing::warn!(%detail, "security key: macOS didn't install the driver");
            }
        }
    }

    pub struct Device {
        connection: Port,
        // Freed on the queue that runs `received`, in `drop`.
        receiver: *mut Receiver,
        queue: Queue,
    }

    struct Receiver {
        port: NotificationPort,
        reports: Reports,
    }

    // SAFETY: IOKit's calls on a connection may come from any thread, and the
    // pointers are only used in `new` and `drop`.
    unsafe impl Send for Device {}
    unsafe impl Sync for Device {}

    impl Device {
        /// `None` while the driver isn't running.
        pub fn new(reports: Reports) -> Option<Self> {
            // SAFETY: the arguments are live objects of the declared types;
            // `IOServiceGetMatchingService` takes over the matching dictionary.
            unsafe {
                let matching = IOServiceNameMatching(c"SecurityKeyDriver".as_ptr());
                let service = IOServiceGetMatchingService(0, matching);
                if service == 0 {
                    return None;
                }
                let mut connection = 0;
                let status = IOServiceOpen(service, mach_task_self_, 0, &mut connection);
                IOObjectRelease(service);
                if status != 0 {
                    tracing::debug!(status, "security key: the driver refused a connection");
                    return None;
                }
                let port = IONotificationPortCreate(0);
                let queue = dispatch_queue_create(c"macrdp.security-key".as_ptr(), ptr::null());
                IONotificationPortSetDispatchQueue(port, queue);
                let receiver = Box::into_raw(Box::new(Receiver { port, reports }));
                let device = Self {
                    connection,
                    receiver,
                    queue,
                };
                // OSAsyncReference64: a reserved entry, the callback, its context.
                let mut reference = [0, received as Callback as usize as u64, receiver as u64];
                let status = IOConnectCallAsyncScalarMethod(
                    connection,
                    PLUG_IN,
                    IONotificationPortGetMachPort(port),
                    reference.as_mut_ptr(),
                    reference.len() as u32,
                    ptr::null(),
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                if status != 0 {
                    tracing::warn!(status, "security key: the driver didn't plug the key in");
                    return None;
                }
                Some(device)
            }
        }

        pub fn send(&self, report: &Report) {
            // SAFETY: the connection lives until `drop`; the report is copied.
            let status = unsafe {
                IOConnectCallStructMethod(
                    self.connection,
                    SEND_REPORT,
                    report.as_ptr().cast(),
                    report.len(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if status != 0 {
                tracing::debug!(status, "security key: a report was not delivered");
            }
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: closed once, here. The queue runs one block at a time, so
            // `release` runs after the last `received`; it keeps itself alive
            // until then.
            unsafe {
                IOServiceClose(self.connection);
                dispatch_async_f(self.queue, self.receiver.cast(), release);
                dispatch_release(self.queue);
            }
        }
    }

    unsafe extern "C" fn release(receiver: *mut c_void) {
        // SAFETY: the pointer from `Box::into_raw` in `new`, given up in `drop`.
        let receiver = unsafe { Box::from_raw(receiver.cast::<Receiver>()) };
        // SAFETY: the port made in `new`, on its own queue.
        unsafe { IONotificationPortDestroy(receiver.port) };
    }

    unsafe extern "C" fn received(
        receiver: *mut c_void,
        status: i32,
        numbers: *const u64,
        count: u32,
    ) {
        if status != 0 || count as usize != NUMBERS {
            return;
        }
        // SAFETY: IOKit passes `count` numbers; `receiver` is freed after this.
        let (receiver, numbers) = unsafe {
            (
                &*receiver.cast::<Receiver>(),
                std::slice::from_raw_parts(numbers, NUMBERS),
            )
        };
        let _ = receiver.reports.send(report(numbers));
    }

    /// The driver copies the 64 bytes into the numbers as they are.
    pub(super) fn report(numbers: &[u64]) -> Report {
        let mut report: Report = [0; size_of::<Report>()];
        for (bytes, number) in report.chunks_exact_mut(size_of::<u64>()).zip(numbers) {
            bytes.copy_from_slice(&number.to_ne_bytes());
        }
        report
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_report_keeps_its_bytes() {
            let bytes: Report = std::array::from_fn(|i| i as u8);
            let numbers: Vec<u64> = bytes
                .chunks_exact(8)
                .map(|b| u64::from_ne_bytes(b.try_into().unwrap()))
                .collect();
            assert_eq!(numbers.len(), NUMBERS);
            assert_eq!(report(&numbers), bytes);
        }

        #[test]
        fn a_program_outside_the_app_has_no_driver() {
            assert!(!install());
        }
    }
}
