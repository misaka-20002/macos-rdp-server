//! Who may have the Mac's screen, for the front door: one person at a time, as on Windows 10 and 11.
//!
//! A client whose person has the screen gets their desktop. If the Mac shows its login window, the client gets that,
//! and after the login its person's desktop. If another person has the screen, the client is told so in a
//! [`waiting_room`](crate::waiting_room), and that person is asked ([`crate::takeover`]).
//!
//! Only a person at the login window can bring a desktop back to the screen, so every change goes through it, and takes
//! the password of the Mac account, or its virtual smart card ([`crate::unlock`]). A client's connection can't move between
//! the servers behind the front door: it is closed, and the client connects again by itself. So someone with a card is
//! logged in before the client is passed on at all ([`Turns::log_in`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use anyhow::Result;
use sspi::kerberos::ClientPrincipal;
use tokio::time::{sleep, timeout, Instant};
use tracing::{error, info, warn};

use crate::console::Screen;
use crate::login_sessions::{self, Session};
use crate::rights::Users;
use crate::takeover::{self, Reply, Request};
use crate::waiting_room::{l, Page, Room};
use crate::{local_socket, session_socket, unlock};

const POLL: Duration = Duration::from_millis(500);
/// How long a server may take to start after a login or at the login window.
const START_TIME: Duration = Duration::from_secs(45);
/// How long a person whose client was sent to the login window has it for themselves.
const RESERVED: Duration = Duration::from_secs(60);
/// How long a desktop that was opened from a client may wait for that client before it is locked.
const CLAIM_TIME: Duration = Duration::from_secs(60);
/// The same if the client is known to be gone.
const GONE_TIME: Duration = Duration::from_secs(2);
/// How long a card may take to log its person in while the client sees nothing.
const LOGIN_TIME: Duration = Duration::from_secs(15);
/// How long the desktop's server may take after that.
const DESKTOP_TIME: Duration = Duration::from_secs(16);
/// A server that hasn't answered for this long isn't about to by itself: it starts at the login, and again when its
/// desktop goes on or off the screen.
const START_AFTER: Duration = Duration::from_secs(6);
/// How long someone who can't be asked yet is waited for.
const ASK_TIME: Duration = Duration::from_secs(20);
/// How long the change to the login window may take while the client sees nothing.
const SWITCH_TIME: Duration = Duration::from_secs(8);
/// How long macOS may take to end a login session.
const END_TIME: Duration = Duration::from_secs(20);

/// The server of a Mac account, or the one at the login window.
#[derive(Clone, Debug)]
pub struct Destination {
    pub uid: u32,
    /// Where its sockets are.
    pub folder: PathBuf,
}

impl Destination {
    pub fn session_socket(&self) -> PathBuf {
        self.folder.join(session_socket::SOCKET_NAME)
    }
}

/// What the turns are about. The real one is [`ThisMac`].
#[async_trait::async_trait(?Send)]
pub trait Mac {
    /// None if unknown.
    fn screen(&self) -> Option<Screen>;
    fn destination(&self, account: &str) -> Result<Destination>;
    /// The account of someone who logged on, or why they may not have a session.
    fn account_of(&self, client: &ClientPrincipal, named: &Users) -> Result<String>;
    fn login_window(&self) -> Destination;
    /// Everyone who is logged in, on the screen or behind it.
    fn sessions(&self) -> Vec<Session>;
    /// Whether the account that logged in there is gone.
    fn is_left_over(&self, session: &Session) -> bool;
    async fn end_session(&self, uid: u32) -> Result<()>;
    /// Starts the server of someone who is logged in.
    async fn start_server(&self, uid: u32) -> Result<()>;
    async fn request(&self, to: &Destination, request: &Request) -> Result<Reply>;
    /// Whether the desktop of that user has started. True if unknown.
    fn has_desktop(&self, uid: u32) -> bool;
    /// Whether that person has a smart card that opens their desktop now.
    fn has_card(&self, person: &Person) -> bool;
    /// Puts that card into the reader.
    async fn card(&self, person: &Person) -> Result<Box<dyn unlock::Card>>;
}

pub struct ThisMac;

#[async_trait::async_trait(?Send)]
impl Mac for ThisMac {
    fn screen(&self) -> Option<Screen> {
        crate::console::screen()
    }

    fn destination(&self, account: &str) -> Result<Destination> {
        crate::front_door::destination(account)
    }

    fn account_of(&self, client: &ClientPrincipal, named: &Users) -> Result<String> {
        crate::rights::account_of(client.components(), client.realm(), named, &crate::rights::ThisMac)
    }

    /// Its server runs as root, with root's home folder (front-door.sh).
    fn login_window(&self) -> Destination {
        Destination { uid: 0, folder: local_socket::app_support_path_in("/var/root".as_ref(), "") }
    }

    fn sessions(&self) -> Vec<Session> {
        crate::console::sessions()
    }

    fn is_left_over(&self, session: &Session) -> bool {
        login_sessions::is_left_over(session, |name| Ok(local_socket::account(name)?.map(|(uid, _)| uid)))
    }

    async fn end_session(&self, uid: u32) -> Result<()> {
        login_sessions::end(uid).await
    }

    async fn start_server(&self, uid: u32) -> Result<()> {
        login_sessions::start_server(uid).await
    }

    fn has_desktop(&self, uid: u32) -> bool {
        login_sessions::has_desktop(uid)
    }

    async fn request(&self, to: &Destination, request: &Request) -> Result<Reply> {
        takeover::request(&to.folder.join(takeover::SOCKET_NAME), to.uid, request).await
    }

    fn has_card(&self, person: &Person) -> bool {
        // A new login needs the password: without it macOS doesn't unlock the account's keys, and may never get to the
        // desktop.
        crate::login_card::exists(person.uid) && self.has_desktop(person.uid)
    }

    async fn card(&self, person: &Person) -> Result<Box<dyn unlock::Card>> {
        Ok(Box::new(crate::login_card::insert(&person.account, person.uid).await?))
    }
}

/// What a client gets.
#[derive(Clone, Debug, PartialEq)]
pub enum Turn {
    /// Its person's desktop, which is on the screen.
    Own,
    LoginWindow,
    /// Its person has logged in, but macOS asks something before the desktop starts, such as the password for a new
    /// keychain at the first login. The server at the login window still runs, and shows it.
    Entering,
    /// The login window, but another person's client has it.
    LoginBusy { name: String },
    Other { account: String, name: String },
}

/// Someone who logged on at the front door.
#[derive(Clone, Debug)]
pub struct Person {
    pub account: String,
    pub uid: u32,
    /// In the domain.
    pub name: String,
}

/// Whose client has the login window.
struct Login {
    id: u64,
    account: String,
    name: String,
    /// None while the client is connected.
    until: Option<Instant>,
}

#[derive(Default)]
struct State {
    login: Option<Login>,
    next_id: u64,
    /// When a client was last passed on to the desktop of each user.
    served: HashMap<u32, Instant>,
    /// How many clients each user has there now.
    connected: HashMap<u32, usize>,
}

/// How a waiting room ends.
#[derive(Debug, PartialEq)]
pub enum End {
    /// The client has to connect again to go on.
    Reconnect,
    Leave,
}

pub struct Turns<M> {
    mac: M,
    state: RefCell<State>,
}

