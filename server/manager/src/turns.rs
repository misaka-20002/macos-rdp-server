//! Who uses the Mac: the one place that knows it. One person at a time, as on Windows 10 and 11.
//!
//! [`Turns`] is told what happens ([`Event`]) and answers with what has to be done ([`Order`]). It calls nothing of
//! macOS and doesn't wait for anything, so every case can be tested anywhere.
//!
//! A desktop goes from [`State::Preparing`] over [`State::InUse`] to [`State::Closing`], and the next person's turn
//! starts only after that desktop is locked or off the screen.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use link::control::{Choice, FromAgent, FromService, Page, Prompt, Reason, Slow, ToAgent, ToService, Trouble};
use tokio::time::Instant;
use tracing::{error, info, warn};

/// How long a step towards the desktop may take.
const STEP_TIME: Duration = Duration::from_secs(45);
/// How long a person may take for their password at the login window.
const PASSWORD_TIME: Duration = Duration::from_secs(5 * 60);
/// An agent that is away this long isn't about to come by itself.
const START_AFTER: Duration = Duration::from_secs(6);
/// How long someone who can't be asked yet is waited for.
const ASKABLE_TIME: Duration = Duration::from_secs(20);
/// The agent counts to 30. Without an answer after this time it is a yes too.
const ANSWER_TIME: Duration = Duration::from_secs(35);
/// How long the client of someone who gives the Mac away may take to leave, which it does knowing why.
const LAST_WORDS: Duration = Duration::from_millis(500);
/// When an order to lock is repeated.
const LOCK_AGAIN: Duration = Duration::from_secs(4);
/// When the next person is told that it doesn't work.
const LOCK_TIME: Duration = Duration::from_secs(30);
/// A login that was started may still open a desktop for this long after its client left.
const STRAY_TIME: Duration = Duration::from_secs(20);
/// How long the screen may show something else before the session of the one who uses the Mac is over.
const AWAY_TIME: Duration = Duration::from_secs(2);
/// A lock screen that is shown from the beginning belongs to its person for this long.
const UNLOCK_TIME: Duration = Duration::from_secs(60);
const NO_RIGHT_TIME: Duration = Duration::from_secs(60);

/// How long macOS may take to find the card.
const CARD_TIME: Duration = Duration::from_secs(20);
/// From then until the field asks for the PIN instead of the password.
const FIELD_TIME: Duration = Duration::from_millis(1500);
/// How long the PIN may take to be typed and used.
const PIN_TIME: Duration = Duration::from_secs(9);
/// How long the card stays for a PIN that is on its way. Without the card, macOS would take the PIN for a wrong password.
const TYPE_TIME: Duration = Duration::from_secs(5);
/// How long the desktop may take to open after the card did its part. macOS's Platform SSO can hold it up for 15 seconds.
const OPEN_TIME: Duration = Duration::from_secs(20);
/// How long the card stays after that, for the keychain.
const KEYCHAIN_TIME: Duration = Duration::from_secs(5);
/// More tries would only be wrong passwords.
const PIN_TRIES: u8 = 2;

/// How long the agent may take to type the PIN into a prompt, which first has to ask for it.
const CONFIRM_TIME: Duration = Duration::from_secs(12);
/// How long the card stays open after a prompt was answered.
const CONFIRMED_TIME: Duration = Duration::from_secs(1);
/// How long the card stays out for a person who wants to type a password, which macOS doesn't ask for while it is in.
const REST_TIME: Duration = Duration::from_secs(60);
/// More of what a prompt says doesn't fit on the page. Chinese characters count twice.
const WHAT_LENGTH: usize = 200;

/// The agent at the login window runs as root.
pub const LOGIN_WINDOW: u32 = 0;

#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub uid: u32,
    /// The Mac account.
    pub account: String,
    /// The name that others see.
    pub name: String,
}

/// What the Mac's screen shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Screen {
    LoginWindow,
    Person(Person),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Service(FromService),
    /// The answer to [`FromService::Came`]: whose client it is, or the domain account if it may not log on.
    Knows { client: u32, person: Result<Person, String> },
    ServiceGone,
    Agent { uid: u32, message: FromAgent },
    AgentGone { uid: u32 },
    Screen(Screen),
    /// macOS found the card in the reader.
    CardRead,
    CardOpened,
    CardRefused,
    CardFailed,
    /// Time passes. Several times a second.
    Tick,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Order {
    Service(ToService),
    Agent { uid: u32, order: ToAgent },
    InsertCard(Person),
    /// The PIN is the card's.
    TypePin { uid: u32 },
    /// The same, into this prompt.
    Confirm { uid: u32, prompt: u32 },
    /// It stays in, but what its PIN opened is closed, and that PIN isn't good any more.
    CloseCard,
    TakeCardOut,
    StartAgent { uid: u32 },
    /// For a login that never got to its desktop, which macOS can't lock.
    EndSession { uid: u32 },
}

/// What can be looked up at once.
pub trait Facts {
    /// Whether the person has a card, and a desktop that it can bring back. A new login takes the password.
    fn has_card(&self, uid: u32) -> bool;
    /// Whether the desktop of that user has started.
    fn has_desktop(&self, uid: u32) -> bool;
    /// Whether the person can answer macOS with a yes when it asks for an administrator's password.
    fn may_confirm(&self, uid: u32) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Wants {
    /// The desktop, as soon as it can be had without asking.
    Desktop,
    /// To be told. `declined`: the other person said no.
    News { declined: bool },
    /// Nothing until the person chooses something on this page.
    Nothing,
}

struct Client {
    id: u32,
    /// Or the domain account, if it may not log on.
    person: Result<Person, String>,
    since: Instant,
    wants: Wants,
    /// For [`Wants::Nothing`].
    trouble: Option<Trouble>,
    /// The page that it shows, or None for a desktop.
    page: Option<Page>,
}

struct Agent {
    locked: bool,
    on_screen: bool,
    prompt: Option<Prompt>,
}

/// How far the answer to a prompt is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Confirm {
    /// The client sees the question.
    Asked,
    /// It was a yes. An earlier card may still have to go out.
    Allowed,
    Inserting,
    Read,
    Typed,
    /// It was a no.
    Denied,
    /// It is on the desktop, for the person.
    Left,
}

