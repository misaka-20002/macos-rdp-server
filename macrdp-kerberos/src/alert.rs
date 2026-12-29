//! Messages on the Mac's desktop, in Chinese or English like the settings app.

#[cfg(not(target_os = "macos"))]
use std::time::Duration;

/// Shows a message with an OK button for `time` at most. Doesn't wait.
#[cfg(not(target_os = "macos"))]
pub fn notice(_header: (&str, &str), _message: (&str, &str), _time: Duration) {}

#[cfg(target_os = "macos")]
pub use macos::{chinese, notice};

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::time::Duration;

    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::TCFType;
    use core_foundation::string::{CFString, CFStringRef};

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> CFArrayRef;
        fn CFUserNotificationDisplayNotice(
            timeout: f64,
            flags: usize,
            icon: *const c_void,
            sound: *const c_void,
            localization: *const c_void,
            header: CFStringRef,
            message: CFStringRef,
            button: CFStringRef,
        ) -> i32;
    }

    /// Whether the person uses the Mac in Chinese.
    pub fn chinese() -> bool {
        // SAFETY: returns null or an array of strings that the caller owns.
        let languages: CFArray<CFString> = unsafe {
            let languages = CFLocaleCopyPreferredLanguages();
            if languages.is_null() {
                return false;
            }
            TCFType::wrap_under_create_rule(languages)
        };
        let first = languages.get(0);
        first.is_some_and(|first| first.to_string().starts_with("zh"))
    }

    pub fn notice(header: (&str, &str), message: (&str, &str), time: Duration) {
        const NOTE: usize = 1;
        let chinese = chinese();
        let read = |(zh, en): (&str, &str)| CFString::new(if chinese { zh } else { en });
        let (header, message, button) = (read(header), read(message), read(("好", "OK")));
        // SAFETY: the texts outlive the call, and the other pointers may be null.
        let error = unsafe {
            CFUserNotificationDisplayNotice(
                time.as_secs_f64(),
                NOTE,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                header.as_concrete_TypeRef(),
                message.as_concrete_TypeRef(),
                button.as_concrete_TypeRef(),
            )
        };
        if error != 0 {
            tracing::warn!(error, "couldn't show a message on the desktop");
        }
    }
}