/// A client that was passed on. Tells [`Turns`] when it is gone.
pub struct Passed<M: Mac + 'static> {
    turns: Rc<Turns<M>>,
    /// At the login window.
    login: Option<u64>,
    /// At the desktop of this person.
    desktop: Option<Session>,
    /// Its client isn't passed on yet.
    ahead: bool,
    /// How long a desktop that was opened at the login window waits for the client.
    claim_time: Duration,
    /// Ends when the login card is out of the reader, or wasn't needed.
    card: tokio::task::JoinHandle<()>,
    /// The person's desktop, if it is unlocked before the client is passed on to it.
    unlocks: Option<Destination>,
    /// Ends with this.
    _client: Rc<()>,
}

impl<M: Mac + 'static> Passed<M> {
    /// The client is gone and wasn't passed on to a desktop, so nobody comes for one.
    pub fn gone(mut self) {
        self.claim_time = GONE_TIME;
        if let Some(server) = self.unlocks.take() {
            tokio::task::spawn_local(Rc::clone(&self.turns).lock_opened(server));
        }
    }
}

impl<M: Mac + 'static> Drop for Passed<M> {
    fn drop(&mut self) {
        let ended = Instant::now();
        if let Some(session) = &self.desktop {
            let left = self.turns.state.borrow_mut().connected.get_mut(&session.uid).is_some_and(|clients| {
                *clients -= 1;
                *clients == 0
            });
            if left && !self.ahead {
                tokio::task::spawn_local(Rc::clone(&self.turns).lock_left(session.clone(), ended));
            }
        }
        let Some(id) = self.login else {
            if let Some(session) = self.desktop.take() {
                tokio::task::spawn_local(Rc::clone(&self.turns).end_unfinished(session, ended));
            }
            return;
        };
        if let Some(login) = self.turns.state.borrow_mut().login.as_mut().filter(|login| login.id == id) {
            login.until = Some(ended + Duration::from_secs(15));
        }
        tokio::task::spawn_local(Rc::clone(&self.turns).lock_unclaimed(ended, self.claim_time));
    }
}