struct Confirming {
    prompt: Prompt,
    at: Confirm,
    since: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Card {
    Untried,
    Inserting,
    Read,
    /// The PIN was typed this many times.
    Typed(u8),
    Opened,
    /// It did what it could.
    Done,
}

/// Where the way to the desktop is held up.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Start,
    OthersAgent,
    OthersDesktop,
    LoginWindow,
    Card,
    TellPassword,
    Password,
    Agent,
}

struct Preparing {
    client: u32,
    step: Step,
    /// Since then it is at `step`.
    since: Instant,
    /// When something was last done about it.
    done: Option<Instant>,
    card: Card,
    card_since: Instant,
    /// The person knows that the password is needed.
    told: bool,
    /// The client sees the login window with this permit.
    login: Option<u32>,
    /// The desktop was in use, and may still be open.
    open: bool,
}

enum State {
    Free,
    Preparing(Preparing),
    InUse {
        client: u32,
        permit: u32,
        since: Instant,
        /// The desktop was open since then.
        opened: bool,
        /// The screen shows something else.
        away: Option<Instant>,
        /// The card stays in while the desktop is open: macOS asks for its PIN only in a prompt that finds it there.
        keeps_card: bool,
        confirming: Option<Confirming>,
    },
    Closing {
        uid: u32,
        since: Instant,
        /// The client that has to leave first, and how long that may take.
        farewell: Option<(u32, Instant)>,
        ordered: Option<Instant>,
        tries: u32,
    },
}

struct Asking {
    number: u32,
    by: u32,
    /// Who is asked.
    uid: u32,
    until: Instant,
}

pub struct Turns<F> {
    facts: F,
    now: Instant,
    screen: Option<Screen>,
    agents: HashMap<u32, Agent>,
    /// Clients that wait for [`Event::Knows`].
    unknown: HashSet<u32>,
    /// In the order in which they came.
    clients: Vec<Client>,
    state: State,
    asking: Option<Asking>,
    /// A login that nobody waits for any more may open a desktop until then: that of this user, or of anyone.
    stray: Option<(Option<u32>, Instant)>,
    /// Whose card is in the reader.
    card_in: Option<u32>,
    card_read: bool,
    /// Then it goes out, or is closed if it stays.
    card_out: Option<Instant>,
    /// Until then no card stays in.
    card_rests: Option<Instant>,
    /// A PIN is being typed until then.
    typing: Option<Instant>,
    last_number: u32,
    orders: Vec<Order>,
}

impl<F: Facts> Turns<F> {
    pub fn new(facts: F) -> Self {
        Self {
            facts,
            now: Instant::now(),
            screen: None,
            agents: HashMap::new(),
            unknown: HashSet::new(),
            clients: Vec::new(),
            state: State::Free,
            asking: None,
            stray: None,
            card_in: None,
            card_read: false,
            card_out: None,
            card_rests: None,
            typing: None,
            last_number: 0,
            orders: Vec::new(),
        }
    }

    pub fn handle(&mut self, now: Instant, event: Event) -> Vec<Order> {
        self.now = now;
        match event {
            Event::Service(message) => self.service_says(message),
            Event::Knows { client, person } => {
                // It may have left in the meantime.
                if self.unknown.remove(&client) {
                    self.came(client, person);
                }
            }
            Event::ServiceGone => {
                self.unknown.clear();
                for client in std::mem::take(&mut self.clients) {
                    self.left(&client);
                }
            }
            Event::Agent { uid, message } => self.agent_says(uid, message),
            Event::AgentGone { uid } => self.agent_gone(uid),
            Event::Screen(screen) => {
                if self.screen.as_ref() != Some(&screen) {
                    info!(?screen, "the screen changed");
                    self.screen = Some(screen);
                }
            }
            Event::CardRead => {
                self.card_read = true;
                self.card(|card| (card == Card::Inserting).then_some(Card::Read));
                self.confirm_goes(Confirm::Inserting, Confirm::Read);
            }
            Event::CardOpened => {
                self.typing = None;
                self.card(|card| (card != Card::Done).then_some(Card::Opened));
            }
            Event::CardRefused => {
                self.typing = None;
                self.card_refused();
                let confirming = match &self.state {
                    State::InUse { confirming, .. } => confirming.as_ref().map(|confirming| confirming.at),
                    _ => None,
                };
                if confirming != Some(Confirm::Typed) {
                    // The person typed it, who doesn't know the PIN.
                    self.rest_card();
                }
                self.confirm_goes(Confirm::Typed, Confirm::Left);
            }
            Event::CardFailed => {
                self.card(|_| Some(Card::Done));
                self.rest_card();
                self.confirm_goes(Confirm::Inserting, Confirm::Left);
            }
            Event::Tick => {}
        }
        self.go_on();
        std::mem::take(&mut self.orders)
    }

    // What happens.

    fn service_says(&mut self, message: FromService) {
        match message {
            FromService::Hello { .. } => {}
            // `Knows` follows.
            FromService::Came { client, .. } => drop(self.unknown.insert(client)),
            // Not about who uses the Mac.
            FromService::CantStart { .. } | FromService::Checked { .. } => {}
            FromService::Chose { client, choice } => self.chose(client, choice),
            FromService::NoPicture { client, permit } => {
                if matches!(self.state, State::InUse { client: now, permit: of, .. } if (now, of) == (client, permit)) {
                    warn!(client, "the desktop sends no picture");
                    self.fail(client, Trouble::NoPicture);
                }
            }
            FromService::Left { client } => self.remove(client),
        }
    }

