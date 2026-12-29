//! `--blank-mac-while-connected`: while a client is connected the Mac's own
//! screens are black, and whoever is at the Mac can take it back.
//!
//! It adds to `--main-display-while-connected`, which already moves the session
//! (every monitor of it) and the windows. The black windows are the ones of
//! `--shield-primary` ([`crate::shield`]): the displays stay on, so the Mac can
//! still be locked. Once a second they are checked again, which covers a
//! screen that is plugged in, a monitor that the client adds, and a helper that
//! died.
//!
//! Holding Esc for two seconds on the Mac's keyboard takes it back: the Mac is
//! locked first, then the client is disconnected, and nobody can connect for
//! [`REFUSE`], so a client that reconnects by itself doesn't undo it. If the
//! Mac doesn't lock, nothing else happens, since ending the session would show
//! the desktop to whoever pressed the key.
//!
//! macOS hides the keyboard from other programs while a password field has the
//! focus, so Esc isn't seen then. The key-up can be missed the same way, so the
//! key has to be down still when the two seconds are over.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use ironrdp_pdu::rdp::client_info::ClientInfoFlags;
use ironrdp_server::{
    ConnectionHandler, ErrorInfo, ErrorInfoDisconnectHandle, ServerError, ServerErrorExt as _, ServerResult,
};

/// How long Esc has to be held.
const HOLD: Duration = Duration::from_secs(2);
/// How long nobody can connect after the Mac was taken back.
const REFUSE: Duration = Duration::from_secs(30);

static DISCONNECT: OnceLock<ErrorInfoDisconnectHandle> = OnceLock::new();
static LOCK_AT_END: AtomicBool = AtomicBool::new(false);
/// While there is a [`Guard`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
static ACTIVE: AtomicBool = AtomicBool::new(false);
static REFUSE_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

/// What ends the session when the Mac is taken back. Set once the server exists.
pub fn set_disconnect(handle: ErrorInfoDisconnectHandle) {
    let _ = DISCONNECT.set(handle);
}

/// Ends the session, if there is one, and tells the client why. False if that isn't possible.
pub fn disconnect(reason: ErrorInfo) -> bool {
    DISCONNECT
        .get()
        .is_some_and(|handle| handle.disconnect(reason).is_ok())
}

/// `--lock-on-disconnect` with black screens.
pub fn set_lock_at_end() {
    LOCK_AT_END.store(true, Ordering::Relaxed);
}

/// Lock the Mac while its screens are still black, as Windows stays locked
/// after a remote session, so the desktop is never shown in between. True if
/// it is locked, false also when that isn't asked for.
pub fn lock_at_end() -> bool {
    LOCK_AT_END.load(Ordering::Relaxed) && lock()
}

/// The server is about to exit, and the black windows with it: lock the Mac
/// first, as at the end of a session. Waits for macOS some seconds at most.
pub fn lock_before_exit() {
    let shared = crate::session_lock::is_open();
    if !shared && !(ACTIVE.load(Ordering::Relaxed) && LOCK_AT_END.load(Ordering::Relaxed)) {
        return;
    }
    let (done, result) = std::sync::mpsc::channel();
    // On a thread of its own, in case macOS doesn't come back from a call.
    let hide = if shared {
        crate::session_lock::hide
    } else {
        lock
    };
    let _ = std::thread::Builder::new().spawn(move || done.send(hide()));
    // Twice: for the lock, then for the login window.
    match result.recv_timeout(LOCK_TIMEOUT * (1 + u32::from(shared)) + Duration::from_secs(1)) {
        Ok(true) => tracing::info!("the Mac is locked before the server exits"),
        _ => tracing::error!("the server exits, but the Mac didn't lock"),
    }
}

/// How long macOS gets to lock the screen.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(target_os = "macos")]
pub use macos::lock;

#[cfg(not(target_os = "macos"))]
pub fn lock() -> bool {
    false
}

fn refusing(now: Instant) -> bool {
    REFUSE_UNTIL
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_some_and(|until| now < until)
}

/// Refuses connections for a while after the Mac was taken back. Goes before
/// the auth guard, which would count what this refuses.
pub struct TakenBackHook;