impl<M: Mac + 'static> Turns<M> {
    pub fn new(mac: M) -> Rc<Self> {
        Rc::new(Self { mac, state: RefCell::default() })
    }

    pub fn destination(&self, account: &str) -> Result<Destination> {
        self.mac.destination(account)
    }

    pub fn account_of(&self, client: &ClientPrincipal, named: &Users) -> Result<String> {
        self.mac.account_of(client, named)
    }

    /// Whether a login session belongs to `person`. Their user ID isn't enough.
    fn is_theirs(&self, uid: u32, account: &str, person: &Person) -> bool {
        uid == person.uid
            && (account == person.account || !self.mac.is_left_over(&Session { uid, account: account.to_owned() }))
    }

    /// Ends the login sessions of accounts that are gone, if they are in the way of `person`: one with the same user ID,
    /// since macOS would take the person there, and one that is on the screen, since nobody can be asked for it. Also
    /// one of `person` behind the screen whose login stopped before the desktop: a new login would go on there. False if
    /// one is still there.
    pub async fn end_left_over_sessions(&self, person: &Person) -> bool {
        let shown = match self.mac.screen() {
            Some(Screen::Person { uid, .. }) => Some(uid),
            _ => None,
        };
        let in_the_way = |session: &Session| {
            (session.uid == person.uid || Some(session.uid) == shown) && self.mac.is_left_over(session)
        };
        for session in self.mac.sessions().into_iter().filter(in_the_way) {
            let uid = session.uid;
            warn!(uid, account = session.account, "the account of this login session is gone: ending the session");
            if !self.end(&session, Some(uid) == shown).await {
                return false;
            }
        }
        let theirs = |session: &Session| session.uid == person.uid && shown != Some(person.uid);
        if let Some(session) = self.mac.sessions().into_iter().find(theirs) {
            if self.is_unfinished(person.uid).await {
                warn!(uid = person.uid, account = session.account, "their last login stopped before the desktop: ending it");
                return self.end(&session, false).await;
            }
        }
        true
    }

    /// False if the session is still there.
    async fn end(&self, session: &Session, shown: bool) -> bool {
        let (uid, account) = (session.uid, &session.account);
        if let Err(error) = self.mac.end_session(uid).await {
            warn!(uid, error = format!("{error:#}"), "can't end the session");
        }
        let started = Instant::now();
        while self.mac.sessions().contains(session) {
            if started.elapsed() > END_TIME {
                warn!(uid, account, "the session doesn't end");
                return false;
            }
            sleep(POLL).await;
        }
        // The login window and its server come next.
        while shown && started.elapsed() < END_TIME {
            if self.in_use(&self.mac.login_window()).await.is_some() {
                break;
            }
            sleep(POLL).await;
        }
        true
    }

    /// Whether the login of a user stopped before the desktop. macOS can't lock such a session.
    async fn is_unfinished(&self, uid: u32) -> bool {
        for _ in 0..4 {
            if self.mac.has_desktop(uid) {
                return false;
            }
            sleep(POLL).await;
        }
        true
    }

    /// Ends the session on the screen if its login stopped before the desktop. Nothing is open there that could be lost.
    async fn end_if_unfinished(&self, uid: u32) -> bool {
        let shown = match self.mac.screen() {
            Some(Screen::Person { uid: now, account, .. }) if now == uid => Session { uid, account },
            _ => return false,
        };
        if !self.is_unfinished(uid).await {
            return false;
        }
        warn!(uid, account = shown.account, "this login stopped before the desktop: ending its session");
        self.end(&shown, true).await
    }

    /// The last client of a desktop is gone since `ended`. Its server locks the desktop by itself, unless the thread that
    /// serves clients is stuck, so it is told as well.
    async fn lock_left(self: Rc<Self>, session: Session, ended: Instant) {
        let Ok(server) = self.mac.destination(&session.account) else { return };
        for _ in 0..5 {
            sleep(POLL).await;
            let there = matches!(self.mac.screen(), Some(Screen::Person { uid, .. }) if uid == session.uid);
            if !there || self.state.borrow().served.get(&session.uid).is_some_and(|at| *at > ended) {
                return;
            }
            let answer = timeout(Duration::from_secs(10), self.mac.request(&server, &Request::ClientGone)).await;
            if matches!(answer, Ok(Ok(Reply::Hidden))) {
                return;
            }
        }
        warn!(account = session.account, "the desktop isn't locked after its client left");
    }

    /// The last client of a desktop is gone since `ended`. If the login never got to the desktop, nothing locks it.
    async fn end_unfinished(self: Rc<Self>, session: Session, ended: Instant) {
        if !self.is_unfinished(session.uid).await {
            return;
        }
        while ended.elapsed() < CLAIM_TIME {
            if self.state.borrow().served.get(&session.uid).is_some_and(|at| *at >= ended) {
                return;
            }
            if self.mac.has_desktop(session.uid) {
                return self.lock_unclaimed(ended, GONE_TIME).await;
            }
            sleep(POLL).await;
        }
        self.end_if_unfinished(session.uid).await;
    }

    /// Whether a client had the desktop of this user, and none has it now.
    fn was_left(&self, uid: u32) -> bool {
        let state = self.state.borrow();
        state.served.contains_key(&uid) && state.connected.get(&uid).is_none_or(|clients| *clients == 0)
    }

    /// Starts the server of a user once if it hasn't answered since `silent` for too long.
    async fn start_silent(&self, uid: u32, silent: Instant, asked: &mut bool) {
        if *asked || silent.elapsed() < START_AFTER {
            return;
        }
        *asked = true;
        if let Err(error) = self.mac.start_server(uid).await {
            warn!(uid, error = format!("{error:#}"), "can't start the server");
        }
    }

    /// None if macOS doesn't say what is on the screen.
    pub fn turn(&self, person: &Person) -> Option<Turn> {
        Some(match self.mac.screen()? {
            Screen::Person { uid, account, .. } if self.is_theirs(uid, &account, person) => Turn::Own,
            Screen::Person { account, name, .. } => Turn::Other { account, name },
            Screen::LoginWindow => match &self.state.borrow().login {
                Some(login)
                    if login.account != person.account && login.until.is_none_or(|until| until > Instant::now()) =>
                {
                    Turn::LoginBusy { name: login.name.clone() }
                }
                _ => Turn::LoginWindow,
            },
        })
    }

    /// [`Turn::Entering`] instead of `turn` if it is that.
    pub async fn or_entering(&self, turn: Turn, person: &Person) -> Turn {
        let entering = turn == Turn::Own
            && self.server(&turn, person).await.is_none()
            && self.server(&Turn::Entering, person).await.is_some();
        if entering { Turn::Entering } else { turn }
    }

    /// The server for `turn`, if it takes clients.
    pub async fn server(&self, turn: &Turn, person: &Person) -> Option<Destination> {
        let to = match turn {
            Turn::Own => self.mac.destination(&person.account).ok()?,
            Turn::LoginWindow | Turn::Entering => self.mac.login_window(),
            _ => return None,
        };
        self.in_use(&to).await.map(|_| to)
    }

    /// Whether someone may be at the desktop of a server, or None if it doesn't answer.
    async fn in_use(&self, server: &Destination) -> Option<bool> {
        match timeout(Duration::from_secs(3), self.mac.request(server, &Request::Ping)).await {
            Ok(Ok(Reply::Ready { in_use })) => Some(in_use),
            _ => None,
        }
    }

    fn reserve(&self, person: &Person, until: Option<Instant>) -> u64 {
        let mut state = self.state.borrow_mut();
        state.next_id += 1;
        let id = state.next_id;
        state.login = Some(Login { id, account: person.account.clone(), name: person.name.clone(), until });
        id
    }

    fn release(&self, id: u64) {
        let mut state = self.state.borrow_mut();
        if state.login.as_ref().is_some_and(|login| login.id == id) {
            state.login = None;
        }
    }

    /// Shows the login window for `person` if nobody has to be asked, because the desktop on the screen is locked. For a
    /// client that isn't passed on yet.
    pub async fn take_locked(&self, person: &Person) {
        let Some(Turn::Other { account, .. }) = self.turn(person) else { return };
        let Ok(server) = self.mac.destination(&account) else { return };
        if self.in_use(&server).await != Some(false) {
            return;
        }
        info!(account, by = person.name, "another person wants the Mac's screen, which is locked");
        let id = self.reserve(person, Some(Instant::now() + SWITCH_TIME * 2));
        let switched = async {
            // Its server asks if the desktop was unlocked just now. That is for the waiting room, so it is withdrawn.
            let answer = self.mac.request(&server, &Request::TakeOver { name: person.name.clone() }).await;
            while matches!(answer, Ok(Reply::Hidden)) {
                if self.server(&Turn::LoginWindow, person).await.is_some()
                    && self.turn(person) == Some(Turn::LoginWindow)
                {
                    return true;
                }
                sleep(POLL / 2).await;
            }
            false
        };
        if !timeout(SWITCH_TIME, switched).await.unwrap_or(false) {
            warn!(account, "the login window isn't there yet");
            if self.turn(person) != Some(Turn::LoginWindow) {
                self.release(id);
            }
        }
    }

    /// The client of `person` is passed on for `turn`.
    pub fn passed(self: &Rc<Self>, turn: &Turn, person: &Person) -> Passed<M> {
        self.start(turn, person, false)
    }

    fn start(self: &Rc<Self>, turn: &Turn, person: &Person, ahead: bool) -> Passed<M> {
        let login = matches!(turn, Turn::LoginWindow | Turn::Entering).then(|| self.reserve(person, None));
        let desktop = (*turn != Turn::LoginWindow).then(|| {
            let mut state = self.state.borrow_mut();
            state.served.insert(person.uid, Instant::now());
            *state.connected.entry(person.uid).or_default() += 1;
            Session { uid: person.uid, account: person.account.clone() }
        });
        let client = Rc::new(());
        // Not a part of the session: a login ends that, and the card has to stay a little longer.
        let (turns, turn, person, there) = (Rc::clone(self), turn.clone(), person.clone(), Rc::downgrade(&client));
        let card = tokio::task::spawn_local(async move { unlock::open(&turns.mac, &turn, &person, ahead, there).await });
        Passed { turns: Rc::clone(self), login, desktop, ahead, claim_time: CLAIM_TIME, card, unlocks: None, _client: client }
    }

    /// Starts to log `person` in at the login window with their card, or to unlock their desktop, for a client that
    /// isn't passed on yet. None if that isn't possible or needed. [`Self::logged_in`] waits for the end.
    pub async fn log_in(self: &Rc<Self>, turn: &Turn, person: &Person) -> Option<Passed<M>> {
        if !self.mac.has_card(person) {
            return None;
        }
        let server = self.server(turn, person).await?;
        let unlocks = *turn == Turn::Own;
        if unlocks && self.in_use(&server).await != Some(false) {
            return None;
        }
        let mut login = self.start(turn, person, true);
        login.unlocks = unlocks.then_some(server);
        Some(login)
    }

    /// The client is gone while its desktop was being unlocked.
    async fn lock_opened(self: Rc<Self>, server: Destination) {
        for _ in 0..20 {
            if self.in_use(&server).await == Some(true) {
                // Not if another client has the desktop by now.
                let _ = self.mac.request(&server, &Request::Lock).await;
                return;
            }
            sleep(POLL).await;
        }
    }

    /// Waits until the desktop of `person` takes clients, or it is clear that the card doesn't bring it back.
    pub async fn logged_in(&self, login: &Passed<M>, person: &Person) {
        let started = Instant::now();
        let waits = async || match &login.unlocks {
            None => self.turn(person) == Some(Turn::LoginWindow),
            Some(server) => self.turn(person) == Some(Turn::Own) && self.in_use(server).await != Some(true),
        };
        while waits().await {
            if login.card.is_finished() || started.elapsed() > LOGIN_TIME {
                info!(account = person.account, "the login card didn't open the desktop: passing the client on as it is");
                return;
            }
            sleep(POLL / 2).await;
        }
        if login.unlocks.is_some() {
            return;
        }
        let desktop = async {
            // Twice, because a server whose desktop comes back to the screen starts again.
            let (mut ready, mut entering) = (0, 0);
            let (silent, mut asked) = (Instant::now(), false);
            // The server at the login window ends at once if the desktop starts.
            while ready < 2 && entering < 6 {
                self.start_silent(person.uid, silent, &mut asked).await;
                let now = self.or_entering(Turn::Own, person).await;
                entering = if now == Turn::Entering { entering + 1 } else { 0 };
                ready = if self.server(&Turn::Own, person).await.is_some() { ready + 1 } else { 0 };
                sleep(POLL).await;
            }
        };
        let _ = timeout(DESKTOP_TIME, desktop).await;
    }

    /// Waits until the screen shows something else than what the client was passed on to.
    pub async fn over(&self, turn: &Turn, person: &Person) {
        // Someone who logs in is on the screen for good. A desktop may be away for a moment.
        let polls = if *turn == Turn::LoginWindow { 1 } else { 6 };
        let mut away = 0;
        while away < polls {
            sleep(POLL).await;
            let same = match self.mac.screen() {
                None => true,
                Some(Screen::LoginWindow) => *turn == Turn::LoginWindow,
                Some(Screen::Person { uid, account, .. }) => {
                    matches!(turn, Turn::Own | Turn::Entering) && self.is_theirs(uid, &account, person)
                }
            };
            away = if same { 0 } else { away + 1 };
        }
    }

    /// A client had the login window until `ended`. If someone logged in there, the desktop is open, so it is locked
    /// unless a client comes for it within `claim_time`.
    async fn lock_unclaimed(self: Rc<Self>, ended: Instant, claim_time: Duration) {
        let (uid, account) = loop {
            if let Some(Screen::Person { uid, account, .. }) = self.mac.screen() {
                break (uid, account);
            }
            if ended.elapsed() > Duration::from_secs(10) {
                return;
            }
            sleep(POLL).await;
        };
        let there = || matches!(self.mac.screen(), Some(Screen::Person { uid: now, .. }) if now == uid);
        let seen = Instant::now();
        // Its server also takes a moment to see that it is on the screen.
        while ended.elapsed() < claim_time || seen.elapsed() < GONE_TIME {
            let claimed = self.state.borrow().served.get(&uid).is_some_and(|at| *at >= ended);
            if claimed || !there() {
                return;
            }
            sleep(POLL).await;
        }
        info!(account, "nobody came back for the desktop after the login: locking it");
        let (silent, mut asked) = (Instant::now(), false);
        while there() && ended.elapsed() < CLAIM_TIME * 3 {
            self.start_silent(uid, silent, &mut asked).await;
            if let Ok(server) = self.mac.destination(&account) {
                match self.mac.request(&server, &Request::Lock).await {
                    // Failed is a client that came just now, or a desktop that said so in its own log.
                    Ok(_) if self.mac.has_desktop(uid) => return,
                    Ok(_) => {}
                    Err(error) => warn!(account, error = format!("{error:#}"), "can't lock the desktop yet"),
                }
            }
            sleep(Duration::from_secs(2)).await;
        }
        if there() && !self.end_if_unfinished(uid).await {
            error!(account, "THE DESKTOP MAY BE OPEN: its server doesn't answer");
        }
    }

    /// Talks to the client of `person` until it can go on or gives up.
    pub async fn wait(&self, room: &mut Room, person: &Person) -> End {
        loop {
            let Some(turn) = self.turn(person) else { return End::Reconnect };
            let end = match &turn {
                Turn::Own | Turn::LoginWindow | Turn::Entering => self.wait_for_server(room, person, &turn).await,
                Turn::LoginBusy { name } => {
                    room.show(Page {
                        title: l("请稍候", "Please wait"),
                        message: l(
                            format!("{name} 正在登录这台 Mac。之后会询问对方是否让您使用。"),
                            format!("{name} is logging in to this Mac. After that they are asked whether you may use it."),
                        ),
                        buttons: vec![l("取消", "Cancel")],
                    });
                    tokio::select! {
                        () = self.changes(person, &turn) => None,
                        _ = room.chosen() => Some(End::Leave),
                    }
                }
                Turn::Other { account, name } => self.ask(room, person, &turn, account, name).await,
            };
            if let Some(end) = end {
                return end;
            }
        }
    }

    async fn changes(&self, person: &Person, turn: &Turn) {
        while self.turn(person).as_ref() == Some(turn) {
            sleep(POLL).await;
        }
    }

    async fn wait_for_server(&self, room: &mut Room, person: &Person, turn: &Turn) -> Option<End> {
        let (title, message) = if *turn == Turn::Own {
            (
                l("正在准备您的桌面", "Preparing your desktop"),
                l("准备好后会自动重新连接。", "You are connected again when it is ready."),
            )
        } else if self.mac.has_card(person) {
            (
                l("正在打开登录界面", "Opening the login window"),
                l(
                    "准备好后会自动重新连接并登录，请不要按键。如果没有自动登录，请选择您的 Mac 账户并输入密码。",
                    "You are connected again and logged in when it is ready; don't press any keys. If that doesn't \
                     happen, choose your Mac account there and enter its password.",
                ),
            )
        } else {
            (
                l("正在打开登录界面", "Opening the login window"),
                l(
                    "准备好后会自动重新连接。请在登录界面选择您的 Mac 账户并输入密码。",
                    "You are connected again when it is ready. Choose your Mac account there and enter its password.",
                ),
            )
        };
        room.show(Page { title, message, buttons: vec![l("取消", "Cancel")] });
        let server = async {
            let (silent, mut asked) = (Instant::now(), false);
            loop {
                if self.turn(person).as_ref() != Some(turn) {
                    return false;
                }
                if *turn == Turn::Own {
                    self.start_silent(person.uid, silent, &mut asked).await;
                }
                if self.server(&self.or_entering(turn.clone(), person).await, person).await.is_some() {
                    return true;
                }
                sleep(POLL).await;
            }
        };
        let ready = tokio::select! {
            ready = timeout(START_TIME, server) => ready,
            _ = room.chosen() => return Some(End::Leave),
        };
        match ready {
            Ok(false) => None,
            Ok(true) => {
                if *turn == Turn::LoginWindow {
                    self.reserve(person, Some(Instant::now() + RESERVED));
                }
                Some(End::Reconnect)
            }
            Err(_) => {
                warn!(account = person.account, ?turn, "no server takes clients there");
                let message = l(
                    "这里没有运行远程桌面服务。请在这台 Mac 上打开 macOS RDP Server，或联系管理员。",
                    "The remote desktop server isn't running there. Open macOS RDP Server on this Mac, or ask its \
                     administrator.",
                );
                self.notice(room, message).await
            }
        }
    }

    async fn ask(&self, room: &mut Room, person: &Person, turn: &Turn, account: &str, name: &str) -> Option<End> {
        let mut server = self.mac.destination(account).ok();
        let uid = server.as_ref().map(|server| server.uid);
        if let Some(uid) = uid.filter(|uid| self.was_left(*uid)) {
            if self.end_if_unfinished(uid).await {
                return None;
            }
        }
        let mut in_use = match &server {
            Some(server) => self.in_use(server).await,
            None => None,
        };
        if let (Some(theirs), None) = (&server, in_use) {
            room.show(Page {
                title: l("请稍候", "Please wait"),
                message: l(
                    format!("{name} 正在使用这台 Mac。正在准备询问对方。"),
                    format!("{name} is using this Mac. Getting ready to ask them."),
                ),
                buttons: vec![l("取消", "Cancel")],
            });
            let answers = async {
                let (silent, mut asked) = (Instant::now(), false);
                while in_use.is_none() && silent.elapsed() < ASK_TIME {
                    self.start_silent(theirs.uid, silent, &mut asked).await;
                    sleep(POLL).await;
                    in_use = self.in_use(theirs).await;
                }
            };
            tokio::select! {
                () = answers => {}
                () = self.changes(person, turn) => return None,
                _ = room.chosen() => return Some(End::Leave),
            }
            // They haven't got to their desktop yet. The server at the login window hides what they see.
            if in_use.is_none() {
                server = Some(self.mac.login_window());
                in_use = self.in_use(&self.mac.login_window()).await;
            }
        }
        let (Some(server), Some(mut in_use)) = (server, in_use) else {
            warn!(account, "can't ask the person at the Mac: the account's server doesn't answer");
            let message = l(
                format!("{name} 正在使用这台 Mac，而且现在无法询问对方。请稍后再试。"),
                format!("{name} is using this Mac and can't be asked right now. Try again later."),
            );
            return self.notice(room, message).await;
        };
        let seconds = takeover::ANSWER_TIME.as_secs();
        if in_use {
            room.show(Page {
                title: l("另一位用户正在使用这台 Mac", "Another person is using this Mac"),
                message: l(
                    format!("如果继续，会询问 {name}。对方同意，或者 {seconds} 秒内没有回答，就会断开对方的连接。对方的程序会继续运行。"),
                    format!(
                        "If you continue, {name} is asked. They are disconnected if they agree, or don't answer in \
                         {seconds} seconds. Their programs go on running."
                    ),
                ),
                buttons: vec![l("继续", "Continue"), l("取消", "Cancel")],
            });
            tokio::select! {
                () = self.changes(person, turn) => return None,
                button = room.chosen() => if button != 0 { return Some(End::Leave) },
                // They left meanwhile, so nobody has to be asked.
                () = self.until_locked(&server) => in_use = false,
                () = sleep(Duration::from_secs(120)) => return Some(End::Leave),
            }
        }
        room.show(Page {
            title: l("请稍候", "Please wait"),
            message: if in_use {
                l(
                    format!("正在等待 {name} 回答，最多 {seconds} 秒。"),
                    format!("Waiting for {name} to answer, {seconds} seconds at most."),
                )
            } else {
                l("正在切换到登录界面。", "Switching to the login window.")
            },
            buttons: vec![l("取消", "Cancel")],
        });
        info!(account, by = person.name, "another person wants the Mac's screen");
        // Before the login window shows, so that nobody else gets it first.
        let id = self.reserve(person, Some(Instant::now() + RESERVED));
        let request = Request::TakeOver { name: person.name.clone() };
        let answer = tokio::select! {
            answer = timeout(takeover::ANSWER_TIME + Duration::from_secs(30), self.mac.request(&server, &request)) => {
                answer.map_err(anyhow::Error::from).and_then(|answer| answer)
            }
            _ = room.chosen() => {
                self.release(id);
                return Some(End::Leave);
            }
        };
        info!(account, by = person.name, ?answer, "answer");
        if matches!(answer, Ok(Reply::Hidden)) && timeout(Duration::from_secs(10), self.changes(person, turn)).await.is_ok()
        {
            return None;
        }
        if let (Some(uid), false) = (uid, matches!(answer, Ok(Reply::Declined))) {
            if self.end_if_unfinished(uid).await {
                return None;
            }
        }
        self.release(id);
        // Their server ended while it asked, and locked the desktop.
        if answer.is_err() && timeout(Duration::from_secs(10), self.until_locked(&server)).await.is_ok() {
            return None;
        }
        let message = match answer {
            Ok(Reply::Declined) => l(
                format!("{name} 选择继续使用这台 Mac。请稍后再试。"),
                format!("{name} keeps using this Mac. Try again later."),
            ),
            _ => l(
                "没能切换到登录界面。请稍后再试。",
                "The Mac couldn't switch to its login window. Try again later.",
            ),
        };
        self.notice(room, message).await
    }

    async fn until_locked(&self, server: &Destination) {
        while self.in_use(server).await != Some(false) {
            sleep(POLL).await;
        }
    }

    /// The last page. It goes away by itself, so that nobody's client stays connected to it.
    async fn notice(&self, room: &mut Room, message: crate::waiting_room::Text) -> Option<End> {
        room.show(Page {
            title: l("现在无法使用这台 Mac", "This Mac isn't available"),
            message,
            buttons: vec![l("关闭", "Close")],
        });
        let _ = timeout(Duration::from_secs(60), room.chosen()).await;
        Some(End::Leave)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// A Mac with Alice (501) and Bob (502).
    #[derive(Clone)]
    struct Fake(Rc<FakeMac>);

    struct FakeMac {
        screen: RefCell<Screen>,
        /// The answer to a take-over, or None if nobody answers.
        answer: Cell<Option<Reply>>,
        locked: Cell<bool>,
        login_window_runs: Cell<bool>,
        own_server_runs: Cell<bool>,
        /// Whether the desktop of the person on the screen has started.
        desktop: Cell<bool>,
        /// Whether the front door can start the server of an account that doesn't run.
        starts: Cell<bool>,
        /// The account Carol is gone, but not her login session.
        carol: RefCell<Option<Session>>,
        /// Bob's session behind the screen, whose login stopped before the desktop.
        half: RefCell<Option<Session>>,
        requests: RefCell<Vec<(u32, Request)>>,
        /// Bob's card, once he has one.
        card: Option<Rc<FakeCard>>,
    }

    /// Takes the second PIN.
    #[derive(Default)]
    struct FakeCard {
        pins: Cell<u8>,
        inside: Cell<bool>,
    }

    struct Inside(Rc<FakeCard>);

    impl unlock::Card for Inside {
        fn pin(&self) -> crate::takeover::Pin {
            crate::takeover::Pin("123456".to_owned())
        }
        fn was_read(&self) -> bool {
            true
        }
        fn was_opened(&self) -> bool {
            self.0.pins.get() >= 2
        }
        fn refusals(&self) -> u8 {
            u8::from(self.0.pins.get() == 1)
        }
    }

    impl Drop for Inside {
        fn drop(&mut self) {
            self.0.inside.set(false);
        }
    }

    fn person(uid: u32, account: &str) -> Screen {
        Screen::Person { uid, account: account.to_owned(), name: account.to_owned() }
    }

    fn mac() -> Fake {
        Fake(Rc::new(FakeMac {
            screen: RefCell::new(person(501, "alice")),
            answer: Cell::new(Some(Reply::Hidden)),
            locked: Cell::new(false),
            login_window_runs: Cell::new(true),
            own_server_runs: Cell::new(true),
            desktop: Cell::new(true),
            starts: Cell::new(false),
            carol: RefCell::default(),
            half: RefCell::default(),
            requests: RefCell::default(),
            card: None,
        }))
    }

    #[async_trait::async_trait(?Send)]
    impl Mac for Fake {
        fn screen(&self) -> Option<Screen> {
            Some(self.0.screen.borrow().clone())
        }
        fn destination(&self, account: &str) -> Result<Destination> {
            let uid = if account == "alice" { 501 } else { 502 };
            Ok(Destination { uid, folder: PathBuf::new() })
        }
        fn account_of(&self, _client: &ClientPrincipal, _named: &Users) -> Result<String> {
            anyhow::bail!("not asked")
        }
        fn login_window(&self) -> Destination {
            Destination { uid: 0, folder: PathBuf::new() }
        }
        fn sessions(&self) -> Vec<Session> {
            let alice = Session { uid: 501, account: "alice".to_owned() };
            let half = (!self.0.desktop.get()).then(|| self.0.half.borrow().clone()).flatten();
            [alice].into_iter().chain(self.0.carol.borrow().clone()).chain(half).collect()
        }
        fn is_left_over(&self, session: &Session) -> bool {
            session.account == "carol"
        }
        async fn end_session(&self, uid: u32) -> Result<()> {
            if self.0.half.take().is_none() && self.0.desktop.get() {
                assert_eq!(self.0.carol.take().unwrap().uid, uid);
            }
            if matches!(*self.0.screen.borrow(), Screen::Person { uid: shown, .. } if shown == uid) {
                *self.0.screen.borrow_mut() = Screen::LoginWindow;
            }
            Ok(())
        }
        fn has_desktop(&self, _uid: u32) -> bool {
            self.0.desktop.get()
        }
        async fn start_server(&self, _uid: u32) -> Result<()> {
            anyhow::ensure!(self.0.starts.get(), "no login item");
            self.0.own_server_runs.set(true);
            Ok(())
        }
        async fn request(&self, to: &Destination, request: &Request) -> Result<Reply> {
            if *request == Request::Ping {
                let runs = if to.uid == 0 { &self.0.login_window_runs } else { &self.0.own_server_runs };
                anyhow::ensure!(runs.get(), "no server");
                return Ok(Reply::Ready { in_use: !self.0.locked.get() });
            }
            if *request == Request::Locked {
                return Ok(if self.0.locked.get() || to.uid == 0 { Reply::Locked } else { Reply::Open });
            }
            if let Request::Unlock { .. } = request {
                let card = self.0.card.as_ref().unwrap();
                assert!(card.inside.get());
                card.pins.set(card.pins.get() + 1);
                if card.pins.get() == 1 {
                    // Waits for a desktop that doesn't open.
                    return std::future::pending().await;
                }
                if card.pins.get() == 2 {
                    self.0.locked.set(false);
                    *self.0.screen.borrow_mut() = person(502, "bob");
                }
                return Ok(Reply::Failed);
            }
            if *request == Request::ClientGone {
                anyhow::ensure!(self.0.desktop.get(), "macOS doesn't lock that");
                self.0.locked.set(true);
                return Ok(Reply::Hidden);
            }
            self.0.requests.borrow_mut().push((to.uid, request.clone()));
            sleep(Duration::from_millis(100)).await;
            let Some(answer) = self.0.answer.get() else { std::future::pending().await };
            if answer == Reply::Hidden && *request != Request::Lock {
                *self.0.screen.borrow_mut() = Screen::LoginWindow;
            }
            Ok(answer)
        }
        fn has_card(&self, person: &Person) -> bool {
            person.uid == 502 && self.0.card.is_some()
        }
        async fn card(&self, _person: &Person) -> Result<Box<dyn unlock::Card>> {
            let card = self.0.card.as_ref().unwrap();
            card.inside.set(true);
            Ok(Box::new(Inside(Rc::clone(card))))
        }
    }

    fn bob() -> Person {
        Person { account: "bob".to_owned(), uid: 502, name: "bob@EXAMPLE.COM".to_owned() }
    }

    fn alice() -> Person {
        Person { account: "alice".to_owned(), uid: 501, name: "alice@EXAMPLE.COM".to_owned() }
    }

    /// Bob waits; `buttons` are chosen on the pages that he sees, one a page. Returns their titles too.
    async fn bob_waits(turns: &Turns<Fake>, buttons: &[usize]) -> (End, Vec<String>) {
        let (mut room, mut pages, chosen) = Room::for_test();
        let clicks = async {
            let mut titles = Vec::new();
            let mut buttons = buttons.iter();
            while pages.changed().await.is_ok() {
                titles.push(pages.borrow_and_update().title.en.clone());
                if let Some(button) = buttons.next() {
                    sleep(Duration::from_millis(10)).await;
                    chosen.send(*button).unwrap();
                }
            }
            titles
        };
        let wait = async move {
            let end = turns.wait(&mut room, &bob()).await;
            drop(room);
            end
        };
        tokio::join!(wait, clicks)
    }

    #[tokio::test(start_paused = true)]
    async fn a_person_is_asked_before_another_one_gets_the_login_window() {
        let mac = mac();
        let turns = Turns::new(mac.clone());
        let (end, titles) = bob_waits(&turns, &[0]).await;
        assert_eq!(end, End::Reconnect);
        assert_eq!(titles, ["Another person is using this Mac", "Please wait", "Opening the login window"]);
        assert_eq!(mac.0.requests.borrow()[0], (501, Request::TakeOver { name: bob().name }));
        // The login window is Bob's now, for a while.
        assert_eq!(turns.turn(&bob()), Some(Turn::LoginWindow));
        assert_eq!(turns.turn(&alice()), Some(Turn::LoginBusy { name: bob().name }));
        sleep(RESERVED * 2).await;
        assert_eq!(turns.turn(&alice()), Some(Turn::LoginWindow));
    }

    #[tokio::test(start_paused = true)]
    async fn a_no_and_a_change_of_mind_leave_everything_as_it_was() {
        let mac = mac();
        let turns = Turns::new(mac.clone());
        mac.0.answer.set(Some(Reply::Declined));
        let (end, titles) = bob_waits(&turns, &[0]).await;
        assert_eq!((end, titles.last().unwrap().as_str()), (End::Leave, "This Mac isn't available"));
        // Cancelled on the first page, then on the second one.
        mac.0.answer.set(None);
        mac.0.requests.borrow_mut().clear();
        assert_eq!(bob_waits(&turns, &[1]).await.0, End::Leave);
        assert!(mac.0.requests.borrow().is_empty());
        assert_eq!(bob_waits(&turns, &[0, 0]).await.0, End::Leave);
        assert_eq!(turns.turn(&alice()), Some(Turn::Own));
        assert!(turns.state.borrow().login.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_is_asked_at_a_locked_desktop() {
        let mac = mac();
        mac.0.locked.set(true);
        let (end, titles) = bob_waits(&Turns::new(mac), &[]).await;
        assert_eq!(end, End::Reconnect);
        assert!(!titles.contains(&"Another person is using this Mac".to_owned()), "{titles:?}");
    }

    /// Alice's server doesn't notice that her client is gone.
    #[tokio::test(start_paused = true)]
    async fn a_desktop_is_locked_when_its_client_leaves() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let mac = mac();
                let turns = Turns::new(mac.clone());
                let session = turns.passed(&Turn::Own, &alice());
                sleep(Duration::from_secs(60)).await;
                let leaves = async {
                    sleep(Duration::from_secs(5)).await;
                    assert!(!mac.0.locked.get());
                    drop(session);
                    sleep(Duration::from_secs(1)).await;
                    assert!(mac.0.locked.get());
                };
                // Bob sees the page and doesn't choose anything. It goes on by itself then.
                let ((end, titles), ()) = tokio::join!(bob_waits(&turns, &[]), leaves);
                assert_eq!(titles[0], "Another person is using this Mac");
                assert_eq!(end, End::Reconnect);
                // A client that comes back at once keeps its desktop.
                *mac.0.screen.borrow_mut() = person(501, "alice");
                mac.0.locked.set(false);
                let first = turns.passed(&Turn::Own, &alice());
                sleep(Duration::from_secs(1)).await;
                drop(first);
                sleep(POLL / 2).await;
                let _second = turns.passed(&Turn::Own, &alice());
                sleep(Duration::from_secs(60)).await;
                assert!(!mac.0.locked.get());
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_locked_desktop_makes_way_before_the_client_sees_anything() {
        for locked in [true, false] {
            let mac = mac();
            mac.0.locked.set(locked);
            let turns = Turns::new(mac.clone());
            turns.take_locked(&bob()).await;
            assert_eq!(turns.turn(&bob()) == Some(Turn::LoginWindow), locked);
            assert_eq!(mac.0.requests.borrow().len(), usize::from(locked));
        }
        // It doesn't work out: the waiting room goes on.
        let mac = mac();
        mac.0.locked.set(true);
        mac.0.answer.set(None);
        let turns = Turns::new(mac);
        timeout(Duration::from_secs(10), turns.take_locked(&bob())).await.unwrap();
        assert!(matches!(turns.turn(&bob()), Some(Turn::Other { .. })));
        assert!(turns.state.borrow().login.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_without_a_server_is_told_so() {
        let mac = mac();
        mac.0.own_server_runs.set(false);
        mac.0.login_window_runs.set(false);
        let turns = Turns::new(mac.clone());
        assert_eq!(bob_waits(&turns, &[]).await, (End::Leave, vec![
            "Please wait".to_owned(),
            "This Mac isn't available".to_owned(),
        ]));
        *mac.0.screen.borrow_mut() = person(502, "bob");
        let (end, titles) = bob_waits(&turns, &[]).await;
        assert_eq!((end, titles), (End::Leave, vec![
            "Preparing your desktop".to_owned(),
            "This Mac isn't available".to_owned(),
        ]));
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_does_not_run_is_started() {
        // Bob's own, and Alice's so that she can be asked.
        for (shown, first) in [(person(502, "bob"), "Preparing your desktop"), (person(501, "alice"), "Please wait")] {
            let mac = mac();
            mac.0.own_server_runs.set(false);
            mac.0.starts.set(true);
            *mac.0.screen.borrow_mut() = shown;
            let (end, titles) = bob_waits(&Turns::new(mac), &[]).await;
            assert_eq!(titles[0], first);
            let asked = titles.contains(&"Another person is using this Mac".to_owned());
            // Nobody clicks there.
            assert_eq!((end, asked), if titles[0] == "Please wait" { (End::Leave, true) } else { (End::Reconnect, false) });
        }
    }

    /// Bob has logged in, but macOS asks him something. He gets to see it, and Alice can still have the Mac.
    #[tokio::test(start_paused = true)]
    async fn a_question_before_the_desktop_reaches_its_person() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let Ok(mut inner) = Rc::try_unwrap(mac().0) else { panic!() };
                inner.card = Some(Rc::default());
                inner.screen = RefCell::new(Screen::LoginWindow);
                inner.own_server_runs.set(false);
                let mac = Fake(Rc::new(inner));
                let turns = Turns::new(mac.clone());
                let login = turns.log_in(&Turn::LoginWindow, &bob()).await.unwrap();
                let started = Instant::now();
                turns.logged_in(&login, &bob()).await;
                assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
                drop(login);
                let turn = turns.or_entering(turns.turn(&bob()).unwrap(), &bob()).await;
                assert_eq!(turn, Turn::Entering);
                assert_eq!(turns.server(&turn, &bob()).await.unwrap().uid, 0);
                let session = turns.passed(&turn, &bob());
                assert!(timeout(Duration::from_secs(60), turns.over(&turn, &bob())).await.is_err());
                // He leaves then, so the desktop is locked once there is one.
                mac.0.own_server_runs.set(true);
                drop(session);
                sleep(CLAIM_TIME * 2).await;
                assert_eq!(*mac.0.requests.borrow(), [(502, Request::Lock)]);
            })
            .await;
    }

    /// Bob's login stopped before the desktop, so nothing there can be locked.
    #[tokio::test(start_paused = true)]
    async fn a_login_without_a_desktop_is_ended_when_nobody_is_there() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let half = || {
                    let mac = mac();
                    *mac.0.screen.borrow_mut() = person(502, "bob");
                    mac.0.desktop.set(false);
                    (Turns::new(mac.clone()), mac)
                };
                let visit = async |turns: &Rc<Turns<Fake>>| {
                    let _there = turns.passed(&Turn::Own, &bob());
                    sleep(Duration::from_secs(1)).await;
                };
                // His client leaves. If it comes back soon, he goes on there.
                let (turns, mac) = half();
                visit(&turns).await;
                sleep(CLAIM_TIME / 2).await;
                let back = turns.passed(&Turn::Own, &bob());
                sleep(CLAIM_TIME * 2).await;
                assert_eq!(turns.turn(&bob()), Some(Turn::Own));
                drop(back);
                sleep(CLAIM_TIME * 2).await;
                assert_eq!(turns.turn(&bob()), Some(Turn::LoginWindow));
                assert!(mac.0.requests.borrow().is_empty());

                // Alice doesn't wait for that, and he isn't asked.
                let (turns, mac) = half();
                visit(&turns).await;
                let (mut room, _pages, _chosen) = Room::for_test();
                let end = timeout(Duration::from_secs(10), turns.wait(&mut room, &alice())).await;
                assert_eq!(end.unwrap(), End::Reconnect);
                assert!(mac.0.requests.borrow().is_empty());

                // A new login of his doesn't go on there.
                let mac = self::mac();
                mac.0.desktop.set(false);
                *mac.0.half.borrow_mut() = Some(Session { uid: 502, account: "bob".to_owned() });
                assert!(Turns::new(mac.clone()).end_left_over_sessions(&bob()).await);
                assert!(mac.0.half.borrow().is_none());

                // A desktop that starts late is locked.
                let (turns, mac) = half();
                visit(&turns).await;
                sleep(CLAIM_TIME / 2).await;
                mac.0.desktop.set(true);
                sleep(CLAIM_TIME).await;
                assert_eq!(*mac.0.requests.borrow(), [(502, Request::Lock)]);
                assert_eq!(turns.turn(&bob()), Some(Turn::Own));
            })
            .await;
    }

    /// Carol's account is gone. Bob has her user ID now, or she has the screen, or she is in nobody's way.
    #[tokio::test(start_paused = true)]
    async fn the_session_of_a_deleted_account_is_nobodys_desktop() {
        for (uid, shown, ends) in [(502, true, true), (502, false, true), (503, true, true), (503, false, false)] {
            let mac = mac();
            *mac.0.carol.borrow_mut() = Some(Session { uid, account: "carol".to_owned() });
            if shown {
                *mac.0.screen.borrow_mut() = person(uid, "carol");
            }
            let turns = Turns::new(mac.clone());
            let turn = turns.turn(&bob());
            assert!(matches!(turn, Some(Turn::Other { .. })), "{turn:?}");
            assert!(turns.end_left_over_sessions(&bob()).await);
            assert_eq!(mac.0.carol.borrow().is_none(), ends);
            assert_eq!(turns.turn(&bob()) == Some(Turn::LoginWindow), shown);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_is_let_go_when_the_screen_changes() {
        let mac = mac();
        let turns = Turns::new(mac.clone());
        assert!(timeout(Duration::from_secs(60), turns.over(&Turn::Own, &alice())).await.is_err());
        *mac.0.screen.borrow_mut() = Screen::LoginWindow;
        timeout(Duration::from_secs(5), turns.over(&Turn::Own, &alice())).await.unwrap();
        assert!(timeout(Duration::from_secs(60), turns.over(&Turn::LoginWindow, &bob())).await.is_err());
        *mac.0.screen.borrow_mut() = person(502, "bob");
        timeout(Duration::from_secs(1), turns.over(&Turn::LoginWindow, &bob())).await.unwrap();
    }

    /// At the login window and at the lock screen, unless the client leaves at once or the desktop is open.
    #[tokio::test(start_paused = true)]
    async fn a_card_opens_the_desktop_of_its_person() {
        for (turn, locked, leaves, pins) in [
            (Turn::LoginWindow, true, false, 2),
            (Turn::Own, true, false, 2),
            (Turn::Own, true, true, 0),
            (Turn::Own, false, false, 0),
        ] {
            tokio::task::LocalSet::new()
                .run_until(async {
                    let card = Rc::new(FakeCard::default());
                    let Ok(mut inner) = Rc::try_unwrap(mac().0) else { panic!() };
                    inner.card = Some(Rc::clone(&card));
                    inner.locked.set(locked);
                    let at_login = turn == Turn::LoginWindow;
                    inner.screen = RefCell::new(if at_login { Screen::LoginWindow } else { person(502, "bob") });
                    let turns = Turns::new(Fake(Rc::new(inner)));
                    let client = turns.passed(&turn, &bob());
                    if leaves {
                        drop(client);
                    } else {
                        // Long enough for the PINs, as the wrong one is noticed at once. A login ends the session.
                        sleep(Duration::from_secs(6)).await;
                        assert_eq!(card.inside.get(), pins > 0, "{turn:?}");
                        drop(client);
                    }
                    sleep(Duration::from_secs(40)).await;
                    assert_eq!((card.pins.get(), card.inside.get()), (pins, false), "{turn:?}");
                })
                .await;
        }
    }

    /// The card logs Bob in before his client is passed on. The client stays, or is gone meanwhile.
    #[tokio::test(start_paused = true)]
    async fn a_card_logs_in_before_the_client_is_passed_on() {
        for stays in [true, false] {
            tokio::task::LocalSet::new()
                .run_until(async {
                    let card = Rc::new(FakeCard::default());
                    let Ok(mut inner) = Rc::try_unwrap(mac().0) else { panic!() };
                    inner.card = Some(card);
                    inner.screen = RefCell::new(Screen::LoginWindow);
                    let mac = Fake(Rc::new(inner));
                    let turns = Turns::new(mac.clone());
                    assert!(turns.log_in(&Turn::LoginWindow, &alice()).await.is_none(), "she has no card");
                    let started = Instant::now();
                    let login = turns.log_in(&Turn::LoginWindow, &bob()).await.unwrap();
                    assert_eq!(turns.turn(&alice()), Some(Turn::LoginBusy { name: bob().name }));
                    turns.logged_in(&login, &bob()).await;
                    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
                    assert_eq!(turns.turn(&bob()), Some(Turn::Own));
                    let mut session = None;
                    if stays {
                        drop(login);
                        session = Some(turns.passed(&Turn::Own, &bob()));
                    } else {
                        login.gone();
                    }
                    sleep(Duration::from_secs(5)).await;
                    let locked = if stays { vec![] } else { vec![(502, Request::Lock)] };
                    assert_eq!(*mac.0.requests.borrow(), locked);
                    sleep(CLAIM_TIME * 4).await;
                    assert_eq!(*mac.0.requests.borrow(), locked);
                    drop(session);
                })
                .await;
        }
    }

    /// The same with a desktop that is on the screen but locked. One that is open needs no card.
    #[tokio::test(start_paused = true)]
    async fn a_card_unlocks_before_the_client_is_passed_on() {
        for stays in [true, false] {
            tokio::task::LocalSet::new()
                .run_until(async {
                    let card = Rc::new(FakeCard::default());
                    let Ok(mut inner) = Rc::try_unwrap(mac().0) else { panic!() };
                    inner.card = Some(Rc::clone(&card));
                    inner.screen = RefCell::new(person(502, "bob"));
                    let mac = Fake(Rc::new(inner));
                    let turns = Turns::new(mac.clone());
                    assert!(turns.log_in(&Turn::Own, &bob()).await.is_none());
                    mac.0.locked.set(true);
                    let login = turns.log_in(&Turn::Own, &bob()).await.unwrap();
                    if stays {
                        let started = Instant::now();
                        turns.logged_in(&login, &bob()).await;
                        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
                        assert!(!mac.0.locked.get());
                        drop(login);
                        let _session = turns.passed(&Turn::Own, &bob());
                        sleep(CLAIM_TIME).await;
                        assert_eq!((card.pins.get(), card.inside.get()), (2, false));
                        assert!(mac.0.requests.borrow().is_empty());
                    } else {
                        // Hangs up just before the desktop opens.
                        while card.pins.get() < 2 {
                            sleep(Duration::from_millis(10)).await;
                        }
                        login.gone();
                        sleep(Duration::from_secs(3)).await;
                        assert_eq!(*mac.0.requests.borrow(), [(502, Request::Lock)]);
                    }
                })
                .await;
        }
    }

    /// A card that can't log in keeps the client from the login window for some seconds at most.
    #[tokio::test(start_paused = true)]
    async fn a_card_that_fails_leaves_the_login_window_to_the_client() {
        tokio::task::LocalSet::new()
            .run_until(async {
                let Ok(mut inner) = Rc::try_unwrap(mac().0) else { panic!() };
                let card = FakeCard::default();
                card.pins.set(2);
                inner.card = Some(Rc::new(card));
                inner.screen = RefCell::new(Screen::LoginWindow);
                let turns = Turns::new(Fake(Rc::new(inner)));
                let login = turns.log_in(&Turn::LoginWindow, &bob()).await.unwrap();
                let started = Instant::now();
                turns.logged_in(&login, &bob()).await;
                assert!(started.elapsed() < LOGIN_TIME + POLL * 2);
                assert_eq!(turns.turn(&bob()), Some(Turn::LoginWindow));
                assert_eq!(turns.turn(&alice()), Some(Turn::LoginBusy { name: bob().name }));
            })
            .await;
    }

    /// Bob's client is gone after his login, or comes back in time.
    #[tokio::test(start_paused = true)]
    async fn a_desktop_that_nobody_comes_back_for_is_locked() {
        for comes_back in [false, true] {
            tokio::task::LocalSet::new()
                .run_until(async {
                    let mac = mac();
                    let turns = Turns::new(mac.clone());
                    *mac.0.screen.borrow_mut() = Screen::LoginWindow;
                    let at_login = turns.passed(&Turn::LoginWindow, &bob());
                    *mac.0.screen.borrow_mut() = person(502, "bob");
                    drop(at_login);
                    sleep(Duration::from_secs(20)).await;
                    let _session = comes_back.then(|| turns.passed(&Turn::Own, &bob()));
                    sleep(CLAIM_TIME * 4).await;
                    let expected = if comes_back { vec![] } else { vec![(502, Request::Lock)] };
                    assert_eq!(*mac.0.requests.borrow(), expected);
                })
                .await;
        }
    }
}