    fn came(&mut self, id: u32, person: Result<Person, String>) {
        info!(client = id, account = person.as_ref().ok().map(|person| &person.account), "a client came");
        let same = |client: &Client| client.person.is_ok() && uid(client) == person.as_ref().ok().map(|person| person.uid);
        // The same person at another device goes on there.
        let before: Vec<u32> = self.clients.iter().filter(|client| same(client)).map(|client| client.id).collect();
        self.clients.push(Client {
            id,
            person,
            since: self.now,
            wants: Wants::Desktop,
            trouble: None,
            page: None,
        });
        for old in before {
            self.end(old, Reason::TakenOver);
            self.clients.retain(|client| client.id != old);
            if let Some(asking) = self.asking.as_mut().filter(|asking| asking.by == old) {
                asking.by = id;
            }
            match &mut self.state {
                State::Preparing(way) if way.client == old => {
                    way.client = id;
                    if way.login.is_some() {
                        self.show_login_window();
                    }
                }
                State::InUse { client, .. } if *client == old => self.open(id),
                _ => {}
            }
        }
    }

    fn chose(&mut self, id: u32, choice: Choice) {
        info!(client = id, ?choice, "chosen on the page");
        if choice == Choice::Cancel {
            self.end(id, Reason::Closed);
            return self.remove(id);
        }
        if choice == Choice::Ask {
            return self.ask(id);
        }
        if let Choice::Allow(prompt) | Choice::Myself(prompt) | Choice::Deny(prompt) = choice {
            return self.chose_for_prompt(id, prompt, choice);
        }
        if let State::Preparing(way) = &mut self.state {
            if way.client == id {
                way.told = true;
                return;
            }
        }
        if let Some(client) = self.clients.iter_mut().find(|client| client.id == id && client.person.is_ok()) {
            if !matches!(self.state, State::InUse { client, .. } if client == id) {
                client.wants = Wants::Desktop;
                client.trouble = None;
            }
        }
    }

    /// The client is gone.
    fn remove(&mut self, id: u32) {
        self.unknown.remove(&id);
        if let Some(at) = self.clients.iter().position(|client| client.id == id) {
            let client = self.clients.remove(at);
            self.left(&client);
        }
        if let State::Closing { farewell, .. } = &mut self.state {
            farewell.take_if(|(waits_for, _)| *waits_for == id);
        }
    }

    fn left(&mut self, client: &Client) {
        info!(client = client.id, "the client left");
        if self.asking.as_ref().is_some_and(|asking| asking.by == client.id) {
            self.stop_asking();
        }
        self.give_up(client.id, uid(client), None);
    }

    fn agent_says(&mut self, uid: u32, message: FromAgent) {
        match message {
            FromAgent::Hello { .. } | FromAgent::Checked { .. } => {}
            FromAgent::State { locked, on_screen } => {
                info!(uid, locked, on_screen, "the state of a desktop");
                let agent = self.agents.entry(uid).or_insert(Agent { locked, on_screen, prompt: None });
                (agent.locked, agent.on_screen) = (locked, on_screen);
            }
            FromAgent::Prompt(prompt) => {
                if let Some(agent) = self.agents.get_mut(&uid) {
                    agent.prompt = prompt.map(|mut prompt| {
                        prompt.what = readable(&prompt.what);
                        prompt
                    });
                }
            }
            FromAgent::CantConfirm { prompt } => {
                if self.confirming(uid).is_some_and(|confirming| confirming.prompt.number == prompt) {
                    self.typing = None;
                    self.confirm_goes(Confirm::Typed, Confirm::Left);
                }
            }
            FromAgent::Answer { ask, yes } => {
                if self.asking.as_ref().is_some_and(|asking| asking.number == ask && asking.uid == uid) {
                    self.answer(yes);
                }
            }
        }
    }

    fn agent_gone(&mut self, uid: u32) {
        info!(uid, "an agent is gone");
        self.agents.remove(&uid);
        match self.state {
            // launchd starts it again, and the client waits for it on its connection.
            State::InUse { client, .. } if self.uid_of(client) == Some(uid) => {
                self.prepare(client);
                if let State::Preparing(way) = &mut self.state {
                    way.open = true;
                }
            }
            State::Preparing(ref mut way) if uid == LOGIN_WINDOW => way.login = None,
            _ => {}
        }
        // It can't answer any more. The other person can ask again.
        self.asking.take_if(|asking| asking.uid == uid);
    }

    fn card(&mut self, change: impl FnOnce(Card) -> Option<Card>) {
        let State::Preparing(way) = &mut self.state else { return };
        let Some(card) = change(way.card) else { return };
        info!(before = ?way.card, now = ?card, "the login card");
        (way.card, way.card_since) = (card, self.now);
        if card == Card::Done {
            self.take_card_out();
        }
    }

    /// The next try needn't wait for this one any more, only for the field.
    fn card_refused(&mut self) {
        let State::Preparing(way) = &mut self.state else { return };
        if let Card::Typed(tries) = way.card {
            info!(tries, "macOS refused the PIN");
            way.card_since = self.now.checked_sub(PIN_TIME).unwrap_or(self.now);
        }
    }

    // Prompts of macOS for an administrator.

    fn confirming(&mut self, uid: u32) -> Option<&mut Confirming> {
        let State::InUse { client, .. } = self.state else { return None };
        if self.uid_of(client) != Some(uid) {
            return None;
        }
        let State::InUse { confirming, .. } = &mut self.state else { return None };
        confirming.as_mut()
    }

