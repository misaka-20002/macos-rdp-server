//! Whether this login session is the one on the Mac's own screen.
//!
//! macOS can keep a second person's desktop running off the screen (fast user switching, Screen
//! Sharing). There, events posted at the HID level don't reach this session, and virtual HID devices
//! act on the desktop on the screen, which is another person's. So does a touch screen that names its
//! display: this session's display can have the same UUID as the one on the screen. New virtual
//! displays go to that desktop. So off the screen, input is posted to this session only, and the session is
//! captured on the display that macOS gave it.

#[cfg(target_os = "macos")]
pub use macos::{event_tap, on_console, screen, sessions, switch_to_login_window};

/// Whose desktop the Mac's own screen shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Screen {
    LoginWindow,
    Person {
        uid: u32,
        /// The Mac account's short name.
        account: String,
        /// The name that people know them by.
        name: String,
    },
}

#[cfg(not(target_os = "macos"))]
pub fn screen() -> Option<Screen> {
    None
}

#[cfg(not(target_os = "macos"))]
pub fn sessions() -> Vec<crate::login_sessions::Session> {
    Vec::new()
}

#[cfg(not(target_os = "macos"))]
pub fn on_console() -> bool {
    true
}

#[cfg(not(target_os = "macos"))]
pub fn switch_to_login_window() -> bool {
    false
}

/// Where this session was when the server started, if the server starts again after a move ([`moved`]).
static STARTED_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub fn restarts_after_a_move_from(on_console: bool) {
    let _ = STARTED_ON.set(on_console);
}

/// Whether the server is about to start again because its session moved. A client that came now would be dropped, and
/// the desktop locked behind it.
pub fn moving() -> bool {
    STARTED_ON.get().is_some_and(|started| *started != on_console())
}

/// Waits until this session is on the Mac's screen if it was off it before (`before`), or the other way round. It has to
/// be off it for some seconds, because someone passing through the login window doesn't count. It gets there only when
/// its person logs in, whose client is waiting.
pub async fn moved(before: bool) {
    wait_for_move(before, on_console).await;
}

async fn wait_for_move(before: bool, on_console: impl Fn() -> bool) {
    const POLL: std::time::Duration = std::time::Duration::from_millis(250);
    let needed = if before { 12 } else { 1 };
    let mut seen = 0;
    while seen < needed {
        tokio::time::sleep(POLL).await;
        seen = if on_console() == before { 0 } else { seen + 1 };
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    /// Off for two seconds, back, then off for good.
    #[tokio::test(start_paused = true)]
    async fn only_a_move_off_the_screen_that_lasts_counts() {
        let asked = Cell::new(0);
        super::wait_for_move(true, || {
            asked.set(asked.get() + 1);
            !(matches!(asked.get(), 2..=9) || asked.get() >= 12)
        })
        .await;
        assert_eq!(asked.get(), 23);
    }

    #[tokio::test(start_paused = true)]
    async fn a_desktop_that_comes_to_the_screen_counts_at_once() {
        let asked = Cell::new(0);
        super::wait_for_move(false, || {
            asked.set(asked.get() + 1);
            asked.get() == 4
        })
        .await;
        assert_eq!(asked.get(), 4);
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use core_foundation::array::CFArray;
    use core_foundation::base::{CFAllocatorRef, CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;
    use core_foundation::string::{CFString, CFStringRef};
    use core_graphics::event::CGEventTapLocation;

    use super::Screen;
    use crate::login_sessions::Session;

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

    /// A login session as macOS describes it.
    struct Described {
        on_screen: bool,
        session: Session,
        /// The name that people know them by.
        name: Option<String>,
    }

    /// The login sessions of people, asked from outside every login session (the front door is a system daemon). None if
    /// macOS doesn't say.
    fn described() -> Option<Vec<Described>> {
        #[link(name = "IOKit", kind = "framework")]
        extern "C" {
            fn IORegistryGetRootEntry(main_port: u32) -> u32;
            fn IORegistryEntryCreateCFProperty(
                entry: u32,
                key: CFStringRef,
                allocator: CFAllocatorRef,
                options: u32,
            ) -> CFTypeRef;
            fn IOObjectRelease(object: u32) -> i32;
        }
        /// macOS keeps the user IDs below this for itself.
        const FIRST_PERSON: i64 = 500;

        // SAFETY: a port of 0 is the default one. The property is null or an object that the caller owns, and the
        // entry is released once.
        let users: CFType = unsafe {
            let root = IORegistryGetRootEntry(0);
            if root == 0 {
                return None;
            }
            let key = CFString::from_static_string("IOConsoleUsers");
            let users = IORegistryEntryCreateCFProperty(root, key.as_concrete_TypeRef(), std::ptr::null(), 0);
            IOObjectRelease(root);
            if users.is_null() {
                return None;
            }
            TCFType::wrap_under_create_rule(users)
        };
        let users = users.downcast_into::<CFArray>()?;
        let mut sessions = Vec::new();
        for user in &users {
            // SAFETY: the array holds objects of CoreFoundation, alive as long as it is.
            let user: CFType = unsafe { TCFType::wrap_under_get_rule(*user) };
            let Some(user) = user.downcast_into::<CFDictionary>() else { continue };
            let get = |key: &'static str| {
                let key = CFString::from_static_string(key);
                user.find(key.as_CFTypeRef())
                    // SAFETY: as above, with the dictionary.
                    .map(|value| unsafe { CFType::wrap_under_get_rule(*value) })
            };
            let flag = |key| get(key).and_then(|value| value.downcast::<CFBoolean>()).map(bool::from);
            let text = |key| get(key).and_then(|value| value.downcast::<CFString>()).map(|text| text.to_string());
            // While someone is logging in, the screen still belongs to the login window.
            if flag("kCGSessionLoginDoneKey") == Some(false) {
                continue;
            }
            let uid = get("kCGSSessionUserIDKey").and_then(|uid| uid.downcast::<CFNumber>()?.to_i64());
            let (Some(uid), Some(account)) = (uid, text("kCGSSessionUserNameKey")) else { continue };
            let Some(uid) = Some(uid).filter(|uid| *uid >= FIRST_PERSON).and_then(|uid| uid.try_into().ok()) else {
                continue;
            };
            sessions.push(Described {
                on_screen: flag("kCGSSessionOnConsoleKey") == Some(true),
                session: Session { uid, account },
                name: text("kCGSessionLongUserNameKey").filter(|name| !name.is_empty()),
            });
        }
        Some(sessions)
    }

    /// Everyone who is logged in.
    pub fn sessions() -> Vec<Session> {
        described().unwrap_or_default().into_iter().map(|described| described.session).collect()
    }

    /// What is on the screen. None if macOS doesn't say.
    pub fn screen() -> Option<Screen> {
        let shown = described()?.into_iter().find(|described| described.on_screen);
        Some(shown.map_or(Screen::LoginWindow, |Described { session: Session { uid, account }, name, .. }| {
            Screen::Person { uid, name: name.unwrap_or_else(|| account.clone()), account }
        }))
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
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), false));
        true
    }
}
