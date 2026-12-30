//! What macOS asks an administrator on this desktop, and the PIN of the login card as the answer.
//!
//! Only a window of macOS's own programs counts, and only one with a password field: any program can draw a window that
//! looks the same. What it says is read through Accessibility, as a screen reader does.

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use core_foundation::array::CFArray;
use core_foundation::base::{CFType, CFTypeRef, TCFType as _};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::window::{
    copy_window_info, kCGNullWindowID, kCGWindowListExcludeDesktopElements, kCGWindowListOptionOnScreenOnly,
    kCGWindowNumber, kCGWindowOwnerPID,
};
use link::control::{Pin, Prompt};
use tracing::{info, warn};

/// The programs of macOS that ask for a password. Nobody can change what is in /System.
const SYSTEM: &str = "/System";
const ASKS: [&str; 2] = ["SecurityAgent", "coreautha"];
/// Has the question in a sheet of its own, on macOS 27. It asks for other passwords as well.
const SETTINGS: &str = "/System/Applications/System Settings.app/Contents/MacOS/System Settings";
/// These want the password of a keychain, which a card can't give.
const KEYCHAINS: [&str; 3] = ["keychain", "钥匙串", "鑰匙圈"];
const LOOK: Duration = Duration::from_millis(400);
/// How long a prompt may take to see the card, and to ask for its PIN then.
const ASKS_FOR_PIN: Duration = Duration::from_secs(8);
/// How long one of these programs may take to answer.
const ANSWERS: f32 = 0.5;
/// A prompt has far fewer parts.
const PARTS: usize = 300;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCreateApplication(pid: libc::pid_t) -> *mut c_void;
    fn AXUIElementCreateSystemWide() -> *mut c_void;
    fn AXUIElementSetMessagingTimeout(element: *mut c_void, seconds: f32) -> i32;
    fn AXUIElementGetPid(element: *mut c_void, pid: *mut libc::pid_t) -> i32;
    fn AXUIElementCopyAttributeValue(element: *mut c_void, name: CFTypeRef, value: *mut CFTypeRef) -> i32;
    fn AXUIElementSetAttributeValue(element: *mut c_void, name: CFTypeRef, value: CFTypeRef) -> i32;
}

/// Something on the screen, as Accessibility has it.
struct Part(CFType);

impl Part {
    fn element(&self) -> *mut c_void {
        self.0.as_CFTypeRef().cast_mut()
    }

    fn program(pid: libc::pid_t) -> Self {
        // SAFETY: it returns a new object for any number.
        let program = Self(unsafe { CFType::wrap_under_create_rule(AXUIElementCreateApplication(pid).cast_const()) });
        // SAFETY: that object.
        unsafe { AXUIElementSetMessagingTimeout(program.element(), ANSWERS) };
        program
    }

    /// What gets the keys.
    fn focused() -> Option<Self> {
        // SAFETY: it returns a new object.
        let all = unsafe { CFType::wrap_under_create_rule(AXUIElementCreateSystemWide().cast_const()) };
        Self(all).get("AXFocusedUIElement").map(Self)
    }

    fn get(&self, name: &'static str) -> Option<CFType> {
        let mut value: CFTypeRef = std::ptr::null();
        // SAFETY: both are objects, and `value` gets a new one if this returns 0.
        let status = unsafe {
            let name = CFString::from_static_string(name);
            AXUIElementCopyAttributeValue(self.element(), name.as_CFTypeRef(), &mut value)
        };
        // SAFETY: a new object, as above.
        (status == 0 && !value.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(value) })
    }

    fn text(&self, name: &'static str) -> Option<String> {
        self.get(name)?.downcast::<CFString>().map(|text| text.to_string())
    }

    fn children(&self) -> Vec<Self> {
        let Some(children) = self.get("AXChildren").and_then(|value| value.downcast::<CFArray>()) else { return vec![] };
        // SAFETY: Accessibility has only objects in this list, and each is kept by its own wrapper.
        children.iter().map(|child| Self(unsafe { CFType::wrap_under_get_rule(*child) })).collect()
    }

    fn pid(&self) -> Option<libc::pid_t> {
        let mut pid = 0;
        // SAFETY: an object, and a place for the number.
        (unsafe { AXUIElementGetPid(self.element(), &mut pid) } == 0).then_some(pid)
    }

    fn is_password_field(&self) -> bool {
        self.text("AXSubrole").as_deref() == Some("AXSecureTextField")
    }
}

/// A window of macOS with a password field.
struct Window {
    /// Of the window, and of the field, which another program of macOS can have put there.
    pids: [libc::pid_t; 2],
    number: i64,
    what: String,
    field: Part,
    wants_pin: bool,
}

