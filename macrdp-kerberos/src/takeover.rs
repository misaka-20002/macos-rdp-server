//! What the front door asks of an account's server besides taking a client: whether it is there, to let another person
//! have the Mac's screen, to lock the desktop, and to unlock it for its person ([`crate::unlock`]). One request and one answer per connection, each a line of JSON, over
//! a private Unix socket next to [`crate::session_socket`]'s. Hanging up withdraws the request.
//!
//! As on Windows, the person at the desktop is asked. If they don't answer in [`ANSWER_TIME`], the other person gets
//! the Mac. Nobody is asked while the desktop is locked.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context as _, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::UnixStream;
use tracing::{info, warn};

/// File name of the socket, next to config.env.
pub const SOCKET_NAME: &str = "control.sock";
pub use crate::ask_dialog::ANSWER_TIME;

const READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_LINE: u64 = 4096;

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Whether the server takes clients.
    Ping,
    /// Show the Mac's login window, for the person called `name`.
    TakeOver { name: String },
    /// Lock the desktop, unless a client has it.
    Lock,
    /// The client that was passed on is gone. Lock the desktop, even if the server hasn't noticed yet.
    ClientGone,
    /// Whether the client is at a locked desktop, or at the login window.
    Locked,
    /// Type the PIN of the card in the reader there.
    /// `ahead`: the client comes once the desktop is open. If it doesn't, the desktop is locked again.
    Unlock {
        pin: Pin,
        #[serde(default)]
        ahead: bool,
    },
}

/// The PIN of the virtual smart card. It isn't in the log.
#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Pin(pub String);

impl std::fmt::Debug for Pin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(PIN)")
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// To `Ping`. `in_use` is false while the desktop is locked.
    Ready { in_use: bool },
    /// The desktop is hidden: behind the login window, or locked after `Lock`.
    Hidden,
    /// The person at the desktop said no.
    Declined,
    /// To `Locked`.
    Locked,
    /// To `Locked` and `Unlock`.
    Open,
    Failed,
}

/// Asks the server at `path`, which must run as `uid`.
pub async fn request(path: &Path, uid: u32, request: &Request) -> Result<Reply> {
    let stream = UnixStream::connect(path).await.with_context(|| format!("no server at {}", path.display()))?;
    let served_by = stream.peer_cred().context("reading who serves the socket")?.uid();
    if served_by != uid {
        bail!("{} is served by user {served_by}, not {uid}", path.display());
    }
    let mut stream = BufReader::new(stream);
    let mut line = serde_json::to_vec(request)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    read_line(&mut stream).await
}

async fn read_line<T: for<'a> Deserialize<'a>>(from: &mut BufReader<UnixStream>) -> Result<T> {
    let mut line = String::new();
    from.take(MAX_LINE).read_line(&mut line).await?;
    if line.is_empty() {
        bail!("the other side hung up");
    }
    Ok(serde_json::from_str(&line)?)
}

/// How long a client may take to get to a desktop that was opened for it.
const CLIENT_TIME: Duration = Duration::from_secs(10);

/// How long the client of someone who gives the Mac away may take to leave.
const LAST_WORDS: Duration = Duration::from_millis(500);

/// What requests act on. The real one is [`ThisDesktop`].
pub trait Desktop: Send + Sync + 'static {
    /// Whether the server takes clients.
    fn ready(&self) -> bool;
    fn on_screen(&self) -> bool;
    fn locked(&self) -> bool;
    /// Whether a client has the desktop.
    fn has_client(&self) -> bool;
    /// Asks the person at the desktop whether `name` may have the Mac. No answer is a yes. `None` once `withdrawn`.
    fn ask(&self, name: &str, withdrawn: &AtomicBool) -> Option<bool>;
    fn show_login_window(&self) -> bool;
    fn lock(&self) -> bool;
    /// Locks the desktop of a client that is gone.
    fn client_gone(&self) -> bool {
        self.lock()
    }
    /// Types the PIN and Return.
    fn type_pin(&self, pin: &str) -> bool;
    /// Tells this desktop's client that another person took over.
    fn disconnect(&self);
}