impl ConnectionHandler for TakenBackHook {
    fn on_accept(&mut self, peer: SocketAddr) -> bool {
        let refuse = refusing(Instant::now());
        if refuse {
            tracing::info!(%peer, "connection refused: someone at the Mac just took it back");
            crate::auth_guard::audit_taken_back_reject(peer.ip());
        }
        !refuse
    }

    /// For a connection that was accepted just before.
    fn on_client_info(&mut self, _flags: ClientInfoFlags) -> ServerResult<()> {
        if refusing(Instant::now()) {
            return Err(ServerError::reason(
                "connection refused",
                "someone at the Mac just took it back",
            ));
        }
        Ok(())
    }
}

/// How long a key has been down.
#[derive(Default)]
struct Hold {
    since: Option<Instant>,
    /// The last press or repeat.
    seen: Option<Instant>,
}

impl Hold {
    /// A held key repeats; only the first press counts.
    fn key(&mut self, down: bool, now: Instant) {
        self.since = down.then(|| self.since.unwrap_or(now));
        self.seen = down.then_some(now);
    }

    /// True once per press. `is_down` asks macOS about the key itself.
    fn complete(&mut self, now: Instant, is_down: impl FnOnce() -> bool) -> bool {
        if !self
            .since
            .is_some_and(|since| now.duration_since(since) >= HOLD)
        {
            return false;
        }
        let repeats = self
            .seen
            .is_some_and(|seen| now.duration_since(seen) < Duration::from_millis(500));
        if !repeats && !is_down() {
            // Its key-up was missed.
            *self = Self::default();
            return false;
        }
        // Repeats would start it again; a day from now counts as "not yet".
        self.since = Some(now + Duration::from_secs(24 * 60 * 60));
        true
    }
}

#[cfg(target_os = "macos")]
pub use macos::Guard;

