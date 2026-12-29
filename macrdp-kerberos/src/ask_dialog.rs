//! The question at a desktop whether another person may have the Mac.

use std::time::Duration;

/// How long the person at the desktop has to answer.
pub const ANSWER_TIME: Duration = Duration::from_secs(30);

/// `name` as the dialog may show it. It comes from the network, by way of the domain.
pub fn readable(name: &str) -> String {
    let mut name: String = name.chars().filter(|c| !c.is_control()).collect();
    if let Some((end, _)) = name.char_indices().nth(64) {
        name.truncate(end);
    }
    name
}

#[cfg(target_os = "macos")]
pub use macos::ask;

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;

    use core_foundation::base::{CFAllocatorRef, CFRelease, TCFType};
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::string::{CFString, CFStringRef};

    type CFUserNotificationRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFUserNotificationAlertHeaderKey: CFStringRef;
        static kCFUserNotificationAlertMessageKey: CFStringRef;
        static kCFUserNotificationDefaultButtonTitleKey: CFStringRef;
        static kCFUserNotificationAlternateButtonTitleKey: CFStringRef;
        fn CFUserNotificationCreate(
            allocator: CFAllocatorRef,
            timeout: f64,
            flags: usize,
            error: *mut i32,
            dictionary: CFDictionaryRef,
        ) -> CFUserNotificationRef;
        /// 0 once there is an answer, something else when `timeout` seconds are over.
        fn CFUserNotificationReceiveResponse(alert: CFUserNotificationRef, timeout: f64, response: *mut usize) -> i32;
        fn CFUserNotificationCancel(alert: CFUserNotificationRef) -> i32;
    }

    const NOTE_ALERT: usize = 1;
    const RESPONSE_MASK: usize = 3;
    const ALTERNATE: usize = 1;

    /// No answer is a yes. `None` once `withdrawn`.
    pub fn ask(name: &str, withdrawn: &AtomicBool) -> Option<bool> {
        let seconds = super::ANSWER_TIME.as_secs();
        // Staying is what Return does, so that typing doesn't end the session.
        let [header, message, stay, leave] = if crate::alert::chinese() {
            [
                format!("{name} 想使用这台 Mac"),
                format!("同意后会断开您的连接。您的程序会继续运行，桌面需要密码才能打开。{seconds} 秒内没有回答视为同意。"),
                "继续使用".to_owned(),
                "让给对方".to_owned(),
            ]
        } else {
            [
                format!("{name} wants to use this Mac"),
                format!(
                    "If you agree, you are disconnected. Your programs go on running, and your desktop needs your \
                     password to open again. No answer in {seconds} seconds counts as a yes."
                ),
                "Keep Using".to_owned(),
                "Let Them".to_owned(),
            ]
        };
        // SAFETY: constants of CoreFoundation.
        let keys = unsafe {
            [
                kCFUserNotificationAlertHeaderKey,
                kCFUserNotificationAlertMessageKey,
                kCFUserNotificationDefaultButtonTitleKey,
                kCFUserNotificationAlternateButtonTitleKey,
            ]
            .map(|key| CFString::wrap_under_get_rule(key))
        };
        let texts = [header, message, stay, leave].map(|text| CFString::new(&text));
        let pairs: Vec<_> = keys.into_iter().zip(texts).collect();
        let dictionary = CFDictionary::from_CFType_pairs(&pairs);
        let mut error = 0;
        // SAFETY: the dictionary outlives the call, and `error` is written once. No timeout: the loop below has it.
        let alert = unsafe {
            CFUserNotificationCreate(
                std::ptr::null(),
                0.0,
                NOTE_ALERT,
                &mut error,
                dictionary.as_concrete_TypeRef() as CFDictionaryRef,
            )
        };
        if alert.is_null() || error != 0 {
            // Taking the desktop without the question would be worse than refusing.
            tracing::error!(error, "couldn't ask the person at the desktop");
            if !alert.is_null() {
                // SAFETY: created above and not used again.
                unsafe { CFRelease(alert) };
            }
            return Some(false);
        }
        let deadline = Instant::now() + super::ANSWER_TIME;
        let answer = loop {
            let mut response = 0;
            // SAFETY: `alert` is alive until the release below.
            if unsafe { CFUserNotificationReceiveResponse(alert, 0.25, &mut response) } == 0 {
                break Some(response & RESPONSE_MASK == ALTERNATE);
            }
            let gone = withdrawn.load(Ordering::Relaxed);
            // Behind the lock screen nobody can answer.
            let locked = crate::virtual_display::screen_is_locked() == Some(true);
            if gone || locked || Instant::now() >= deadline {
                // SAFETY: as above.
                unsafe { CFUserNotificationCancel(alert) };
                break (!gone).then_some(true);
            }
        };
        // SAFETY: created above and not used again.
        unsafe { CFRelease(alert) };
        answer
    }
}
