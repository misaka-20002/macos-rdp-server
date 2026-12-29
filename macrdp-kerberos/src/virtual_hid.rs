//! Virtual HID devices: IOKit's `IOHIDUserDevice`. macOS makes one only for a program with the
//! `com.apple.developer.hid.virtual.device` entitlement and the Accessibility permission.

/// What macOS is told about a device.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub struct Description<'a> {
    pub name: &'a str,
    pub product: i32,
    pub report_descriptor: &'a [u8],
    /// Usage page and usage.
    pub usage: (i32, i32),
    /// The display that a touch screen belongs to.
    pub display_uuid: Option<&'a str>,
}

#[cfg(target_os = "macos")]
pub use macos::{display_uuid, Device};

#[cfg(not(target_os = "macos"))]
pub struct Device;

#[cfg(not(target_os = "macos"))]
impl Device {
    pub fn new(
        _description: &Description<'_>,
        _received: impl Fn(&[u8]) + Send + 'static,
    ) -> Option<Self> {
        None
    }

    pub fn send(&self, _report: &[u8]) {}
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_void};
    use std::ptr;

    use block2::RcBlock;
    use core_foundation::base::{CFType, TCFType as _};
    use core_foundation::data::CFData;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;
    use core_foundation::string::{CFString, CFStringRef};

    use super::Description;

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

    #[link(name = "ColorSync", kind = "framework")]
    extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *const c_void;
    }

    extern "C" {
        fn dispatch_queue_create(label: *const c_char, attributes: *const c_void) -> Queue;
        fn dispatch_release(queue: Queue);
        fn mach_absolute_time() -> u64;
        fn CFUUIDCreateString(allocator: *const c_void, uuid: *const c_void) -> CFStringRef;
        fn CFRelease(object: *const c_void);
    }

    /// `None` when there is no such display.
    pub fn display_uuid(display: u32) -> Option<String> {
        // SAFETY: both calls return objects that this function owns, or null.
        unsafe {
            let uuid = CGDisplayCreateUUIDFromDisplayID(display);
            if uuid.is_null() {
                return None;
            }
            let text = CFUUIDCreateString(ptr::null(), uuid);
            CFRelease(uuid);
            (!text.is_null()).then(|| CFString::wrap_under_create_rule(text).to_string())
        }
    }

    pub struct Device {
        device: DeviceRef,
        /// It may be used while this session is off the Mac's screen.
        off_screen: bool,
    }

    /// For tests, with `--virtual-display-serial`: macOS finds a touch screen's display by UUID. With
    /// the same UUID as the display on the Mac's screen, the fingers land on that person's desktop.
    const TOUCH_OFF_SCREEN: &str = "MACRDP_TOUCH_OFF_SCREEN";

    // SAFETY: IOHIDUserDevice's functions may be called from any thread; this
    // type only adds the one reference that `drop` gives up.
    unsafe impl Send for Device {}
    unsafe impl Sync for Device {}

    impl Device {
        /// `received` gets the reports that macOS sends to the device. `None` when macOS refuses,
        /// and off the Mac's screen, where the device could act on another person's desktop.
        pub fn new(
            description: &Description<'_>,
            received: impl Fn(&[u8]) + Send + 'static,
        ) -> Option<Self> {
            let off_screen = description.display_uuid.is_some()
                && crate::config_bool::env(TOUCH_OFF_SCREEN, false);
            if !off_screen && !crate::console::on_console() {
                return None;
            }
            let number = |n: i32| CFNumber::from(n).as_CFType();
            let string = |s: &str| CFString::new(s).as_CFType();
            let descriptor = CFData::from_buffer(description.report_descriptor).as_CFType();
            let mut properties: Vec<(CFString, CFType)> = [
                ("ReportDescriptor", descriptor),
                // 0x1209: pid.codes' ID, with product IDs for tests, not a vendor's.
                ("VendorID", number(0x1209)),
                ("ProductID", number(description.product)),
                ("Product", string(description.name)),
                ("Manufacturer", string("macOS RDP Server")),
                ("Transport", string("Virtual")),
                ("PrimaryUsagePage", number(description.usage.0)),
                ("PrimaryUsage", number(description.usage.1)),
            ]
            .into_iter()
            .map(|(k, v)| (CFString::new(k), v))
            .collect();
            if let Some(uuid) = description.display_uuid {
                properties.push((CFString::new("displayUUID"), string(uuid)));
            }
            let properties = CFDictionary::from_CFType_pairs(&properties);

            let set_report = RcBlock::new(
                move |kind: u32, _id: u32, report: *const u8, length: isize| -> i32 {
                    // Off the screen it comes from another person's programs.
                    let ours = off_screen || crate::console::on_console();
                    if ours && kind == REPORT_TYPE_OUTPUT && !report.is_null() {
                        // SAFETY: macOS passes `length` readable bytes for the call.
                        received(unsafe {
                            std::slice::from_raw_parts(report, usize::try_from(length).unwrap_or(0))
                        });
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
                let queue = dispatch_queue_create(c"macrdp.virtual-hid".as_ptr(), ptr::null());
                IOHIDUserDeviceRegisterSetReportBlock(device, &set_report);
                IOHIDUserDeviceSetDispatchQueue(device, queue);
                let release = RcBlock::new(move || {
                    CFRelease(device);
                    dispatch_release(queue);
                });
                IOHIDUserDeviceSetCancelHandler(device, &release);
                IOHIDUserDeviceActivate(device);
                Some(Self { device, off_screen })
            }
        }

        pub fn send(&self, report: &[u8]) {
            if !self.off_screen && !crate::console::on_console() {
                return;
            }
            // SAFETY: the device lives until `drop`, and copies the report.
            let status = unsafe {
                IOHIDUserDeviceHandleReportWithTimeStamp(
                    self.device,
                    mach_absolute_time(),
                    report.as_ptr(),
                    report.len() as isize,
                )
            };
            if status != 0 {
                tracing::debug!(status, "virtual HID device: a report was not delivered");
            }
        }
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: canceled once, here; the cancel handler releases it.
            unsafe { IOHIDUserDeviceCancel(self.device) }
        }
    }
}