    fn confirm_goes(&mut self, from: Confirm, to: Confirm) {
        let State::InUse { confirming: Some(confirming), .. } = &mut self.state else { return };
        if confirming.at == from {
            info!(prompt = confirming.prompt.number, ?from, ?to, "the answer to a prompt of macOS");
            (confirming.at, confirming.since) = (to, self.now);
        }
    }

    fn chose_for_prompt(&mut self, id: u32, prompt: u32, choice: Choice) {
        let State::InUse { client, confirming: Some(confirming), .. } = &self.state else { return };
        // The person may have read about another one.
        if *client != id || confirming.prompt.number != prompt {
            return;
        }
        let at = confirming.at;
        match choice {
            Choice::Allow(_) => self.confirm_goes(Confirm::Asked, Confirm::Allowed),
            Choice::Myself(_) => {
                self.rest_card();
                self.confirm_goes(at, Confirm::Left);
            }
            _ if at == Confirm::Asked => {
                self.confirm_goes(at, Confirm::Denied);
                if let Some(uid) = self.uid_of(id) {
                    self.tell(uid, ToAgent::Dismiss { prompt });
                }
            }
            _ => {}
        }
    }

    /// What macOS asks on the open desktop of this user, and how the answer goes on.
    fn step_confirm(&mut self, uid: u32) {
        let agent = self.agents.get(&uid).filter(|agent| agent.on_screen && !agent.locked);
        let there = agent.and_then(|agent| agent.prompt.clone());
        let State::InUse { client, confirming, .. } = &mut self.state else { return };
        if confirming.as_ref().map(|confirming| confirming.prompt.number) != there.as_ref().map(|prompt| prompt.number) {
            let before = confirming.take();
            if let Some(prompt) = there {
                let may_confirm = self.facts.may_confirm(uid);
                info!(client, prompt = prompt.number, may_confirm, "macOS asks for an administrator's password");
                let at = if may_confirm { Confirm::Asked } else { Confirm::Left };
                *confirming = Some(Confirming { prompt, at, since: self.now });
            } else if before.is_some_and(|before| before.at == Confirm::Typed) {
                info!(client, "macOS has its answer");
                self.typing = None;
                self.card_out.get_or_insert(self.now + CONFIRMED_TIME);
            }
        }
        let State::InUse { confirming: Some(confirming), .. } = &self.state else { return };
        let (at, prompt, waited) = (confirming.at, confirming.prompt.number, self.now - confirming.since);
        match at {
            // The one who asks for the Mac is on the desktop too.
            Confirm::Asked if self.asking.as_ref().is_some_and(|asking| asking.uid == uid) => {
                self.confirm_goes(at, Confirm::Left);
            }
            Confirm::Allowed => match self.card_in {
                Some(now) if now == uid && self.card_read => self.type_into_prompt(uid, prompt, at),
                Some(now) if now == uid => self.confirm_goes(at, Confirm::Inserting),
                Some(_) => self.take_card_out(),
                None => {
                    let State::InUse { client, .. } = self.state else { return };
                    let Some(person) = self.person(client).cloned() else { return };
                    self.insert_card(person);
                    self.confirm_goes(at, Confirm::Inserting);
                }
            },
            Confirm::Inserting if waited > CARD_TIME => self.confirm_goes(at, Confirm::Left),
            Confirm::Read if waited >= FIELD_TIME => self.type_into_prompt(uid, prompt, at),
            Confirm::Typed if waited > CONFIRM_TIME => self.confirm_goes(at, Confirm::Left),
            _ => {}
        }
    }

    fn type_into_prompt(&mut self, uid: u32, prompt: u32, at: Confirm) {
        self.orders.push(Order::Confirm { uid, prompt });
        self.typing = Some(self.now + CONFIRM_TIME);
        self.confirm_goes(at, Confirm::Typed);
    }

    /// Whether the card in the reader still has something to do. A client that leaves doesn't take it along.
    fn needs_card(&self) -> bool {
        match &self.state {
            State::Preparing(_) => true,
            State::InUse { confirming: Some(Confirming { at, .. }), .. }
                if matches!(at, Confirm::Inserting | Confirm::Read | Confirm::Typed) =>
            {
                true
            }
            _ => self.stays().is_some() && self.stays() == self.card_in,
        }
    }

    /// Whose card stays in the reader now. It isn't there at the lock screen, which would ask for its PIN.
    fn stays(&self) -> Option<u32> {
        let State::InUse { client, keeps_card: true, confirming, .. } = &self.state else { return None };
        if confirming.as_ref().is_some_and(|confirming| confirming.at == Confirm::Left)
            || self.card_rests.is_some_and(|until| self.now < until)
        {
            return None;
        }
        self.uid_of(*client).filter(|uid| self.locked(*uid) == Some(false))
    }

    fn rest_card(&mut self) {
        if matches!(self.state, State::InUse { .. }) {
            self.card_rests = Some(self.now + REST_TIME);
        }
    }

    fn insert_card(&mut self, person: Person) {
        (self.card_in, self.card_read) = (Some(person.uid), false);
        self.orders.push(Order::InsertCard(person));
    }

    // Asking.

    /// The person who has the Mac's screen with an open desktop, if it isn't `except`.
    fn occupant(&self, except: Option<u32>) -> Option<Person> {
        if let State::InUse { client, since, opened, .. } = self.state {
            let person = self.person(client)?;
            let locked = self.locked(person.uid) == Some(true);
            let left = locked && (opened || self.now - since > UNLOCK_TIME);
            return (!left && Some(person.uid) != except).then(|| person.clone());
        }
        match &self.screen {
            Some(Screen::Person(person)) if Some(person.uid) != except => {
                (self.locked(person.uid) != Some(true)).then(|| person.clone())
            }
            _ => None,
        }
    }