#[cfg(target_os = "macos")]
mod macos {
    use std::process::Child;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use anyhow::{anyhow, bail, Result};
    use core_foundation::runloop::{kCFRunLoopDefaultMode, CFRunLoop};
    use core_graphics::display::CGDisplay;
    use core_graphics::event::{
        CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
        EventField,
    };
    use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};

    use super::{Hold, ACTIVE, LOCK_TIMEOUT, REFUSE, REFUSE_UNTIL};
    use crate::shield::{self, Note};
    use crate::virtual_display;

    const VK_ESCAPE: i64 = 53;
    const CHECK: Duration = Duration::from_secs(1);

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGEventSourceKeyState(state: i32, key: u16) -> bool;
    }

    fn escape_is_down() -> bool {
        const HID_SYSTEM_STATE: i32 = 1;
        // SAFETY: plain numbers in, no preconditions.
        unsafe { CGEventSourceKeyState(HID_SYSTEM_STATE, VK_ESCAPE as u16) }
    }

    /// The session watcher's guard: the screens are black from soon after it is
    /// installed until it is dropped. It never fails to install, because the
    /// watcher only gives the main display back when it drops a guard; what
    /// goes wrong is retried and logged.
    pub struct Guard {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
        _main_display: crate::main_display::Guard,
    }

    impl Guard {
        pub fn install(vd_id: u32) -> Result<Self> {
            let main_display = crate::main_display::Guard::install(vd_id)?;
            ACTIVE.store(true, Ordering::Relaxed);
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = Arc::clone(&stop);
            let thread = std::thread::Builder::new()
                .name("macrdp-control".into())
                .spawn(move || run(&stopped))
                .map_err(|e| tracing::error!(error = %e, "the Mac's screens stay visible"))
                .ok();
            Ok(Self {
                stop,
                thread,
                _main_display: main_display,
            })
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            ACTIVE.store(false, Ordering::Relaxed);
        }
    }

    fn run(stop: &AtomicBool) {
        let hold = Rc::new(std::cell::RefCell::new(Hold::default()));
        let mut tap = None;
        let mut watch = true;
        let mut note = Note::Banner;
        let mut black = None;
        let mut next_check = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            if Instant::now() >= next_check {
                if watch && crate::input::accessibility_access(false) {
                    // Once per session: with the permission, trying again won't help.
                    watch = false;
                    tap = watch_escape(Rc::clone(&hold));
                    if tap.is_some() && note == Note::Banner {
                        note = Note::HoldEscape;
                    }
                }
                if let Some(tap) = &tap {
                    // macOS turns off a tap that it finds slow.
                    tap.enable();
                }
                let now = blacken(note).map_err(|e| format!("{e:#}"));
                report(&mut black, now);
                next_check = Instant::now() + CHECK;
            }
            // SAFETY: a constant of CoreFoundation.
            let mode = unsafe { kCFRunLoopDefaultMode };
            let started = Instant::now();
            CFRunLoop::run_in_mode(mode, Duration::from_millis(100), false);
            if started.elapsed() < Duration::from_millis(5) {
                // Returns at once when there is nothing to watch.
                std::thread::sleep(Duration::from_millis(100));
            }
            let held = hold.borrow_mut().complete(Instant::now(), escape_is_down);
            if held && !take_back() {
                note = Note::NotLocked;
                next_check = Instant::now();
            }
        }
        if let Err(e) = shield::hide() {
            // Without its connection the helper exits, and its windows go.
            tracing::debug!(
                error = format!("{e:#}"),
                "taking the black windows down failed"
            );
        }
        set_stat(false);
    }

    fn set_stat(black: bool) {
        if let Some(stats) = crate::stats::global() {
            stats.mac_screens_black.store(black, Ordering::Relaxed);
        }
    }

    /// Log only what changed.
    fn report(before: &mut Option<Result<usize, String>>, now: Result<usize, String>) {
        set_stat(now.is_ok());
        if before.as_ref() == Some(&now) {
            return;
        }
        match &now {
            Ok(0) => tracing::info!("this Mac has no screen of its own to blacken"),
            Ok(screens) => tracing::info!(screens, "the Mac's screens are black"),
            Err(error) => {
                tracing::error!(
                    error,
                    "THE MAC'S SCREENS MAY SHOW THE SESSION; trying again"
                )
            }
        }
        *before = Some(now);
    }

    static HELPER: Mutex<Option<Child>> = Mutex::new(None);

    fn ensure_helper() -> Result<()> {
        let mut helper = HELPER.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(child) = helper.as_mut() {
            if shield::connected() && matches!(child.try_wait(), Ok(None)) {
                return Ok(());
            }
            let _ = child.kill();
            let _ = child.wait();
        }
        *helper = None;
        *helper = Some(crate::spawn_shield_helper()?);
        Ok(())
    }

    /// Black windows over every display that isn't the session's. Returns how many.
    fn blacken(note: Note) -> Result<usize> {
        let mut session = crate::main_display::session_ids();
        // One that the client's layout just added isn't in that list yet.
        session.extend(
            virtual_display::online_display_ids()
                .into_iter()
                .filter(|&id| {
                    virtual_display::online_display(id).identity.vendor
                        == virtual_display::VENDOR_ID
                }),
        );
        session.sort_unstable();
        session.dedup();
        if session.is_empty() {
            bail!("the session has no display yet");
        }
        for id in virtual_display::online_display_ids() {
            let other = CGDisplay::new(id).mirrors_display();
            if other != 0 && session.contains(&id) != session.contains(&other) {
                bail!("display {id} mirrors display {other}; turn mirroring off in System Settings > Displays");
            }
        }
        let screens = CGDisplay::active_displays()
            .map_err(|e| anyhow!("listing the displays: CGError {e}"))?
            .into_iter()
            .filter(|id| !session.contains(id))
            .count();
        ensure_helper()?;
        shield::note(note)?;
        let covered = usize::from(shield::show(&session)?);
        if covered < screens {
            bail!("only {covered} of {screens} screens are black");
        }
        Ok(screens)
    }

    /// Follow Esc on the Mac's own keyboards. Needs the thread's run loop to run.
    fn watch_escape(hold: Rc<std::cell::RefCell<Hold>>) -> Option<CGEventTap<'static>> {
        let tap = CGEventTap::new(
            CGEventTapLocation::HID,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            vec![CGEventType::KeyDown, CGEventType::KeyUp],
            move |_, kind, event| {
                // What programs post, the session's keys included, names the program.
                let physical =
                    event.get_integer_value_field(EventField::EVENT_SOURCE_UNIX_PROCESS_ID) == 0;
                let key = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
                if physical && key == VK_ESCAPE {
                    match kind {
                        CGEventType::KeyDown => hold.borrow_mut().key(true, Instant::now()),
                        CGEventType::KeyUp => hold.borrow_mut().key(false, Instant::now()),
                        _ => {}
                    }
                }
                None
            },
        );
        let Ok(tap) = tap else {
            tracing::warn!("macOS doesn't let this program watch for Esc, so the Mac can't be taken back with it");
            return None;
        };
        let Ok(source) = tap.mach_port.create_runloop_source(0) else {
            tracing::warn!("no run loop source for the Esc key");
            return None;
        };
        // SAFETY: a constant of CoreFoundation.
        CFRunLoop::get_current().add_source(&source, unsafe { kCFRunLoopDefaultMode });
        tap.enable();
        Some(tap)
    }

    /// Lock the Mac and wait until it is. False if it doesn't.
    pub fn lock() -> bool {
        if virtual_display::screen_is_locked() == Some(true) {
            return true;
        }
        crate::input::lock_screen();
        let deadline = Instant::now() + LOCK_TIMEOUT;
        while virtual_display::screen_is_locked() != Some(true) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }

    /// Lock the Mac, and only if that worked end the session.
    fn take_back() -> bool {
        tracing::info!("Esc was held on the Mac: locking it and ending the session");
        if !lock() {
            tracing::error!("the Mac didn't lock, so the session goes on");
            return false;
        }
        *REFUSE_UNTIL.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Instant::now() + REFUSE);
        crate::auth_guard::audit_taken_back(REFUSE);
        // A deliberate end: clients don't reconnect by themselves after it.
        let ended = super::disconnect(ErrorInfo::ProtocolIndependentCode(
            ProtocolIndependentCode::RpcInitiatedDisconnect,
        ));
        if !ended {
            tracing::error!("the Mac is locked, but the session couldn't be ended");
        }
        true
    }
}

