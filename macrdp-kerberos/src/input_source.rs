//! Win+Space: switch the Mac to its next input source (`--windows-shortcuts`).
//!
//! Runs as a short-lived copy of this binary. The server's own process has no
//! AppKit run loop, so its view of the current input source can be out of date,
//! and HIToolbox aborts a process that uses TIS from two threads at once.

/// First argument of the one-shot helper.
pub const NEXT_ARG: &str = "--internal-next-input-source";

/// The source after `current` in `sources`, going round; the first if
/// `current` isn't there. `None` when there is nothing to switch to.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn next_source<'a>(sources: &'a [String], current: &str) -> Option<&'a str> {
    let next = match sources.iter().position(|s| s == current) {
        Some(i) => &sources[(i + 1) % sources.len()],
        None => sources.first()?,
    };
    (next != current).then_some(next.as_str())
}

#[cfg(target_os = "macos")]
pub use macos::run_next;

#[cfg(target_os = "macos")]
mod macos {
    use std::os::raw::c_void;
    use std::time::{Duration, Instant};

    use core_foundation::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
    use core_foundation::base::{CFRelease, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop};
    use core_foundation::string::{CFString, CFStringRef};
    use core_graphics::event::{CGEvent, CGEventFlags, CGEventTapLocation, CGEventType};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

    use crate::keyboard_layout::tis_lock;

    type TISInputSourceRef = *mut c_void;

    #[link(name = "Carbon", kind = "framework")]
    extern "C" {
        static kTISPropertyInputSourceID: CFStringRef;
        static kTISPropertyInputSourceCategory: CFStringRef;
        static kTISCategoryKeyboardInputSource: CFStringRef;
        static kTISPropertyInputSourceIsSelectCapable: CFStringRef;
        fn TISCreateInputSourceList(properties: *const c_void, include_all: u8) -> *const c_void;
        fn TISCopyCurrentKeyboardInputSource() -> TISInputSourceRef;
        fn TISGetInputSourceProperty(source: TISInputSourceRef, key: CFStringRef) -> *const c_void;
        fn TISSelectInputSource(source: TISInputSourceRef) -> i32;
    }

    const VK_SPACE: u16 = 0x31;
    const VK_LCTRL: u16 = 0x3B;
    /// How long macOS gets to act on its own shortcut before we switch directly.
    const SHORTCUT_WAIT: Duration = Duration::from_millis(200);

    fn source_id(source: TISInputSourceRef) -> Option<String> {
        unsafe {
            let id = TISGetInputSourceProperty(source, kTISPropertyInputSourceID);
            (!id.is_null()).then(|| CFString::wrap_under_get_rule(id as CFStringRef).to_string())
        }
    }

    fn current_id() -> Option<String> {
        let _tis = tis_lock();
        unsafe {
            let source = TISCopyCurrentKeyboardInputSource();
            if source.is_null() {
                return None;
            }
            let id = source_id(source);
            CFRelease(source as *const c_void);
            id
        }
    }

    /// Call `f` with the enabled keyboard input sources that can be selected.
    fn with_sources<T>(f: impl FnOnce(&[(String, TISInputSourceRef)]) -> T) -> Option<T> {
        let _tis = tis_lock();
        unsafe {
            let key = CFString::wrap_under_get_rule(kTISPropertyInputSourceCategory);
            let value = CFString::wrap_under_get_rule(kTISCategoryKeyboardInputSource);
            let filter = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), value.as_CFType())]);
            let list = TISCreateInputSourceList(filter.as_concrete_TypeRef() as *const c_void, 0);
            if list.is_null() {
                return None;
            }
            let sources: Vec<_> = (0..CFArrayGetCount(list as CFArrayRef))
                .map(|i| CFArrayGetValueAtIndex(list as CFArrayRef, i) as TISInputSourceRef)
                .filter(|s| {
                    let can = TISGetInputSourceProperty(*s, kTISPropertyInputSourceIsSelectCapable);
                    !can.is_null() && bool::from(CFBoolean::wrap_under_get_rule(can as _))
                })
                .filter_map(|s| Some((source_id(s)?, s)))
                .collect();
            let out = f(&sources);
            CFRelease(list);
            Some(out)
        }
    }

    /// Ctrl+Space, macOS's own shortcut for this. Ctrl replaces the held
    /// Command first; the server's next modifier event sets the real state.
    fn post_ctrl_space() {
        let Ok(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
            return;
        };
        let post = |vk, down, flags, modifier| {
            if let Ok(ev) = CGEvent::new_keyboard_event(source.clone(), vk, down) {
                ev.set_flags(flags);
                if modifier {
                    ev.set_type(CGEventType::FlagsChanged);
                }
                ev.post(CGEventTapLocation::HID);
            }
        };
        let ctrl = CGEventFlags::CGEventFlagControl;
        post(VK_LCTRL, true, ctrl, true);
        post(VK_SPACE, true, ctrl, false);
        post(VK_SPACE, false, ctrl, false);
        post(VK_LCTRL, false, CGEventFlags::CGEventFlagNull, true);
    }

    /// The helper's main. Prints what it did (the server logs it) and returns
    /// the exit code.
    ///
    /// The shortcut goes first: `TISSelectInputSource` from a background
    /// process can change the menu bar to a Chinese or Japanese input method
    /// while the focused app keeps typing with the old one.
    pub fn run_next() -> i32 {
        let Some(before) = current_id() else {
            println!("the current input source could not be read");
            return 1;
        };
        let next = with_sources(|sources| {
            let ids: Vec<String> = sources.iter().map(|(id, _)| id.clone()).collect();
            super::next_source(&ids, &before).map(str::to_string)
        });
        let Some(Some(next)) = next else {
            println!("no other input source is enabled");
            return 1;
        };
        post_ctrl_space();
        let start = Instant::now();
        while start.elapsed() < SHORTCUT_WAIT {
            // Input source changes reach this process through its run loop.
            CFRunLoop::run_in_mode(
                unsafe { kCFRunLoopDefaultMode },
                Duration::from_millis(10),
                false,
            );
            if let Some(now) = current_id().filter(|now| *now != before) {
                println!("{before} -> {now} (Ctrl+Space)");
                return 0;
            }
        }
        let status = with_sources(|sources| {
            let source = sources.iter().find(|(id, _)| *id == next)?;
            Some(unsafe { TISSelectInputSource(source.1) })
        });
        println!("{before} -> {next} (selected directly, status {status:?})");
        i32::from(status != Some(Some(0)))
    }

    #[cfg(test)]
    mod tests {
        /// Reads only; the Mac's input source stays as it is.
        #[test]
        fn the_current_source_can_be_read() {
            let _ = super::current_id();
            assert!(super::with_sources(|s| s.len()).is_some());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::next_source;

    #[test]
    fn next_source_goes_round() {
        let list = ["us", "pinyin", "kana"].map(String::from);
        assert_eq!(next_source(&list, "us"), Some("pinyin"));
        assert_eq!(next_source(&list, "kana"), Some("us"));
        assert_eq!(next_source(&list, "other"), Some("us"));
        assert_eq!(next_source(&list[..1], "us"), None);
        assert_eq!(next_source(&[], "us"), None);
    }
}