    fn ask(&mut self, id: u32) {
        if self.asking.is_some() || !matches!(self.state, State::Free | State::InUse { .. }) {
            return;
        }
        let Some(name) = self.person(id).map(|person| person.name.clone()) else { return };
        let Some(other) = self.occupant(self.uid_of(id)) else {
            // They left meanwhile.
            return self.wants(id, Wants::Desktop);
        };
        if !self.agents.contains_key(&other.uid) {
            return self.fail(id, Trouble::CantAsk { name: other.name });
        }
        let number = self.number();
        info!(client = id, account = other.account, "asking the person who uses the Mac");
        self.asking = Some(Asking { number, by: id, uid: other.uid, until: self.now + ANSWER_TIME });
        self.wants(id, Wants::News { declined: false });
        self.tell(other.uid, ToAgent::Ask { ask: number, name });
    }

    fn stop_asking(&mut self) {
        if let Some(asking) = self.asking.take() {
            self.tell(asking.uid, ToAgent::StopAsking);
        }
    }

    fn answer(&mut self, yes: bool) {
        let Some(asking) = self.asking.take() else { return };
        info!(yes, "the answer of the person who uses the Mac");
        if !yes {
            return self.wants(asking.by, Wants::News { declined: true });
        }
        self.wants(asking.by, Wants::Desktop);
        self.take_from(asking.uid);
    }

    /// Ends the turn of this user, whose desktop is on the screen.
    fn take_from(&mut self, uid: u32) {
        let farewell = match self.state {
            State::InUse { client, .. } if self.uid_of(client) == Some(uid) => {
                self.end(client, Reason::TakenOver);
                self.clients.retain(|other| other.id != client);
                Some((client, self.now + LAST_WORDS))
            }
            _ => None,
        };
        self.close(uid, farewell);
    }

    // The way to a desktop, and back.

    fn prepare(&mut self, client: u32) {
        self.state = State::Preparing(Preparing {
            client,
            step: Step::Start,
            since: self.now,
            done: None,
            card: Card::Untried,
            card_since: self.now,
            told: false,
            login: None,
            open: false,
        });
    }

    fn close(&mut self, uid: u32, farewell: Option<(u32, Instant)>) {
        self.state = State::Closing { uid, since: self.now, farewell, ordered: None, tries: 0 };
    }

    /// The desktop isn't wanted any more by `client`, whose user this is. With `trouble` it is told why.
    fn give_up(&mut self, client: u32, uid: Option<u32>, trouble: Option<Trouble>) {
        match &self.state {
            State::Preparing(way) if way.client == client => {
                let (login, typed) = (way.login.is_some(), matches!(way.card, Card::Typed(_) | Card::Opened));
                let open = way.open;
                // What was typed may open a desktop in a moment.
                if login || typed {
                    self.stray = Some((uid.filter(|_| !login), self.now + STRAY_TIME));
                }
                self.stop_preparing();
                if let (Some(uid), true) = (uid, open) {
                    self.close(uid, None);
                }
            }
            State::InUse { client: now, .. } if *now == client => {
                self.state = State::Free;
                if let Some(uid) = uid {
                    self.close(uid, None);
                }
            }
            _ => {}
        }
        if let Some(client) = self.clients.iter_mut().find(|other| other.id == client) {
            client.wants = Wants::Nothing;
            client.trouble = trouble;
        }
    }

    fn stop_preparing(&mut self) {
        if matches!(&self.state, State::Preparing(way) if way.login.is_some()) {
            self.tell(LOGIN_WINDOW, ToAgent::Withdraw);
        }
        self.take_card_out();
        self.state = State::Free;
    }

    fn fail(&mut self, client: u32, trouble: Trouble) {
        warn!(client, ?trouble, "no desktop for this client");
        self.give_up(client, self.uid_of(client), Some(trouble));
    }

    /// Shows the desktop of its person to the client.
    fn open(&mut self, id: u32) {
        let Some(uid) = self.uid_of(id) else { return };
        let permit = self.number();
        self.tell(uid, ToAgent::Permit { permit });
        self.orders.push(Order::Service(ToService::Desktop { client: id, uid, permit }));
        self.shows_desktop(id);
        info!(client = id, uid, permit, "the desktop is in use");
        let keeps_card = self.facts.may_confirm(uid);
        self.state =
            State::InUse { client: id, permit, since: self.now, opened: false, away: None, keeps_card, confirming: None };
        if self.card_in.is_some() {
            self.card_out.get_or_insert(self.now + KEYCHAIN_TIME);
        }
    }

    fn show_login_window(&mut self) {
        let permit = self.number();
        let State::Preparing(way) = &mut self.state else { return };
        way.login = Some(permit);
        let client = way.client;
        info!(client, permit, "the client sees the login window");
        self.tell(LOGIN_WINDOW, ToAgent::Permit { permit });
        self.orders.push(Order::Service(ToService::Desktop { client, uid: LOGIN_WINDOW, permit }));
        self.shows_desktop(client);
    }

    /// Does what can be done now.
    fn go_on(&mut self) {
        match self.card_out {
            Some(at) if self.now < at => {}
            Some(_) if self.stays().is_some() && self.stays() == self.card_in => self.close_card(),
            None if self.needs_card() => {}
            _ => self.take_card_out(),
        }
        if let Some(asking) = &self.asking {
            let there = self.occupant(None).is_some_and(|person| person.uid == asking.uid);
            if !there {
                let by = asking.by;
                info!("nobody has to be asked any more");
                self.stop_asking();
                self.wants(by, Wants::Desktop);
            } else if self.now >= asking.until {
                self.answer(true);
            }
        }
        self.catch_stray();
        // Each round changes the state, or is the last one.
        for _ in 0..8 {
            if !self.step() {
                break;
            }
        }
        self.pages();
    }