fn answer(desktop: &impl Desktop, request: &Request, withdrawn: &AtomicBool) -> Reply {
    match request {
        Request::Ping if !desktop.ready() => Reply::Failed,
        Request::Ping => Reply::Ready { in_use: !desktop.locked() },
        Request::Lock if desktop.has_client() => Reply::Failed,
        Request::Lock => match desktop.locked() || !desktop.on_screen() || desktop.lock() {
            true => Reply::Hidden,
            false => Reply::Failed,
        },
        Request::ClientGone => match desktop.locked() || !desktop.on_screen() || desktop.client_gone() {
            true => Reply::Hidden,
            false => Reply::Failed,
        },
        Request::Locked if !desktop.has_client() || !desktop.on_screen() => Reply::Failed,
        Request::Locked if desktop.locked() => Reply::Locked,
        Request::Locked => Reply::Open,
        Request::Unlock { pin, ahead } => unlock(desktop, &pin.0, *ahead, withdrawn),
        Request::TakeOver { name } => {
            if !desktop.on_screen() {
                return Reply::Hidden;
            }
            if !desktop.locked() {
                match desktop.ask(&crate::ask_dialog::readable(name), withdrawn) {
                    Some(true) => {}
                    Some(false) => return Reply::Declined,
                    None => return Reply::Failed,
                }
            }
            if withdrawn.load(Ordering::Relaxed) {
                return Reply::Failed;
            }
            // First, because the session breaks off when its display goes off the screen. The client would connect
            // again at once if it didn't know why.
            desktop.disconnect();
            for _ in 0..LAST_WORDS.as_millis() / 20 {
                if !desktop.has_client() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            // Getting back to the desktop takes the account's password after this.
            if desktop.show_login_window() {
                return Reply::Hidden;
            }
            // The other person must not get an open desktop.
            desktop.lock();
            Reply::Failed
        }
    }
}

fn unlock(desktop: &impl Desktop, pin: &str, ahead: bool, withdrawn: &AtomicBool) -> Reply {
    const POLL: Duration = Duration::from_millis(100);
    if !(ahead || desktop.has_client()) || !desktop.on_screen() {
        return Reply::Failed;
    }
    // Never into an open desktop.
    if !desktop.locked() {
        return Reply::Open;
    }
    if !desktop.type_pin(pin) {
        return Reply::Failed;
    }
    for _ in 0..50 {
        std::thread::sleep(POLL);
        if !desktop.locked() {
            if ahead {
                return Reply::Open;
            }
            // The client may have left while the PIN was typed. The lock at its end found the desktop locked then.
            std::thread::sleep(POLL * 10);
            if !desktop.has_client() {
                desktop.lock();
                return Reply::Failed;
            }
            return Reply::Open;
        }
        // The front door knows from the card that the PIN was wrong.
        if withdrawn.load(Ordering::Relaxed) {
            break;
        }
    }
    Reply::Failed
}

/// Locks a desktop that was opened ahead of its client if no client has it for `patience`. Watches for twice as long.
fn lock_without_client(desktop: &impl Desktop, patience: Duration) {
    const STEPS: u32 = 20;
    let mut alone = 0;
    for _ in 0..STEPS * 2 {
        std::thread::sleep(patience / STEPS);
        alone = if desktop.locked() || desktop.has_client() { 0 } else { alone + 1 };
        if alone == STEPS {
            warn!("no client came for the desktop that was opened for it: locking it");
            desktop.lock();
            return;
        }
    }
}

/// Answers the front door at `path`. Must run inside a tokio runtime.
pub fn serve(path: &Path, desktop: impl Desktop) -> Result<()> {
    let listener = crate::local_socket::bind_private(path).with_context(|| format!("bind {}", path.display()))?;
    let desktop = Arc::new(desktop);
    let one_at_a_time = Arc::new(tokio::sync::Mutex::new(()));
    tokio::spawn(async move {
        loop {
            let stream = match listener.accept().await {
                Ok((stream, _)) => stream,
                Err(error) => {
                    warn!(%error, "control socket: accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            if !crate::local_socket::peer_allowed(&stream, true) {
                warn!("control socket: refused a connection from another user");
                continue;
            }
            let (desktop, one_at_a_time) = (Arc::clone(&desktop), Arc::clone(&one_at_a_time));
            tokio::spawn(async move {
                if let Err(error) = serve_one(stream, desktop, &one_at_a_time).await {
                    warn!(error = format!("{error:#}"), "control socket: request failed");
                }
            });
        }
    });
    Ok(())
}

async fn serve_one(stream: UnixStream, desktop: Arc<impl Desktop>, one_at_a_time: &tokio::sync::Mutex<()>) -> Result<()> {
    let mut stream = BufReader::new(stream);
    let request: Request = tokio::time::timeout(READ_TIMEOUT, read_line(&mut stream)).await.context("no request")??;
    let _turn = match request {
        // A question that is open must not hold up the lock.
        Request::Ping | Request::Locked | Request::ClientGone => None,
        _ => Some(one_at_a_time.lock().await),
    };
    if let Request::Unlock { ahead: true, .. } = request {
        // Whatever happens to the front door meanwhile.
        let desktop = Arc::clone(&desktop);
        std::thread::spawn(move || lock_without_client(&*desktop, CLIENT_TIME));
    }
    let withdrawn = Arc::new(AtomicBool::new(false));
    let (flag, asked) = (Arc::clone(&withdrawn), request.clone());
    let mut answering = tokio::task::spawn_blocking(move || answer(&*desktop, &asked, &flag));
    let mut rest = [0; 1];
    let reply = tokio::select! {
        reply = &mut answering => reply?,
        _ = stream.read(&mut rest) => {
            // It ends soon, and the next request waits for it.
            withdrawn.store(true, Ordering::Relaxed);
            info!(?request, "control socket: withdrawn");
            answering.await?
        }
    };
    if !matches!(request, Request::Ping | Request::Locked) {
        info!(?request, ?reply, "control socket: answered");
    }
    let mut line = serde_json::to_vec(&reply)?;
    line.push(b'\n');
    let _ = stream.write_all(&line).await;
    Ok(())
}

/// The desktop that this server serves.
pub struct ThisDesktop;

impl Desktop for ThisDesktop {
    fn ready(&self) -> bool {
        !crate::console::moving()
    }

    fn on_screen(&self) -> bool {
        crate::console::on_console()
    }

    /// The server that runs as root is the one at the login window.
    #[cfg(target_os = "macos")]
    fn locked(&self) -> bool {
        crate::health::runs_as_root() || crate::virtual_display::screen_is_locked() == Some(true)
    }

    #[cfg(not(target_os = "macos"))]
    fn locked(&self) -> bool {
        false
    }

    fn has_client(&self) -> bool {
        // Nothing keeps count at the login window. The front door does.
        crate::health::runs_as_root() || crate::session_lock::is_open()
    }

    #[cfg(target_os = "macos")]
    fn ask(&self, name: &str, withdrawn: &AtomicBool) -> Option<bool> {
        crate::ask_dialog::ask(name, withdrawn)
    }

    #[cfg(not(target_os = "macos"))]
    fn ask(&self, _name: &str, _withdrawn: &AtomicBool) -> Option<bool> {
        Some(false)
    }

    fn show_login_window(&self) -> bool {
        crate::console::switch_to_login_window()
    }

    fn lock(&self) -> bool {
        crate::session_lock::hide()
    }

    fn client_gone(&self) -> bool {
        crate::session_lock::client_gone()
    }

    fn type_pin(&self, pin: &str) -> bool {
        crate::type_pin::type_pin(pin)
    }

    fn disconnect(&self) {
        use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};
        crate::control::disconnect(ErrorInfo::ProtocolIndependentCode(
            ProtocolIndependentCode::DisconnectedByOtherconnection,
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Clone, Copy, Default)]
    struct Fake {
        /// The PIN opens it, and then the client is gone.
        leaves: bool,
        off_screen: bool,
        locked: bool,
        has_client: bool,
        says: Option<bool>,
        stuck: bool,
    }

    struct Recorder(Fake, Mutex<Vec<&'static str>>);

    impl Recorder {
        fn did(&self, what: &'static str) {
            self.1.lock().unwrap().push(what);
        }
    }

    impl Desktop for Recorder {
        fn ready(&self) -> bool {
            true
        }
        fn on_screen(&self) -> bool {
            !self.0.off_screen
        }
        fn locked(&self) -> bool {
            self.0.locked && !self.1.lock().unwrap().contains(&"PIN")
        }
        fn has_client(&self) -> bool {
            self.0.has_client && !(self.0.leaves && self.1.lock().unwrap().contains(&"PIN"))
        }
        fn type_pin(&self, pin: &str) -> bool {
            assert_eq!(pin, "123456");
            self.did("PIN");
            true
        }
        fn ask(&self, _name: &str, withdrawn: &AtomicBool) -> Option<bool> {
            self.did("ask");
            while self.0.says.is_none() && !withdrawn.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.0.says
        }
        fn show_login_window(&self) -> bool {
            self.did("login window");
            !self.0.stuck
        }
        fn lock(&self) -> bool {
            self.did("lock");
            true
        }
        fn disconnect(&self) {
            self.did("disconnect");
        }
    }

    fn run(fake: Fake, request: Request) -> (Reply, Vec<&'static str>) {
        let desktop = Recorder(fake, Mutex::default());
        let reply = answer(&desktop, &request, &AtomicBool::new(false));
        (reply, desktop.1.into_inner().unwrap())
    }

    #[test]
    fn the_person_at_the_desktop_decides() {
        let take_over = || Request::TakeOver { name: "Bob".to_owned() };
        let yes = Fake { says: Some(true), ..Fake::default() };
        assert_eq!(run(yes, take_over()), (Reply::Hidden, vec!["ask", "disconnect", "login window"]));
        let no = Fake { says: Some(false), ..Fake::default() };
        assert_eq!(run(no, take_over()), (Reply::Declined, vec!["ask"]));
        let locked = Fake { locked: true, ..Fake::default() };
        assert_eq!(run(locked, take_over()), (Reply::Hidden, vec!["disconnect", "login window"]));
        let stuck = Fake { stuck: true, ..yes };
        assert_eq!(run(stuck, take_over()), (Reply::Failed, vec!["ask", "disconnect", "login window", "lock"]));
        let away = Fake { off_screen: true, ..Fake::default() };
        assert_eq!(run(away, take_over()), (Reply::Hidden, vec![]));
    }

    #[test]
    fn a_desktop_with_a_client_is_not_locked_from_outside() {
        assert_eq!(run(Fake::default(), Request::Lock), (Reply::Hidden, vec!["lock"]));
        let used = Fake { has_client: true, ..Fake::default() };
        assert_eq!(run(used, Request::Lock), (Reply::Failed, vec![]));
    }

    #[test]
    fn the_pin_is_typed_only_at_a_lock_screen_with_a_client() {
        let unlock = || Request::Unlock { pin: Pin("123456".to_owned()), ahead: false };
        let locked = Fake { has_client: true, locked: true, ..Fake::default() };
        assert_eq!(run(locked, Request::Locked), (Reply::Locked, vec![]));
        assert_eq!(run(locked, unlock()), (Reply::Open, vec!["PIN"]));
        let open = Fake { locked: false, ..locked };
        assert_eq!(run(open, Request::Locked), (Reply::Open, vec![]));
        assert_eq!(run(open, unlock()), (Reply::Open, vec![]));
        for nobody in [Fake { has_client: false, ..locked }, Fake { off_screen: true, ..locked }] {
            assert_eq!(run(nobody, Request::Locked), (Reply::Failed, vec![]));
            assert_eq!(run(nobody, unlock()), (Reply::Failed, vec![]));
        }
        assert_eq!(run(Fake { leaves: true, ..locked }, unlock()), (Reply::Failed, vec!["PIN", "lock"]));
        // Before the client comes, only if the front door says so. Nobody comes here.
        let ahead = Request::Unlock { pin: Pin("123456".to_owned()), ahead: true };
        let nobody = Fake { has_client: false, ..locked };
        assert_eq!(run(nobody, ahead.clone()), (Reply::Open, vec!["PIN"]));
        assert_eq!(run(Fake { off_screen: true, ..nobody }, ahead), (Reply::Failed, vec![]));
        for (fake, did) in [(Fake::default(), vec!["lock"]), (nobody, vec![]), (open, vec![])] {
            let desktop = Recorder(fake, Mutex::default());
            lock_without_client(&desktop, Duration::from_millis(40));
            assert_eq!(desktop.1.into_inner().unwrap(), did);
        }
        assert!(!format!("{:?}", unlock()).contains("123"));
        let line = serde_json::to_string(&unlock()).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), unlock());
    }

    #[test]
    fn names_are_shown_on_one_line() {
        assert_eq!(crate::ask_dialog::readable("Bob\n\u{1b}[2J@X"), "Bob[2J@X");
        assert_eq!(crate::ask_dialog::readable(&"李".repeat(100)).chars().count(), 64);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn hanging_up_withdraws_the_question() {
        let path = std::env::temp_dir().join(format!("macrdp-control-{}.sock", std::process::id()));
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        serve(&path, Recorder(Fake::default(), Mutex::default())).unwrap();
        assert_eq!(request(&path, uid, &Request::Ping).await.unwrap(), Reply::Ready { in_use: true });
        assert!(request(&path, uid + 1, &Request::Ping).await.is_err());
        let take_over = Request::TakeOver { name: "Bob".to_owned() };
        let asked = tokio::time::timeout(Duration::from_millis(200), request(&path, uid, &take_over)).await;
        assert!(asked.is_err(), "answered: {asked:?}");
        // Answered only once the question before it is gone.
        let locked = tokio::time::timeout(Duration::from_secs(5), request(&path, uid, &Request::Lock)).await;
        assert_eq!(locked.unwrap().unwrap(), Reply::Hidden);
        let _ = std::fs::remove_file(&path);
    }
}
