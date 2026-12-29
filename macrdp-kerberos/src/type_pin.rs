//! Types the PIN of the virtual smart card ([`crate::login_card`]) at the lock screen or the login window.

/// Types `pin` into the field that has the focus, and Return. False if macOS takes no events from this process.
///
/// In the way that the lock screen is known to accept (`attempt_auto_unlock` in main.rs): a Shift first, which wakes
/// the field and types nothing, then one key at a time. The keys are the keypad's, which are digits on every keyboard
/// layout.
#[cfg(target_os = "macos")]
pub fn type_pin(pin: &str) -> bool {
    use std::thread::sleep;
    use std::time::Duration;

    use core_graphics::event::{CGEvent, CGEventFlags, CGEventType};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    const KEYPAD: [u16; 10] = [0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5B, 0x5C];
    const SHIFT: u16 = 0x38;
    const DELETE: u16 = 0x33;
    const RETURN: u16 = 0x24;

    let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else { return false };
    let Some(digits) = pin.chars().map(|c| Some(KEYPAD[c.to_digit(10)? as usize])).collect::<Option<Vec<_>>>() else {
        return false;
    };
    let press = |key: u16| {
        for down in [true, false] {
            if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), key, down) {
                event.set_flags(CGEventFlags::empty());
                event.post(crate::console::event_tap());
            }
        }
        sleep(Duration::from_millis(25));
    };
    for flags in [CGEventFlags::CGEventFlagShift, CGEventFlags::empty()] {
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), SHIFT, true) {
            event.set_flags(flags);
            event.set_type(CGEventType::FlagsChanged);
            event.post(crate::console::event_tap());
        }
    }
    sleep(Duration::from_millis(250));
    // What was typed there before.
    for _ in 0..12 {
        press(DELETE);
    }
    sleep(Duration::from_millis(150));
    digits.into_iter().for_each(press);
    sleep(Duration::from_millis(150));
    press(RETURN);
    true
}

#[cfg(not(target_os = "macos"))]
pub fn type_pin(_pin: &str) -> bool {
    false
}
