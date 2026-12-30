//! Types the PIN of the virtual smart card ([`crate::login_card`]) at the lock screen or the login window.

use std::sync::atomic::{AtomicBool, Ordering};

static TYPING: AtomicBool = AtomicBool::new(false);

/// Whether a PIN is being typed right now, so that the client's keys have to stay out.
pub fn typing() -> bool {
    TYPING.load(Ordering::Relaxed)
}

/// Types `pin` into the field that has the focus, and Return. False if macOS takes no events from this process.
///
/// In the way that the lock screen is known to accept (`attempt_auto_unlock` in main.rs): a Shift first, which wakes
/// the field and types nothing, then one key at a time. The keys are the keypad's, which are digits on every keyboard
/// layout. If macOS tells how many characters have arrived and it isn't all of them, they are typed again before Return,
/// because a wrong PIN counts.
pub fn type_pin(pin: &str) -> bool {
    type_pin_while(pin, || true)
}

/// The same as long as `may` says so before each key. False if it stopped.
#[cfg(target_os = "macos")]
pub fn type_pin_while(pin: &str, may: impl Fn() -> bool) -> bool {
    use std::thread::sleep;
    use std::time::Duration;

    use core_graphics::event::{CGEvent, CGEventFlags, CGEventType};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    struct Typing;
    impl Drop for Typing {
        fn drop(&mut self) {
            TYPING.store(false, Ordering::Relaxed);
        }
    }
    const KEYPAD: [u16; 10] = [0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5B, 0x5C];
    const SHIFT: u16 = 0x38;
    const DELETE: u16 = 0x33;
    const RETURN: u16 = 0x24;

    let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) else { return false };
    let Some(digits) = pin.chars().map(|c| Some(KEYPAD[c.to_digit(10)? as usize])).collect::<Option<Vec<_>>>() else {
        return false;
    };
    let press = |key: u16| {
        let may = may();
        if may {
            press_with(&source, key);
        }
        may
    };
    // A lock screen that nobody used for 30 seconds rests: it takes keys, but not the Return, until macOS hears of a
    // user. That goes for displays that aren't asleep yet too.
    crate::virtual_display::wake_display();
    crate::virtual_display::wake_displays_and_wait(Duration::from_secs(3));
    sleep(Duration::from_millis(600));
    if !may() {
        return false;
    }
    TYPING.store(true, Ordering::Relaxed);
    let _typing = Typing;
    for flags in [CGEventFlags::CGEventFlagShift, CGEventFlags::empty()] {
        if let Ok(event) = CGEvent::new_keyboard_event(source.clone(), SHIFT, true) {
            event.set_flags(flags);
            event.set_type(CGEventType::FlagsChanged);
            event.post(crate::console::event_tap());
        }
    }
    sleep(Duration::from_millis(250));
    for _ in 0..3 {
        // What was typed there before.
        for _ in 0..12 {
            if !press(DELETE) {
                return false;
            }
        }
        sleep(Duration::from_millis(150));
        if !digits.iter().copied().all(press) {
            return false;
        }
        sleep(Duration::from_millis(150));
        let arrived = crate::input::password_field_length();
        tracing::info!(typed = digits.len(), ?arrived, "typed the PIN of the login card");
        // 0 is also what a field says that keeps its length to itself.
        if arrived.is_none_or(|arrived| arrived == 0 || arrived == digits.len()) {
            break;
        }
    }
    press(RETURN)
}

#[cfg(target_os = "macos")]
fn press_with(source: &core_graphics::event_source::CGEventSource, key: u16) {
    for down in [true, false] {
        if let Ok(event) = core_graphics::event::CGEvent::new_keyboard_event(source.clone(), key, down) {
            event.set_flags(core_graphics::event::CGEventFlags::empty());
            event.post(crate::console::event_tap());
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(25));
}

/// Presses one key, by its Mac key code.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn press_key(key: u16) {
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    if let Ok(source) = CGEventSource::new(CGEventSourceStateID::CombinedSessionState) {
        press_with(&source, key);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn type_pin_while(_pin: &str, _may: impl Fn() -> bool) -> bool {
    false
}