    /// A desktop that opened after its client had left.
    fn catch_stray(&mut self) {
        let Some((who, until)) = self.stray else { return };
        if self.now >= until {
            self.stray = None;
        }
        let Some(Screen::Person(person)) = &self.screen else { return };
        let uid = person.uid;
        let locked = self.locked(uid) == Some(true);
        let theirs = match &self.state {
            State::Preparing(way) => self.uid_of(way.client) == Some(uid),
            State::InUse { .. } => true,
            State::Closing { uid: now, .. } => *now == uid,
            State::Free => false,
        };
        if theirs || locked || who.is_some_and(|who| who != uid) {
            return;
        }
        warn!(uid, "a desktop opened after its client had left: locking it");
        self.stray = None;
        // Somebody whose turn has started goes on after that.
        self.stop_preparing();
        self.close(uid, None);
    }

    /// True if the state changed.
    fn step(&mut self) -> bool {
        match &self.state {
            State::Free => self.step_free(),
            State::Preparing(_) => self.step_preparing(),
            State::InUse { .. } => self.step_in_use(),
            State::Closing { .. } => self.step_closing(),
        }
    }

    fn step_free(&mut self) -> bool {
        let next = self.clients.iter().find(|client| client.person.is_ok() && client.wants == Wants::Desktop);
        let Some(next) = next.map(|client| client.id) else { return false };
        self.prepare(next);
        true
    }

    fn step_in_use(&mut self) -> bool {
        let State::InUse { client, ref mut opened, ref mut away, .. } = self.state else { return false };
        let Some(uid) = self.clients.iter().find(|other| other.id == client).and_then(uid) else {
            self.state = State::Free;
            return true;
        };
        if matches!(&self.screen, Some(Screen::Person(person)) if person.uid == uid) {
            *away = None;
            *opened |= self.agents.get(&uid).is_some_and(|agent| agent.on_screen && !agent.locked);
        } else if self.now - *away.get_or_insert(self.now) >= AWAY_TIME {
            // Logged out, or "Login Window..." in the user menu.
            info!(client, "the desktop left the screen: its session is over");
            self.end(client, Reason::LoggedOff);
            self.clients.retain(|other| other.id != client);
            self.tell(uid, ToAgent::Withdraw);
            self.state = State::Free;
            return true;
        }
        self.step_confirm(uid);
        if self.card_in.is_none() && self.stays() == Some(uid) {
            if let Some(person) = self.person(client).cloned() {
                self.insert_card(person);
            }
        }
        // Somebody wants the Mac, and nobody has to be asked.
        let waits = |other: &&Client| other.id != client && other.person.is_ok() && other.wants == Wants::Desktop;
        if !self.clients.iter().any(|other| waits(&other)) {
            return false;
        }
        if self.occupant(None).is_none() {
            info!("the desktop is locked: the next person gets the Mac");
            self.stop_asking();
            self.take_from(uid);
            return true;
        }
        for other in self.clients.iter_mut().filter(|other| waits(&&**other)) {
            other.wants = Wants::News { declined: false };
        }
        false
    }

    fn step_closing(&mut self) -> bool {
        let State::Closing { uid, since, ref mut farewell, ordered, tries } = self.state else { return false };
        farewell.take_if(|(_, until)| self.now >= *until);
        if farewell.is_some() {
            return false;
        }
        let there = self.shows(uid);
        let (runs, locked) = (self.agents.contains_key(&uid), self.locked(uid) == Some(true));
        let next: Vec<u32> = self
            .clients
            .iter()
            .filter(|client| client.wants == Wants::Desktop && self::uid(client).is_some_and(|other| other != uid))
            .map(|client| client.id)
            .collect();
        if ordered.is_some() && (!there || locked && next.is_empty()) || !there && !runs {
            info!(uid, "the desktop is locked");
            self.state = State::Free;
            return true;
        }
        if self.now - since > LOCK_TIME && !next.is_empty() {
            for client in next {
                self.fail(client, Trouble::CantLock);
            }
            return true;
        }
        // Its own person may always come back to a desktop that doesn't go away.
        let back = self.clients.iter().any(|client| client.wants == Wants::Desktop && self::uid(client) == Some(uid));
        if there && runs && back && next.is_empty() && self.now - since > LOCK_AGAIN {
            warn!(uid, "the desktop doesn't lock, and its person is back");
            self.state = State::Free;
            return true;
        }
        if ordered.is_some_and(|at| self.now - at < LOCK_AGAIN) {
            return false;
        }
        if tries == 2 {
            error!(uid, "THE DESKTOP MAY BE OPEN: it isn't locked yet");
        }
        match runs {
            true => {
                self.tell(uid, ToAgent::Withdraw);
                // The login window also hides a desktop that doesn't lock.
                if there && (!next.is_empty() || tries > 0) {
                    self.tell(uid, ToAgent::ShowLoginWindow);
                } else if there && !locked {
                    self.tell(uid, ToAgent::Lock);
                }
            }
            false if self.now - since < START_AFTER => return false,
            false if self.facts.has_desktop(uid) => self.orders.push(Order::StartAgent { uid }),
            false => self.orders.push(Order::EndSession { uid }),
        }
        if let State::Closing { ordered, tries, .. } = &mut self.state {
            *ordered = Some(self.now);
            *tries += 1;
        }
        true
    }