fn program_of(pid: libc::pid_t) -> Option<PathBuf> {
    extern "C" {
        fn proc_pidpath(pid: libc::c_int, buffer: *mut c_void, size: u32) -> libc::c_int;
    }
    let mut buffer = vec![0_u8; 4096];
    // SAFETY: the buffer has this size.
    let length = unsafe { proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    buffer.truncate(usize::try_from(length).ok().filter(|length| *length > 0)?);
    Some(PathBuf::from(String::from_utf8(buffer).ok()?))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// It does nothing but ask.
    Asks,
    Settings,
}

fn kind(program: &Path) -> Option<Kind> {
    if program == Path::new(SETTINGS) {
        return Some(Kind::Settings);
    }
    let asks = program.starts_with(SYSTEM) && program.file_name().is_some_and(|name| ASKS.iter().any(|asks| name == *asks));
    asks.then_some(Kind::Asks)
}

/// The windows of those programs, the front one first, and their process IDs.
fn windows() -> Vec<(Kind, libc::pid_t, i64)> {
    let options = kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements;
    let Some(list) = copy_window_info(options, kCGNullWindowID) else { return vec![] };
    let mut programs = Vec::<(libc::pid_t, Option<Kind>)>::new();
    let mut found = Vec::new();
    for window in list.iter() {
        // SAFETY: the list has dictionaries with strings as keys. They live as long as the list.
        let window = unsafe { CFDictionary::<CFString, CFType>::wrap_under_get_rule((*window).cast()) };
        let number = |key: CFStringRef| {
            // SAFETY: a constant of the system.
            let key = unsafe { CFString::wrap_under_get_rule(key) };
            window.find(&key).and_then(|value| value.downcast::<CFNumber>()).and_then(|number| number.to_i64())
        };
        // SAFETY: constants of the system.
        let (pid, number) = unsafe { (number(kCGWindowOwnerPID), number(kCGWindowNumber)) };
        let (Some(pid), Some(number)) = (pid.and_then(|pid| libc::pid_t::try_from(pid).ok()), number) else { continue };
        let known = programs.iter().find(|(other, _)| *other == pid).map(|(_, kind)| *kind);
        let kind = known.unwrap_or_else(|| {
            let kind = program_of(pid).and_then(|program| kind(&program));
            programs.push((pid, kind));
            kind
        });
        if let Some(kind) = kind {
            found.push((kind, pid, number));
        }
    }
    found
}

/// The sheet in front of a program's windows. Each can have one of its own.
fn sheet(program: &Part) -> Option<Part> {
    let sheet = |part: &Part| part.children().into_iter().find(|child| child.text("AXRole").as_deref() == Some("AXSheet"));
    let mut front = program.children().iter().find_map(sheet)?;
    for _ in 0..4 {
        let Some(next) = sheet(&front) else { break };
        front = next;
    }
    Some(front)
}

/// The one window that asks for a password right now.
fn window() -> Option<Window> {
    let mut windows = windows();
    if windows.iter().any(|(kind, ..)| *kind == Kind::Asks) {
        windows.retain(|(kind, ..)| *kind == Kind::Asks);
    }
    let (kind, pid, number) = *windows.first()?;
    // Which of them has the text can't be told.
    if windows.iter().any(|(_, other, _)| *other != pid) {
        return None;
    }
    let (mut what, mut field, mut wants_pin) = (Vec::<String>::new(), None, false);
    let (mut passwords, mut names, mut others) = (0, 0, 0);
    let program = Part::program(pid);
    let mut left = vec![if kind == Kind::Settings { sheet(&program)? } else { program }];
    for _ in 0..PARTS {
        let Some(part) = left.pop() else { break };
        if part.is_password_field() {
            let label = ["AXPlaceholderValue", "AXTitle", "AXDescription"].into_iter().filter_map(|name| part.text(name));
            wants_pin |= label.into_iter().any(|label| label.contains("PIN"));
            passwords += 1;
            field.get_or_insert(part);
            continue;
        }
        match part.text("AXRole").as_deref() {
            Some("AXStaticText") => {
                what.extend(part.text("AXValue").filter(|text| !text.trim().is_empty()));
                continue;
            }
            Some("AXTextField") => names += 1,
            Some("AXCheckBox" | "AXPopUpButton" | "AXRadioButton") => others += 1,
            _ => {}
        }
        // The first one comes next.
        left.extend(part.children().into_iter().rev());
    }
    wants_pin |= what.iter().any(|text| text.contains("PIN"));
    let what = what.join(" ");
    let keychain = what.to_lowercase();
    if KEYCHAINS.iter().any(|word| keychain.contains(word)) {
        return None;
    }
    let field = field?;
    let owner = field.pid().unwrap_or(pid);
    if kind == Kind::Settings {
        // The question has the name of the administrator and one password, or the PIN of a card. A new password has two
        // fields, and that of a network comes with a choice or without a name.
        let asks = passwords == 1 && others == 0 && (names == 1 || wants_pin);
        note(number, asks, owner == pid, (passwords, names, others));
        if !asks {
            return None;
        }
    }
    Some(Window { pids: [pid, owner], number, what, field, wants_pin })
}

/// Says once for each sheet with a password what it was taken for, and nothing that is written there.
fn note(number: i64, asks: bool, own_field: bool, fields: (u32, u32, u32)) {
    static LAST: Mutex<(i64, bool)> = Mutex::new((0, false));
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if std::mem::replace(&mut *last, (number, asks)) != (number, asks) {
        let (passwords, names, others) = fields;
        info!(asks, own_field, passwords, names, others, "System Settings has a sheet with a password");
    }
}

/// The last prompt: its number for the manager, that of its window, and what it said.
#[derive(Default)]
struct Last {
    number: u32,
    window: Option<i64>,
    what: String,
    there: bool,
}

/// Looks for prompts while a client sees the desktop.
#[derive(Clone, Default)]
pub struct Prompts {
    last: Arc<Mutex<Last>>,
    /// Ends the thread that looks, if there is one.
    end: Option<Arc<AtomicBool>>,
}

fn lock(last: &Mutex<Last>) -> MutexGuard<'_, Last> {
    last.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Prompts {
    pub fn watch(&mut self) {
        // A prompt stays the same one while the desktop starts again in another size.
        if self.end.is_some() {
            return;
        }
        let end = Arc::new(AtomicBool::new(false));
        self.end = Some(Arc::clone(&end));
        let last = Arc::clone(&self.last);
        std::thread::spawn(move || {
            while !end.load(Ordering::Relaxed) {
                let window = window();
                let mut last = lock(&last);
                if !end.load(Ordering::Relaxed) {
                    last.see(window.as_ref());
                }
                drop(last);
                std::thread::sleep(LOOK);
            }
        });
    }

    pub fn stop(&mut self) {
        let mut last = lock(&self.last);
        if let Some(end) = self.end.take() {
            end.store(true, Ordering::Relaxed);
        }
        last.there = false;
    }

    pub fn now(&self) -> Option<Prompt> {
        let last = lock(&self.last);
        last.there.then(|| Prompt { number: last.number, what: last.what.clone() })
    }

    /// The window of this prompt, if it is the one that is there.
    fn find(&self, number: u32) -> Option<Window> {
        let wanted = {
            let last = lock(&self.last);
            last.window.filter(|_| last.there && last.number == number)
        };
        window().filter(|window| Some(window.number) == wanted)
    }

    pub fn confirm(&self, number: u32, pin: &Pin) -> anyhow::Result<()> {
        let since = Instant::now();
        let window = loop {
            let window = self.find(number);
            match window {
                Some(window) if window.wants_pin => break window,
                _ if since.elapsed() < ASKS_FOR_PIN => std::thread::sleep(Duration::from_millis(200)),
                Some(_) => anyhow::bail!("the prompt still doesn't ask for a PIN"),
                None => anyhow::bail!("the prompt is gone"),
            }
        };
        if !has_keys(window.pids) {
            // SAFETY: an object of Accessibility, a string and a boolean.
            unsafe {
                let name = CFString::from_static_string("AXFocused");
                let yes = CFBoolean::true_value();
                AXUIElementSetAttributeValue(window.field.element(), name.as_CFTypeRef(), yes.as_CFTypeRef());
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        info!(ms = since.elapsed().as_millis(), "the prompt asks for the PIN");
        anyhow::ensure!(crate::type_pin::type_pin_while(&pin.0, || has_keys(window.pids)), "the prompt doesn't have the keys");
        Ok(())
    }

    pub fn dismiss(&self, number: u32) {
        const ESCAPE: u16 = 0x35;
        match self.find(number) {
            Some(window) if has_keys(window.pids) => crate::type_pin::press_key(ESCAPE),
            _ => warn!("the prompt can't be canceled"),
        }
    }
}

/// Whether what is typed goes to the password field of one of these programs.
fn has_keys(pids: [libc::pid_t; 2]) -> bool {
    Part::focused().is_some_and(|part| part.pid().is_some_and(|pid| pids.contains(&pid)) && part.is_password_field())
}

impl Last {
    fn see(&mut self, window: Option<&Window>) {
        let Some(window) = window else {
            self.there = false;
            return;
        };
        // One that sees the card says something else, and is the same one.
        let same = self.there && self.window == Some(window.number) && (self.what == window.what || window.wants_pin);
        if !same {
            self.number += 1;
            (self.window, self.what, self.there) = (Some(window.number), window.what.clone(), true);
            info!(number = self.number, wants_pin = window.wants_pin, "macOS asks for a password");
        }
    }
}
