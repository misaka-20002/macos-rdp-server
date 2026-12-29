//! Tells the client why when the person logs out or the Mac shuts down or restarts, as Windows does. Otherwise the
//! client takes it for a network failure and tries to connect again and again.
//!
//! macOS sends the server the same signal for these as for an ordinary stop, after which the client is meant to come
//! back. loginwindow announces the difference with notifications, which are for the whole Mac. So one only counts if
//! the signal comes soon after it.

use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};

/// How long after the announcement the signal can come. Programs get some time to quit first.
const SOON: Duration = Duration::from_secs(90);
/// How long the client gets to read the reason before the server exits.
const TELL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq)]
enum News {
    ShutDown,
    Restart,
    Cancelled,
    /// The session ends now, whichever of the reasons it is.
    NoReturn,
}

#[derive(Default)]
struct Announced {
    /// Shut down or restart; a logout has no announcement of its own.
    power: Option<News>,
    ending: Option<Instant>,
}

static ANNOUNCED: Mutex<Announced> = Mutex::new(Announced { power: None, ending: None });

impl Announced {
    fn hear(&mut self, news: News, now: Instant) {
        match news {
            News::ShutDown | News::Restart => self.power = Some(news),
            News::Cancelled => *self = Self::default(),
            News::NoReturn => self.ending = Some(now),
        }
    }

    fn reason(&self, now: Instant) -> Option<ProtocolIndependentCode> {
        self.ending.filter(|&at| now.duration_since(at) < SOON)?;
        Some(match self.power {
            Some(News::ShutDown) => ProtocolIndependentCode::ServerShutdown,
            Some(News::Restart) => ProtocolIndependentCode::ServerReboot,
            _ => ProtocolIndependentCode::LogoffByUser,
        })
    }
}

/// The server got the signal to stop: ends the session with the reason, if there is one to give.
pub async fn tell_client() {
    // What was announced since the last look.
    #[cfg(target_os = "macos")]
    macos::look();
    let reason = ANNOUNCED.lock().unwrap_or_else(PoisonError::into_inner).reason(Instant::now());
    if let Some(reason) = reason {
        tracing::info!(?reason, "this desktop goes away: telling the client");
        if crate::control::disconnect(ErrorInfo::ProtocolIndependentCode(reason)) {
            tokio::time::sleep(TELL).await;
        }
    }
}

/// Listens for the announcements from now on.
pub fn listen() {
    #[cfg(target_os = "macos")]
    tokio::spawn(async {
        loop {
            macos::look();
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_int, CStr};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::Instant;

    use super::{News, ANNOUNCED};

    extern "C" {
        fn notify_register_check(name: *const c_char, token: *mut c_int) -> u32;
        fn notify_check(token: c_int, check: *mut c_int) -> u32;
    }

    /// In the order in which they are heard when several came since the last look.
    const NAMES: [(&CStr, News); 4] = [
        (c"com.apple.system.loginwindow.logoutcancelled", News::Cancelled),
        (c"com.apple.system.loginwindow.shutdownInitiated", News::ShutDown),
        (c"com.apple.system.loginwindow.restartinitiated", News::Restart),
        (c"com.apple.system.loginwindow.logoutNoReturn", News::NoReturn),
    ];

    static TOKENS: OnceLock<Mutex<Vec<(c_int, News)>>> = OnceLock::new();

    fn posted(token: c_int) -> bool {
        let mut posted = 0;
        // SAFETY: `token` comes from notify_register_check, and `posted` is writable.
        unsafe { notify_check(token, &mut posted) == 0 && posted != 0 }
    }

    pub fn look() {
        let tokens = TOKENS.get_or_init(|| {
            let mut tokens = Vec::new();
            for (name, news) in NAMES {
                let mut token = 0;
                // SAFETY: the name ends with a NUL, and `token` is writable.
                if unsafe { notify_register_check(name.as_ptr(), &mut token) } == 0 {
                    // The first check always says yes.
                    posted(token);
                    tokens.push((token, news));
                }
            }
            Mutex::new(tokens)
        });
        for &(token, news) in tokens.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            if posted(token) {
                tracing::info!(?news, "loginwindow");
                ANNOUNCED.lock().unwrap_or_else(PoisonError::into_inner).hear(news, Instant::now());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_client_is_told_what_happens() {
        use ProtocolIndependentCode::{LogoffByUser, ServerReboot, ServerShutdown};
        let now = Instant::now();
        let after = |news: &[News], wait| {
            let mut announced = Announced::default();
            news.iter().for_each(|&news| announced.hear(news, now));
            announced.reason(now + wait)
        };
        let soon = Duration::from_secs(5);
        assert_eq!(after(&[News::NoReturn], soon), Some(LogoffByUser));
        assert_eq!(after(&[News::ShutDown, News::NoReturn], soon), Some(ServerShutdown));
        assert_eq!(after(&[News::Restart, News::NoReturn], soon), Some(ServerReboot));
        // Called off, then an ordinary logout.
        assert_eq!(after(&[News::ShutDown, News::Cancelled, News::NoReturn], soon), Some(LogoffByUser));
        // The server is only started again: the client should come back.
        assert_eq!(after(&[], soon), None);
        assert_eq!(after(&[News::ShutDown], soon), None);
        // Another person logged out earlier.
        assert_eq!(after(&[News::NoReturn], SOON), None);
    }
}
