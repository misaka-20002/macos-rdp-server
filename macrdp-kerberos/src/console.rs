//! Whether this login session is the one on the Mac's own screen.
//!
//! macOS can keep a second person's desktop running off the screen (fast user switching, Screen
//! Sharing). There, events posted at the HID level don't reach this session, and virtual HID devices
//! act on the desktop on the screen, which is another person's. So does a touch screen that names its
//! display: this session's display can have the same UUID as the one on the screen. New virtual
//! displays go to that desktop. So off the screen, input is posted to this session only, and the session is
//! captured on the display that macOS gave it.

#[cfg(target_os = "macos")]
pub use macos::{event_tap, on_console, switch_to_login_window};

#[cfg(not(target_os = "macos"))]
pub fn on_console() -> bool {
    true
}

#[cfg(not(target_os = "macos"))]
pub fn switch_to_login_window() -> bool {
    false
}

/// Waits until this session has been on the Mac's screen, or off it, for some seconds while it was the other way
/// round before (`before`). Someone passing through the login window doesn't count.
pub async fn moved(before: bool) {
    wait_for_move(before, on_console).await;
}

async fn wait_for_move(before: bool, on_console: impl Fn() -> bool) {
    const SECONDS: u32 = 3;
    let mut seen = 0;
    while seen < SECONDS {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        seen = if on_console() == before { 0 } else { seen + 1 };
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    /// Off for two seconds, back, then off for good.
    #[tokio::test(start_paused = true)]
    async fn only_a_move_that_lasts_counts() {
        let asked = Cell::new(0);
        super::wait_for_move(true, || {
            asked.set(asked.get() + 1);
            !(matches!(asked.get(), 2 | 3) || asked.get() >= 6)
        })
        .await;
        assert_eq!(asked.get(), 8);
    }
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

    /// Show the Mac's login window, as "Login Window..." in the user menu does. This desktop goes on behind it.
    /// True once it is off the screen.
    pub fn switch_to_login_window() -> bool {
        let gone = || ask() == Some(false);
        if gone() {
            return true;
        }
        // SAFETY: loads a system library and looks up a function that takes nothing and returns a status.
        let status = unsafe {
            let path = c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login";
            let library = libc::dlopen(path.as_ptr(), libc::RTLD_LAZY);
            if library.is_null() {
                return false;
            }
            let function = libc::dlsym(library, c"SACSwitchToLoginWindow".as_ptr());
            if function.is_null() {
                tracing::warn!("login window: SACSwitchToLoginWindow not found");
                return false;
            }
            std::mem::transmute::<*mut libc::c_void, unsafe extern "C" fn() -> i32>(function)()
        };
        tracing::info!(status, "login window requested");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !gone() {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }
}
