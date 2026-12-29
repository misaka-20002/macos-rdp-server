//! `--idle-limit` and `--session-limit`: end a session after some minutes without input, or after some minutes at all,
//! as the time limits in the group policy of Windows do. The client is told why, so it doesn't connect again by itself.
//! Two minutes before, a message on the desktop says so. Programs go on running.

use std::net::SocketAddr;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};
use ironrdp_server::{
    ConnectionHandler, ConnectionInfo, KeyboardEvent, MouseEvent, PostConnectionAction, RdpServerInputHandler,
    ServerError,
};
use tokio::task::AbortHandle;
use tokio::time::Instant;
use tracing::info;

/// How long before the end the message shows, or half the limit if that is less.
const WARNING: Duration = Duration::from_secs(120);

static LAST_INPUT: Mutex<Option<Instant>> = Mutex::new(None);

/// The person at the client did something.
pub fn note_input() {
    *LAST_INPUT.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
}

fn last_input() -> Option<Instant> {
    *LAST_INPUT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Passes input on and notes when there was some.
pub struct WatchedInput<H>(pub H);

impl<H: RdpServerInputHandler> RdpServerInputHandler for WatchedInput<H> {
    fn keyboard(&mut self, event: KeyboardEvent) {
        // Clients also send the state of the lock keys by themselves.
        if !matches!(event, KeyboardEvent::Synchronize(_)) {
            note_input();
        }
        self.0.keyboard(event);
    }

    fn mouse(&mut self, event: MouseEvent) {
        note_input();
        self.0.mouse(event);
    }

    fn advanced_input_opened(&mut self) {
        self.0.advanced_input_opened();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limits {
    pub idle: Option<Duration>,
    pub session: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Limit {
    Idle,
    Session,
}

#[derive(Debug, PartialEq)]
enum Step {
    Wait,
    /// It ends in this time.
    Warn(Limit, Duration),
    End(Limit),
}

impl Limits {
    pub fn from_minutes(idle: Option<u32>, session: Option<u32>) -> Self {
        let minutes = |minutes: u32| Duration::from_secs(u64::from(minutes) * 60);
        Self { idle: idle.map(minutes), session: session.map(minutes) }
    }

    pub fn any(&self) -> bool {
        self.idle.is_some() || self.session.is_some()
    }

    /// What to do after `idle` without input, `session` after the start.
    fn step(&self, idle: Duration, session: Duration) -> Step {
        let left = |limit: Option<Duration>, passed, which| Some((limit?.saturating_sub(passed), limit?, which));
        let next = [left(self.session, session, Limit::Session), left(self.idle, idle, Limit::Idle)]
            .into_iter()
            .flatten()
            .min_by_key(|(left, ..)| *left);
        match next {
            Some((Duration::ZERO, _, which)) => Step::End(which),
            Some((left, limit, which)) if left <= WARNING.min(limit / 2) => Step::Warn(which, left),
            _ => Step::Wait,
        }
    }
}

/// Watches every session that shows the desktop.
pub struct TimeLimitHook {
    limits: Limits,
    watching: Option<AbortHandle>,
}

impl TimeLimitHook {
    pub fn new(limits: Limits) -> Self {
        Self { limits, watching: None }
    }

    fn stop(&mut self) {
        if let Some(watching) = self.watching.take() {
            watching.abort();
        }
    }
}

impl ConnectionHandler for TimeLimitHook {
    fn on_connection_info(&mut self, _info: &ConnectionInfo) {
        self.stop();
        self.watching = Some(tokio::spawn(watch(self.limits, warn, end)).abort_handle());
    }

    fn on_disconnected(
        &mut self,
        _peer: SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> PostConnectionAction {
        self.stop();
        PostConnectionAction::Continue
    }
}

/// Ends with the session, or once `end` was called.
async fn watch(limits: Limits, warn: impl Fn(Limit, Duration), end: impl FnOnce(Limit)) {
    let started = Instant::now();
    note_input();
    let mut warned = None;
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let last = last_input();
        let idle = last.map_or(Duration::ZERO, |last| last.elapsed());
        match limits.step(idle, started.elapsed()) {
            Step::Wait => {}
            Step::End(limit) => return end(limit),
            Step::Warn(limit, left) => {
                // Once per limit, and again after input that put the idle one off.
                let this = (limit, (limit == Limit::Idle).then_some(last));
                if warned.replace(this) != Some(this) {
                    warn(limit, left);
                }
            }
        }
    }
}

fn warn(limit: Limit, left: Duration) {
    let minutes = left.as_secs().div_ceil(60);
    info!(?limit, seconds = left.as_secs(), "the session ends soon");
    let (zh, en) = match limit {
        Limit::Idle => (
            format!("您有一段时间没有操作了。{minutes} 分钟后会断开连接。按任意键或移动鼠标可以继续。"),
            format!("You haven't done anything for a while. The session ends in {minutes} min. Press a key or move the mouse to go on."),
        ),
        Limit::Session => (
            format!("这次连接的时间快用完了，{minutes} 分钟后会断开。您的程序会继续运行。"),
            format!("The time for this session is almost over. It ends in {minutes} min. Your programs go on running."),
        ),
    };
    crate::alert::notice(("远程连接即将断开", "The remote session ends soon"), (&zh, &en), left);
}

fn end(limit: Limit) {
    info!(?limit, "the session's time is over");
    let code = match limit {
        Limit::Idle => ProtocolIndependentCode::IdleTimeout,
        // "The active session limit timer on the server has elapsed", whatever its name says.
        Limit::Session => ProtocolIndependentCode::LogonTimeout,
    };
    crate::control::disconnect(ErrorInfo::ProtocolIndependentCode(code));
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn the_limit_that_comes_first_counts() {
        let limits = Limits::from_minutes(Some(10), Some(60));
        assert_eq!(limits.step(Duration::ZERO, Duration::ZERO), Step::Wait);
        assert_eq!(limits.step(8 * MINUTE, 20 * MINUTE), Step::Warn(Limit::Idle, 2 * MINUTE));
        assert_eq!(limits.step(10 * MINUTE, 20 * MINUTE), Step::End(Limit::Idle));
        assert_eq!(limits.step(Duration::ZERO, 59 * MINUTE), Step::Warn(Limit::Session, MINUTE));
        assert_eq!(limits.step(10 * MINUTE, 60 * MINUTE), Step::End(Limit::Session));
        // A limit of a minute doesn't warn from the start.
        assert_eq!(Limits::from_minutes(Some(1), None).step(MINUTE / 4, MINUTE), Step::Wait);
        assert_eq!(Limits::default().step(100 * MINUTE, 100 * MINUTE), Step::Wait);
    }

    #[tokio::test(start_paused = true)]
    async fn input_puts_the_end_off() {
        let log = RefCell::new(Vec::new());
        let started = Instant::now();
        let at = || started.elapsed().as_secs() / 60;
        let session = watch(
            Limits::from_minutes(Some(10), None),
            |limit, _| log.borrow_mut().push((at(), format!("warn {limit:?}"))),
            |limit| log.borrow_mut().push((at(), format!("end {limit:?}"))),
        );
        let person = async {
            tokio::time::sleep(9 * MINUTE).await;
            note_input();
        };
        tokio::join!(session, person);
        let expected = [(8, "warn Idle"), (17, "warn Idle"), (19, "end Idle")];
        assert_eq!(*log.borrow(), expected.map(|(at, what)| (at, what.to_owned())));
    }
}