    fn step_preparing(&mut self) -> bool {
        let State::Preparing(way) = &self.state else { return false };
        let (id, login, card, told) = (way.client, way.login, way.card, way.told);
        let Some(person) = self.person(id).cloned() else {
            self.stop_preparing();
            return true;
        };
        let uid = person.uid;
        let step = match self.screen.clone() {
            None => Step::Start,
            Some(Screen::Person(other)) if other.uid != uid => {
                if login.is_some() {
                    self.fail(id, Trouble::WrongAccount);
                    self.stray = Some((Some(other.uid), self.now + STRAY_TIME));
                    self.close(other.uid, None);
                    return true;
                }
                match self.locked(other.uid) {
                    None => {
                        let waited = self.waited(Step::OthersAgent);
                        if waited > ASKABLE_TIME {
                            self.fail(id, Trouble::CantAsk { name: other.name });
                            return true;
                        }
                        if waited > START_AFTER && self.once() {
                            self.orders.push(Order::StartAgent { uid: other.uid });
                        }
                        Step::OthersAgent
                    }
                    Some(true) => {
                        self.waited(Step::OthersDesktop);
                        if self.again(LOCK_AGAIN) {
                            info!(account = other.account, "the desktop on the screen is locked: to the login window");
                            self.tell(other.uid, ToAgent::ShowLoginWindow);
                        }
                        Step::OthersDesktop
                    }
                    Some(false) => {
                        // Somebody is at the Mac itself.
                        self.wants(id, Wants::News { declined: false });
                        self.stop_preparing();
                        return false;
                    }
                }
            }
            Some(Screen::LoginWindow) if !self.agents.contains_key(&LOGIN_WINDOW) => Step::LoginWindow,
            Some(Screen::LoginWindow) if login.is_some() => Step::Password,
            Some(Screen::LoginWindow) => match self.use_card(&person, LOGIN_WINDOW, card) {
                true => Step::Card,
                false if !told => Step::TellPassword,
                false => {
                    self.take_card_out();
                    self.show_login_window();
                    Step::Password
                }
            },
            Some(Screen::Person(_)) => match self.locked(uid) {
                Some(locked) => {
                    if locked && self.use_card(&person, uid, card) {
                        Step::Card
                    } else {
                        if login.is_some() {
                            self.tell(LOGIN_WINDOW, ToAgent::Withdraw);
                        }
                        self.open(id);
                        return true;
                    }
                }
                // Their login may have come to a question of macOS, which the login window still shows.
                None if login.is_some() && !self.facts.has_desktop(uid) => Step::Password,
                None => {
                    if self.waited(Step::Agent) > START_AFTER && self.once() {
                        if login.is_none() && self.agents.contains_key(&LOGIN_WINDOW) && !self.facts.has_desktop(uid) {
                            self.show_login_window();
                        } else {
                            self.orders.push(Order::StartAgent { uid });
                        }
                    }
                    Step::Agent
                }
            },
        };
        let limit = if matches!(step, Step::TellPassword | Step::Password) { PASSWORD_TIME } else { STEP_TIME };
        if self.waited(step) > limit {
            self.fail(id, Trouble::TooLong(match step {
                Step::Start | Step::OthersAgent | Step::OthersDesktop => Slow::Screen,
                Step::LoginWindow | Step::Card => Slow::LoginWindow,
                Step::TellPassword | Step::Password => Slow::Password,
                Step::Agent => Slow::Agent,
            }));
            return true;
        }
        false
    }

    /// How long the way has been held up at `step`.
    fn waited(&mut self, step: Step) -> Duration {
        let State::Preparing(way) = &mut self.state else { return Duration::ZERO };
        if way.step != step {
            info!(client = way.client, ?step, "on the way to the desktop");
            (way.step, way.since, way.done) = (step, self.now, None);
        }
        self.now - way.since
    }

    /// True once for each step.
    fn once(&mut self) -> bool {
        self.again(Duration::MAX)
    }

    /// True, and then only after that time again.
    fn again(&mut self, time: Duration) -> bool {
        let State::Preparing(way) = &mut self.state else { return false };
        let due = way.done.is_none_or(|at| self.now - at >= time);
        if due {
            way.done = Some(self.now);
        }
        due
    }

    /// Opens the screen that the agent `uid` types at with the person's card. False if that isn't possible, or wasn't.
    fn use_card(&mut self, person: &Person, at: u32, card: Card) -> bool {
        let State::Preparing(way) = &self.state else { return false };
        let waited = self.now - way.card_since;
        let next = match card {
            Card::Untried if self.facts.has_card(person.uid) => {
                self.take_card_out();
                if self.card_in.is_some() {
                    // It has to stay a moment for the client before.
                    return true;
                }
                self.insert_card(person.clone());
                Card::Inserting
            }
            Card::Untried => Card::Done,
            Card::Inserting if waited > CARD_TIME => Card::Done,
            Card::Read if waited >= FIELD_TIME => {
                self.orders.push(Order::TypePin { uid: at });
                self.typing = Some(self.now + TYPE_TIME);
                Card::Typed(1)
            }
            Card::Typed(tries) if waited >= PIN_TIME + FIELD_TIME => {
                if tries >= PIN_TRIES {
                    Card::Done
                } else {
                    self.orders.push(Order::TypePin { uid: at });
                    self.typing = Some(self.now + TYPE_TIME);
                    Card::Typed(tries + 1)
                }
            }
            Card::Opened if waited > OPEN_TIME => Card::Done,
            same => same,
        };
        if next != card {
            info!(before = ?card, now = ?next, "the login card");
            if next == Card::Done {
                self.take_card_out();
            }
            if let State::Preparing(way) = &mut self.state {
                (way.card, way.card_since) = (next, self.now);
            }
        }
        next != Card::Done
    }

    // Pages.

