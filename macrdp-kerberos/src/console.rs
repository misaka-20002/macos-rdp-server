//! Whether this login session is the one on the Mac's own screen.
//!
//! macOS can keep a second person's desktop running off the screen (fast user switching, Screen
//! Sharing). There, events posted at the HID level don't reach this session, and virtual HID devices
//! act on the desktop on the screen, which is another person's. So does a touch screen that names its
//! display: this session's display can have the same UUID as the one on the screen. New virtual
//! displays go to that desktop. So off the screen, input is posted to this session only, and the session is
//! captured on the display that macOS gave it.

#[cfg(target_os = "macos")]
pub use macos::{event_tap, on_console};

#[cfg(not(target_os = "macos"))]
pub fn on_console() -> bool {
    true
}

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use core_foundation::base::{CFType, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::string::CFString;
    use core_graphics::event::CGEventTapLocation;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
    }

    /// Asked for each input event, so the answer is kept this long.
    const KEPT: Duration = Duration::from_millis(250);

    static LAST: Mutex<Option<(Instant, bool)>> = Mutex::new(None);

    /// An unknown state counts as on the screen, the normal case.
    pub fn on_console() -> bool {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, on)) = *last {
            if at.elapsed() < KEPT {
                return on;
            }
        }
        let on = ask().unwrap_or(true);
        if last.is_some_and(|(_, before)| before != on) {
            tracing::info!(on, "this session moved on or off the Mac's screen");
        }
        *last = Some((Instant::now(), on));
        on
    }

    fn ask() -> Option<bool> {
        // SAFETY: returns null or a dictionary that the caller owns.
        let session: CFDictionary<CFString, CFType> = unsafe {
            let session = CGSessionCopyCurrentDictionary();
            if session.is_null() {
                return None;
            }
            TCFType::wrap_under_create_rule(session)
        };
        let on = session.find(CFString::from_static_string("kCGSSessionOnConsoleKey"))?;
        on.downcast::<CFBoolean>().map(bool::from)
    }

    /// Where to post input events.
    pub fn event_tap() -> CGEventTapLocation {
        if on_console() {
            CGEventTapLocation::HID
        } else {
            CGEventTapLocation::Session
        }
    }
}
