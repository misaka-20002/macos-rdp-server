//! The volume and playback keys of the client's keyboard. macOS has no virtual
//! keycodes for them that post like other keys: they are system events, which
//! also show the volume on the screen as the Mac's own keys do.

/// PS/2 Set 1 extended scancode → `NX_KEYTYPE_*` (`<IOKit/hidsystem/ev_keymap.h>`).
pub(crate) fn media_key(scancode: u8, extended: bool) -> Option<u8> {
    if !extended {
        return None;
    }
    Some(match scancode {
        0x30 => 0,  // volume up
        0x2E => 1,  // volume down
        0x20 => 7,  // mute
        0x22 => 16, // play or pause
        0x19 => 17, // next
        0x10 => 18, // previous
        _ => return None,
    })
}

/// What the event says about the key.
fn event_data(key: u8, down: bool) -> isize {
    let state = if down { 0xA } else { 0xB };
    (isize::from(key) << 16) | (state << 8)
}

pub(crate) fn post(key: u8, down: bool) {
    use objc2::encode::{Encoding, RefEncode};
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_foundation::NSPoint;

    #[repr(C)]
    struct CGEvent([u8; 0]);
    // SAFETY: the type that `-[NSEvent CGEvent]` points to.
    unsafe impl RefEncode for CGEvent {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("__CGEvent", &[]));
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventPost(tap: u32, event: *mut CGEvent);
    }

    const SYSTEM_DEFINED: usize = 14; // NSEventTypeSystemDefined
    const AUX_CONTROL_BUTTONS: i16 = 8; // NX_SUBTYPE_AUX_CONTROL_BUTTONS
    const HID_TAP: u32 = 0; // kCGHIDEventTap
    let state: usize = if down { 0xA00 } else { 0xB00 };
    // SAFETY: the arguments have the types that the methods take. Both objects
    // belong to the caller's autorelease pool, which outlives this call.
    unsafe {
        let event: *mut AnyObject = msg_send![
            class!(NSEvent),
            otherEventWithType: SYSTEM_DEFINED,
            location: NSPoint::new(0.0, 0.0),
            modifierFlags: state,
            timestamp: 0.0f64,
            windowNumber: 0isize,
            context: std::ptr::null_mut::<AnyObject>(),
            subtype: AUX_CONTROL_BUTTONS,
            data1: event_data(key, down),
            data2: -1isize
        ];
        if event.is_null() {
            return;
        }
        let event: *mut CGEvent = msg_send![event, CGEvent];
        if !event.is_null() {
            CGEventPost(HID_TAP, event);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_extended_scancodes_are_media_keys() {
        assert_eq!(media_key(0x30, true), Some(0));
        assert_eq!(media_key(0x2E, true), Some(1));
        assert_eq!(media_key(0x20, true), Some(7));
        // B, C and D.
        for scancode in [0x30, 0x2E, 0x20] {
            assert_eq!(media_key(scancode, false), None);
        }
        assert_eq!(media_key(0x48, true), None);
    }

    #[test]
    fn no_media_key_is_also_an_ordinary_key() {
        for scancode in 0..=u8::MAX {
            if media_key(scancode, true).is_some() {
                let ordinary = super::super::scancodes::scancode_to_cgkeycode(scancode, true);
                assert_eq!(ordinary, None, "{scancode:#x}");
            }
        }
    }

    #[test]
    fn the_event_has_the_key_and_its_state() {
        assert_eq!(event_data(7, true), 0x70A00);
        assert_eq!(event_data(7, false), 0x70B00);
    }

    /// Makes real events, which checks the types of the calls, for a key that
    /// doesn't exist.
    #[test]
    fn events_are_made_and_posted() {
        objc2::rc::autoreleasepool(|_| {
            post(0x7F, true);
            post(0x7F, false);
        });
    }
}
