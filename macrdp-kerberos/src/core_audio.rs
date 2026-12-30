//! The few questions to Core Audio that the server has.

use std::ffi::c_void;

#[repr(C)]
struct AudioObjectPropertyAddress {
    selector: u32,
    scope: u32,
    element: u32,
}

#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        object_id: u32,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        data_size: *mut u32,
        data: *mut c_void,
    ) -> i32;
    fn AudioObjectSetPropertyData(
        object_id: u32,
        address: *const AudioObjectPropertyAddress,
        qualifier_size: u32,
        qualifier: *const c_void,
        data_size: u32,
        data: *const c_void,
    ) -> i32;
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*s)
}

const SYSTEM_OBJECT: u32 = 1; // kAudioObjectSystemObject
const DEFAULT_OUTPUT: u32 = fourcc(b"dOut"); // kAudioHardwarePropertyDefaultOutputDevice
const SYSTEM_OUTPUT: u32 = fourcc(b"sOut"); // kAudioHardwarePropertyDefaultSystemOutputDevice

const fn address(selector: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        selector,
        scope: fourcc(b"glob"),
        element: 0, // the main one
    }
}

fn get_u32(object: u32, selector: u32, qualifier: &[u8]) -> Option<u32> {
    let mut value: u32 = 0;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: all the pointers are live for the call, and `size` is the size of
    // `value`; CoreAudio writes at most `size` bytes.
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &address(selector),
            qualifier.len() as u32,
            if qualifier.is_empty() {
                std::ptr::null()
            } else {
                qualifier.as_ptr().cast()
            },
            &mut size,
            (&mut value as *mut u32).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<u32>()).then_some(value)
}

/// Whether some process is playing to the default output device right now.
/// `None` when CoreAudio can't say.
pub fn output_playing() -> Option<bool> {
    let device = get_u32(SYSTEM_OBJECT, DEFAULT_OUTPUT, &[]).filter(|&device| device != 0)?;
    is_running(device)
}

/// Whether some process is using the device right now.
pub fn is_running(device: u32) -> Option<bool> {
    // kAudioDevicePropertyDeviceIsRunningSomewhere
    get_u32(device, fourcc(b"gone"), &[]).map(|running| running != 0)
}

/// The device with this unique ID, if Core Audio has it now.
pub fn device(uid: &str) -> Option<u32> {
    use core_foundation::base::TCFType as _;
    let uid = core_foundation::string::CFString::new(uid);
    // The qualifier is the reference itself.
    let reference = (uid.as_concrete_TypeRef() as usize).to_ne_bytes();
    // kAudioHardwarePropertyTranslateUIDToDevice
    get_u32(SYSTEM_OBJECT, fourcc(b"uidd"), &reference).filter(|&device| device != 0)
}

/// Make apps play on the device, unless the user has chosen a certain one in the
/// app. Alerts follow if they were on the same device as everything else.
pub fn play_on(device: u32) -> bool {
    let set = |selector| {
        // SAFETY: `device` is live for the call, and as long as stated.
        let status = unsafe {
            AudioObjectSetPropertyData(
                SYSTEM_OBJECT,
                &address(selector),
                0,
                std::ptr::null(),
                size_of::<u32>() as u32,
                (&device as *const u32).cast(),
            )
        };
        status == 0
    };
    let together =
        get_u32(SYSTEM_OBJECT, DEFAULT_OUTPUT, &[]) == get_u32(SYSTEM_OBJECT, SYSTEM_OUTPUT, &[]);
    set(DEFAULT_OUTPUT) && (!together || set(SYSTEM_OUTPUT))
}