/// Off macOS there are no screens to blacken.
#[cfg(not(target_os = "macos"))]
pub struct Guard;

#[cfg(not(target_os = "macos"))]
impl Guard {
    pub fn install(_vd_id: u32) -> anyhow::Result<Self> {
        Ok(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holding_the_key_completes_once() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut hold = Hold::default();
        assert!(!hold.complete(at(0), || true));
        hold.key(true, at(0));
        hold.key(true, at(1500)); // a repeat
        assert!(!hold.complete(at(1900), || true));
        assert!(hold.complete(at(2000), || true));
        hold.key(true, at(2100));
        assert!(!hold.complete(at(9000), || true), "still the same press");
        hold.key(false, at(9100));
        hold.key(true, at(9200));
        assert!(!hold.complete(at(11100), || true));
        assert!(hold.complete(at(11200), || true), "a new press counts again");
    }

    #[test]
    fn a_missed_key_up_is_not_a_held_key() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut hold = Hold::default();
        hold.key(true, at(0));
        assert!(!hold.complete(at(2000), || false));
        assert!(!hold.complete(at(2100), || true), "forgotten");
        // Repeats show that it is down, whatever macOS says.
        hold.key(true, at(3000));
        hold.key(true, at(4900));
        assert!(hold.complete(at(5000), || false));
    }

    #[test]
    fn letting_go_starts_over() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut hold = Hold::default();
        hold.key(true, at(0));
        hold.key(false, at(1900));
        hold.key(true, at(1950));
        assert!(!hold.complete(at(2500), || true));
    }

    #[test]
    fn connections_are_refused_until_the_time_is_up() {
        let peer = SocketAddr::from(([203, 0, 113, 9], 50000));
        let set = |until| *REFUSE_UNTIL.lock().unwrap() = until;
        set(None);
        assert!(TakenBackHook.on_accept(peer));
        set(Some(Instant::now() + REFUSE));
        assert!(!TakenBackHook.on_accept(peer));
        assert!(TakenBackHook
            .on_client_info(ClientInfoFlags::empty())
            .is_err());
        set(Some(Instant::now()));
        assert!(TakenBackHook.on_accept(peer));
        assert!(TakenBackHook
            .on_client_info(ClientInfoFlags::empty())
            .is_ok());
    }
}