    /// Each client sees what is true now.
    fn pages(&mut self) {
        let late = |client: &&Client| client.person.is_err() && self.now - client.since > NO_RIGHT_TIME;
        for id in self.clients.iter().filter(late).map(|client| client.id).collect::<Vec<_>>() {
            self.end(id, Reason::NoRight);
            self.clients.retain(|client| client.id != id);
        }
        for at in 0..self.clients.len() {
            let Some(page) = self.page(&self.clients[at]) else {
                self.uncover(at);
                continue;
            };
            let client = &mut self.clients[at];
            if client.page.as_ref() != Some(&page) {
                info!(client = client.id, ?page, "the client sees a page");
                client.page = Some(page.clone());
                self.orders.push(Order::Service(ToService::Page { client: client.id, page }));
            }
        }
    }

    /// The desktop comes back from behind a page.
    fn uncover(&mut self, at: usize) {
        let State::InUse { client, permit, .. } = self.state else { return };
        let covered = &mut self.clients[at];
        if let (Some(uid), true) = (uid(covered), covered.id == client && covered.page.take().is_some()) {
            info!(client, uid, "the client sees the desktop again");
            self.orders.push(Order::Service(ToService::Desktop { client, uid, permit }));
        }
    }

    /// None while it shows a desktop or the login window.
    fn page(&self, client: &Client) -> Option<Page> {
        let uid = match &client.person {
            Ok(person) => person.uid,
            Err(user) => return Some(Page::NoRight { user: user.clone() }),
        };
        if let Some(trouble) = &client.trouble {
            return Some(Page::Failed(trouble.clone()));
        }
        if let Some(asking) = self.asking.as_ref().filter(|asking| asking.by == client.id) {
            let name = self.name_of(asking.uid);
            return Some(Page::Asking { name });
        }
        let declined = client.wants == Wants::News { declined: true };
        let news = client.wants != Wants::Desktop;
        Some(match &self.state {
            State::Preparing(way) if way.client == client.id => match (way.login, way.step) {
                (Some(_), _) => return None,
                (None, Step::TellPassword) => Page::Password,
                _ => Page::Opening,
            },
            State::InUse { client: now, confirming, .. } if *now == client.id => {
                let Confirming { prompt, at, .. } = confirming.as_ref()?;
                match at {
                    Confirm::Asked => Page::Confirm { prompt: prompt.number, what: prompt.what.clone() },
                    Confirm::Denied | Confirm::Left => return None,
                    _ => Page::Confirming { prompt: prompt.number },
                }
            }
            State::InUse { .. } if self.occupant(Some(uid)).is_none() => Page::Available,
            State::InUse { client: now, .. } => {
                Page::InUse { name: self.person(*now).map(|person| person.name.clone()).unwrap_or_default(), declined }
            }
            State::Preparing(way) => {
                Page::Busy { name: self.person(way.client).map(|person| person.name.clone()).unwrap_or_default() }
            }
            State::Closing { .. } => Page::Switching,
            State::Free => match self.occupant(Some(uid)) {
                Some(other) => Page::InUse { name: other.name, declined },
                None if news => Page::Available,
                None => Page::Opening,
            },
        })
    }

    // Small things.

    fn person(&self, client: u32) -> Option<&Person> {
        self.clients.iter().find(|other| other.id == client)?.person.as_ref().ok()
    }

    fn uid_of(&self, client: u32) -> Option<u32> {
        self.person(client).map(|person| person.uid)
    }

    fn name_of(&self, uid: u32) -> String {
        let clients = self.clients.iter().filter_map(|client| client.person.as_ref().ok());
        let screen = self.screen.iter().filter_map(|screen| match screen {
            Screen::Person(person) => Some(person),
            Screen::LoginWindow => None,
        });
        clients.chain(screen).find(|person| person.uid == uid).map(|person| person.name.clone()).unwrap_or_default()
    }

    /// None if it isn't known. An agent that doesn't know yet that its desktop is on the screen tells of the time before.
    fn locked(&self, uid: u32) -> Option<bool> {
        self.agents.get(&uid).filter(|agent| agent.on_screen).map(|agent| agent.locked)
    }

    fn shows(&self, uid: u32) -> bool {
        matches!(&self.screen, Some(Screen::Person(person)) if person.uid == uid)
    }

    fn wants(&mut self, client: u32, wants: Wants) {
        if let Some(client) = self.clients.iter_mut().find(|other| other.id == client) {
            client.wants = wants;
            client.trouble = None;
        }
    }

    fn shows_desktop(&mut self, client: u32) {
        if let Some(client) = self.clients.iter_mut().find(|other| other.id == client) {
            client.page = None;
        }
    }

    fn number(&mut self) -> u32 {
        self.last_number += 1;
        self.last_number
    }

    fn tell(&mut self, uid: u32, order: ToAgent) {
        self.orders.push(Order::Agent { uid, order });
    }

    fn end(&mut self, client: u32, reason: Reason) {
        info!(client, ?reason, "ending the connection");
        self.orders.push(Order::Service(ToService::End { client, reason }));
    }

    fn close_card(&mut self) {
        self.card_out = self.typing.filter(|until| self.now < *until);
        if self.card_out.is_none() {
            self.orders.push(Order::CloseCard);
        }
    }

    fn take_card_out(&mut self) {
        if let (Some(_), Some(until)) = (self.card_in, self.typing.filter(|until| self.now < *until)) {
            self.card_out = Some(until);
            return;
        }
        self.card_out = None;
        if self.card_in.take().is_some() {
            self.orders.push(Order::TakeCardOut);
        }
    }
}

/// What a prompt says comes from any program on the Mac.
fn readable(what: &str) -> String {
    let clean = what.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !c.is_control());
    let mut short = String::new();
    let mut length = 0;
    for c in clean {
        length += if c.is_ascii() { 1 } else { 2 };
        if length > WHAT_LENGTH {
            short.push('…');
            break;
        }
        short.push(c);
    }
    short
}

fn uid(client: &Client) -> Option<u32> {
    client.person.as_ref().ok().map(|person| person.uid)
}

#[cfg(test)]
mod tests;
