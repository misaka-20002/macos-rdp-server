//! The virtual HID device: IOKit's `IOHIDUserDevice`. macOS creates one only for
//! a process with the `com.apple.developer.hid.virtual.device` entitlement.

use tokio::sync::mpsc;

use super::Report;

#[cfg(target_os = "macos")]
pub use macos::Device;

#[cfg(not(target_os = "macos"))]
pub struct Device;

#[cfg(not(target_os = "macos"))]
impl Device {
    pub fn new(_reports: mpsc::UnboundedSender<Report>) -> Option<Self> {
        None
    }

    pub fn send(&self, _report: &Report) {}
}

/// One 64-byte report each way, on the FIDO usage page.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const DESCRIPTOR: [u8; 34] = [
    0x06, 0xD0, 0xF1, // usage page: FIDO alliance
    0x09, 0x01, // usage: authenticator
    0xA1, 0x01, // collection: application
    0x09, 0x20, 0x15, 0x00, 0x26, 0xFF, 0x00, // data in, 0 to 255
    0x75, 0x08, 0x95, 0x40, 0x81, 0x02, // 64 bytes
    0x09, 0x21, 0x15, 0x00, 0x26, 0xFF, 0x00, // data out, 0 to 255
    0x75, 0x08, 0x95, 0x40, 0x91, 0x02, // 64 bytes
    0xC0,
];

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_void};
    use std::ptr;

    use block2::RcBlock;
    use core_foundation::base::{CFType, TCFType as _};
    use core_foundation::data::CFData;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;

    use super::{mpsc, Report, DESCRIPTOR};

    type DeviceRef = *mut c_void;
    type Queue = *mut c_void;
    type SetReport = block2::Block<dyn Fn(u32, u32, *const u8, isize) -> i32>;
    const REPORT_TYPE_OUTPUT: u32 = 1;

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOHIDUserDeviceCreateWithProperties(
            allocator: *const c_void,
            properties: CFDictionaryRef,
            options: u32,
        ) -> DeviceRef;
        fn IOHIDUserDeviceRegisterSetReportBlock(device: DeviceRef, block: &SetReport);
        fn IOHIDUserDeviceSetDispatchQueue(device: DeviceRef, queue: Queue);
        fn IOHIDUserDeviceSetCancelHandler(device: DeviceRef, handler: &block2::Block<dyn Fn()>);
        fn IOHIDUserDeviceActivate(device: DeviceRef);
        fn IOHIDUserDeviceCancel(device: DeviceRef);
        fn IOHIDUserDeviceHandleReportWithTimeStamp(
            device: DeviceRef,
            timestamp: u64,
            report: *const u8,
            length: isize,
        ) -> i32;
    }

    extern "C" {
        fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> Queue;
        fn dispatch_release(queue: Queue);
        fn mach_absolute_time() -> u64;
        fn CFRelease(object: *const c_void);
    }

    pub struct Device(DeviceRef);

    // SAFETY: IOHIDUserDevice's functions may be called from any thread; this
    // type only adds the one reference that `drop` gives up.
    unsafe impl Send for Device {}
    unsafe impl Sync for Device {}

    impl Device {
        /// `None` when macOS refuses, as it does without the entitlement.
        pub fn new(reports: mpsc::UnboundedSender<Report>) -> Option<Self> {
            let number = |n: i32| CFNumber::from(n).as_CFType();
            let string = |s: &str| CFString::new(s).as_CFType();
            let properties: Vec<(CFString, CFType)> = [
                (
                    "ReportDescriptor",
                    CFData::from_buffer(&DESCRIPTOR).as_CFType(),
                ),
                // 0x1209/0x0001: pid.codes' IDs for tests, not a vendor's.
                ("VendorID", number(0x1209)),
                ("ProductID", number(0x0001)),
                ("Product", string("Remote client's authenticator")),
                ("Manufacturer", string("macOS RDP Server")),
                ("Transport", string("Virtual")),
            ]
            .into_iter()
            .map(|(k, v)| (CFString::new(k), v))
            .collect();
            let properties = CFDictionary::from_CFType_pairs(&properties);

            let set_report = RcBlock::new(
                move |kind: u32, _id: u32, report: *const u8, length: isize| -> i32 {
                    if kind != REPORT_TYPE_OUTPUT || report.is_null() {
                        return 0;
                    }
                    // SAFETY: macOS passes `length` readable bytes for the call.
                    let data = unsafe {
                        std::slice::from_raw_parts(report, usize::try_from(length).unwrap_or(0))
                    };
                    if let Ok(report) = data.try_into() {
                        let _ = reports.send(report);
                    } else {
                        tracing::debug!(length, "security key: a report of another size");
                    }
                    0
                },
            );
            // SAFETY: the arguments are live objects of the declared types. The
            // device copies the blocks. It is released in the cancel handler,
            // after the last call to them, as the header asks.
            unsafe {
                let device = IOHIDUserDeviceCreateWithProperties(
                    ptr::null(),
                    properties.as_concrete_TypeRef(),
                    0,
                );
                if device.is_null() {
                    return None;
                }
                let queue = dispatch_queue_create(c"macrdp.security-key".as_ptr(), ptr::null());
                IOHIDUserDeviceRegisterSetReportBlock(device, &set_report);
                IOHIDUserDeviceSetDispatchQueue(device, queue);
                let release = RcBlock::new(move || {
                    CFRelease(device);
                    dispatch_release(queue);
                });
                IOHIDUserDeviceSetCancelHandler(device, &release);
                IOHIDUserDeviceActivate(device);
                Some(Self(device))
            }
        }

        pub fn send(&self, report: &Report) {
            // SAFETY: the device lives until `drop`, and copies the report.
            let status = unsafe {
                IOHIDUserDeviceHandleReportWithTimeStamp(
                    self.0,
                    mach_absolute_time(),
                    report.as_ptr(),
                    report.len() as isize,
                )
            };
            if status != 0 {
                tracing::debug!(status, "security key: a report was not delivered");
            }
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: canceled once, here; the cancel handler releases it.
            unsafe { IOHIDUserDeviceCancel(self.0) }
        }
    }
}
