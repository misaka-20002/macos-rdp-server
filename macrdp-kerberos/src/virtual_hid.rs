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
pub use macos::{display_uuid, process, Device, Service};

#[cfg(not(target_os = "macos"))]
pub struct Device;

#[cfg(not(target_os = "macos"))]
impl Device {
    pub fn new(
        _description: &Description<'_>,
        _received: impl Fn(Option<&[u8]>) + Send + 'static,
        _service: impl FnOnce(Service),
    ) -> Option<Self> {
        None
    }

    pub fn send(&self, _report: &[u8]) {}
}

#[cfg(not(target_os = "macos"))]
pub struct Service;

#[cfg(not(target_os = "macos"))]
impl Service {
    pub fn clients(&self) -> Vec<crate::security_key::Client> {
        Vec::new()
    }
}

#[cfg(not(target_os = "macos"))]
pub fn process(_pid: i32) -> Option<crate::security_key::Process> {
    None
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_void};
    use std::ptr;

    use block2::RcBlock;
    use core_foundation::base::{CFType, CFTypeRef, TCFType};
    use core_foundation::data::CFData;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;
    use core_foundation::string::{CFString, CFStringRef};

    use super::Description;
    use crate::security_key::{Client, Process};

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
        fn IOHIDUserDeviceCopyService(device: DeviceRef) -> u32;
        fn IORegistryEntryGetChildIterator(entry: u32, plane: *const c_char, children: *mut u32) -> i32;
        fn IOIteratorNext(iterator: u32) -> u32;
        fn IORegistryEntryGetRegistryEntryID(entry: u32, id: *mut u64) -> i32;
        fn IORegistryEntryCreateCFProperty(
            entry: u32,
            key: CFStringRef,
            allocator: *const c_void,
            options: u32,
        ) -> CFTypeRef;
        fn IOObjectRelease(object: u32) -> i32;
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
        /// `received` gets the reports that macOS sends to the device, None for one that isn't for it. `service` gets
        /// the device as others see it, before the first report. `None` when macOS refuses, and off the Mac's screen,
        /// where the device could act on another person's desktop.
        pub fn new(
            description: &Description<'_>,
            received: impl Fn(Option<&[u8]>) + Send + 'static,
            service: impl FnOnce(Service),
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
                        received(Some(unsafe {
                            std::slice::from_raw_parts(report, usize::try_from(length).unwrap_or(0))
                        }));
                    } else {
                        received(None);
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
                service(Service(IOHIDUserDeviceCopyService(device)));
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

    /// A device in macOS's registry.
    pub struct Service(u32);

    impl Service {
        /// The programs that have the device open.
        pub fn clients(&self) -> Vec<Client> {
            let mut clients = Vec::new();
            below(self.0, &mut clients);
            clients
        }
    }

    impl Drop for Service {
        fn drop(&mut self) {
            // SAFETY: this type has the only reference. 0 is none, which macOS refuses.
            unsafe { IOObjectRelease(self.0) };
        }
    }

    fn below(entry: u32, clients: &mut Vec<Client>) {
        let mut children = 0;
        // SAFETY: the entry is alive or 0, and `children` writable. What is found is released once.
        unsafe {
            if IORegistryEntryGetChildIterator(entry, c"IOService".as_ptr(), &mut children) != 0 {
                return;
            }
            loop {
                let child = IOIteratorNext(children);
                if child == 0 {
                    break;
                }
                clients.extend(client(child));
                below(child, clients);
                IOObjectRelease(child);
            }
            IOObjectRelease(children);
        }
    }

    /// The entry, if it is a program's connection.
    fn client(entry: u32) -> Option<Client> {
        let creator = property(entry, "IOUserClientCreator")?.downcast_into::<CFString>()?.to_string();
        let pid = creator.strip_prefix("pid ")?.split(',').next()?.parse().ok()?;
        let state = property(entry, "DebugState")?.downcast_into::<CFDictionary>()?;
        let sent = state.find(CFString::from_static_string("SetReportCnt").as_CFTypeRef()).and_then(|sent| {
            // SAFETY: the dictionary holds objects of CoreFoundation, alive as long as it is.
            unsafe { CFType::wrap_under_get_rule(*sent) }.downcast_into::<CFNumber>()?.to_i64()
        })?;
        let mut id = 0;
        // SAFETY: as above; `id` is writable.
        (unsafe { IORegistryEntryGetRegistryEntryID(entry, &mut id) } == 0).then_some(Client { id, pid, sent: sent as u32 })
    }

    fn property(entry: u32, key: &'static str) -> Option<CFType> {
        let key = CFString::from_static_string(key);
        // SAFETY: the entry is alive. The property is null or an object that the caller owns.
        unsafe {
            let value = IORegistryEntryCreateCFProperty(entry, key.as_concrete_TypeRef(), ptr::null(), 0);
            (!value.is_null()).then(|| CFType::wrap_under_create_rule(value))
        }
    }

    /// None if there is no such process. proc_pidinfo says nothing of other people's without root.
    pub fn process(pid: i32) -> Option<Process> {
        // `struct kinfo_proc` of sys/sysctl.h, which libc doesn't have, and where in it things are.
        const SIZE: usize = 648;
        const STARTED: usize = 0;
        const PID: usize = 40;
        const REAL_USER: usize = 392;
        const USER: usize = 420;
        let mut query = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PID, pid];
        let mut info = [0u8; SIZE];
        let mut size = SIZE;
        // SAFETY: both are writable and as long as they are said to be.
        let status = unsafe {
            let (query_at, info_at) = (query.as_mut_ptr(), info.as_mut_ptr().cast());
            libc::sysctl(query_at, query.len() as u32, info_at, &mut size, ptr::null_mut(), 0)
        };
        let number = |at: usize| info[at..at + 4].try_into().map(u32::from_ne_bytes).unwrap_or_default();
        // Nothing comes back for one that isn't there.
        (status == 0 && size == SIZE && number(PID) == pid as u32).then(|| Process {
            uids: [number(USER), number(REAL_USER)],
            started: (
                info[STARTED..STARTED + 8].try_into().map(u64::from_ne_bytes).unwrap_or_default(),
                number(STARTED + 8).into(),
            ),
        })
    }

    impl Drop for Device {
        fn drop(&mut self) {
            // SAFETY: canceled once, here; the cancel handler releases it.
            unsafe { IOHIDUserDeviceCancel(self.device) }
        }
    }
}
