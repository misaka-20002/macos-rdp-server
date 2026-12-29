//! On a Mac that several people share (`--session-socket`), a desktop is always locked when its remote session ends,
//! whatever the settings say: the next person must never see it. Nothing here waits for a reconnect, so a client whose
//! network dropped also comes back to the lock screen.
//!
//! If macOS doesn't lock, the Mac goes to its login window instead. That hides the desktop too, and getting back to it
//! takes the account's password.

use std::net::SocketAddr;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ironrdp_server::{ConnectionHandler, ConnectionInfo, PostConnectionAction, ServerError};

/// Which session showed the desktop last, and whether the desktop has been hidden since.
struct Desktop {
    session: u64,
    open: bool,
}

impl Desktop {
    fn begin(&mut self) -> u64 {
        self.session += 1;
        self.open = true;
        self.session
    }

    /// Hidden after `session`. A later session opened it again.
    fn hidden(&mut self, session: u64) {
        if self.session == session {
            self.open = false;
        }
    }
}

static DESKTOP: Mutex<Desktop> = Mutex::new(Desktop {
    session: 0,
    open: false,
});

fn desktop() -> std::sync::MutexGuard<'static, Desktop> {
    DESKTOP.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a client has the desktop, or had it and the desktop isn't hidden yet.
pub fn is_open() -> bool {
    desktop().open
}

/// Hide the desktop: lock it, or if that fails go to the login window. False if neither worked.
fn hide_with(lock: impl Fn() -> bool, login_window: impl Fn() -> bool) -> bool {
    if lock() {
        tracing::info!("the remote session ended: the desktop is locked");
        return true;
    }
    if login_window() {
        tracing::warn!("the desktop didn't lock: went to the login window instead");
        return true;
    }
    tracing::error!("the remote session ended, but the desktop is NOT locked");
    false
}

/// Hides the desktop now. Takes some seconds at most.
pub fn hide() -> bool {
    if !crate::console::on_console() {
        tracing::info!("the desktop is off the Mac's screen, and getting back to it takes the password");
        return true;
    }
    hide_with(crate::control::lock, crate::console::switch_to_login_window)
}

/// The front door says that the client is gone. The thread that serves clients notices by itself, unless it is stuck.
pub fn client_gone() -> bool {
    let session = desktop().session;
    let hidden = hide();
    if hidden {
        desktop().hidden(session);
    }
    hidden
}

/// Locks the desktop at the end of every connection that showed it.
#[derive(Default)]
pub struct SessionLockHook(Option<u64>);

impl ConnectionHandler for SessionLockHook {
    /// Only a client that got this far sees the desktop.
    fn on_connection_info(&mut self, _info: &ConnectionInfo) {
        self.0 = Some(desktop().begin());
    }

    /// Runs before the next client is served.
    fn on_disconnected(
        &mut self,
        _peer: SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> PostConnectionAction {
        // On a thread of its own: macOS may take seconds, and this one serves the clients.
        if let Some(session) = self.0.take() {
            std::thread::spawn(move || {
                if hide() {
                    desktop().hidden(session);
                }
            });
        }
        PostConnectionAction::Continue
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::{hide_with, Desktop};

    #[test]
    fn the_login_window_is_only_for_a_desktop_that_does_not_lock() {
        let switched = Cell::new(false);
        let login_window = || {
            switched.set(true);
            true
        };
        assert!(hide_with(|| true, login_window));
        assert!(!switched.get());
        assert!(hide_with(|| false, login_window));
        assert!(switched.get());
        assert!(!hide_with(|| false, || false));
    }

    #[test]
    fn a_new_session_is_not_taken_for_hidden() {
        let mut desktop = Desktop {
            session: 0,
            open: false,
        };
        let first = desktop.begin();
        let second = desktop.begin();
        desktop.hidden(first);
        assert!(desktop.open);
        desktop.hidden(second);
        assert!(!desktop.open);
    }
}
