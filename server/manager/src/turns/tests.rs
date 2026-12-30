//! A Mac that does what it is told after a while, as the real one does, and forgets nothing about who saw what.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;

use super::*;

const ANN: u32 = 501;
const BOB: u32 = 502;
const STEP: Duration = Duration::from_millis(100);

fn person(uid: u32) -> Person {
    let name = if uid == ANN { "Ann" } else { "Bob" };
    Person { uid, account: name.to_lowercase(), name: name.into() }
}

#[derive(Default)]
struct Known {
    cards: HashSet<u32>,
    desktops: HashSet<u32>,
    administrators: HashSet<u32>,
}

impl Facts for Rc<RefCell<Known>> {
    fn has_card(&self, uid: u32) -> bool {
        let known = self.borrow();
        known.cards.contains(&uid) && known.desktops.contains(&uid)
    }
    fn has_desktop(&self, uid: u32) -> bool {
        self.borrow().desktops.contains(&uid)
    }
    fn may_confirm(&self, uid: u32) -> bool {
        self.has_card(uid) && self.borrow().administrators.contains(&uid)
    }
}

/// What a client shows.
#[derive(Clone, Debug, PartialEq)]
enum Shows {
    Nothing,
    Page(Page),
    Desktop { uid: u32, permit: u32 },
}

#[derive(Clone, Debug)]
enum Later {
    Says(Event),
    ToLoginWindow(u32),
    LogIn(u32),
    Locked(u32, bool),
    AgentStarts(u32),
    Prompt(Option<u32>),
}

struct Mac {
    turns: Turns<Rc<RefCell<Known>>>,
    known: Rc<RefCell<Known>>,
    now: Instant,
    later: Vec<(Instant, Later)>,
    /// The person on the screen; None for the login window.
    screen: Option<u32>,
    /// Whether the desktops are locked.
    locked: BTreeMap<u32, bool>,
    /// The agents that run, and their permits.
    agents: BTreeMap<u32, Option<u32>>,
    card: Option<u32>,
    /// The PIN is on its way.
    typing: bool,
    clients: BTreeMap<u32, (u32, Shows)>,
    ended: Vec<(u32, Reason)>,
    /// What a person answers. None is silence.
    answer: Option<bool>,
    /// The number of what macOS asks on the screen.
    prompt: Option<u32>,
    /// How many PINs macOS refuses.
    refuses: u32,
    locks: bool,
    /// Whether the login window can be shown.
    moves: bool,
    log: Vec<Order>,
}

impl Mac {
    /// The login window, and Ann and Bob with desktops behind it.
    fn new() -> Self {
        let both = HashSet::from([ANN, BOB]);
        let known = Rc::new(RefCell::new(Known { cards: both.clone(), desktops: both, administrators: HashSet::from([ANN]) }));
        let mut mac = Self {
            turns: Turns::new(Rc::clone(&known)),
            known,
            now: Instant::now(),
            later: Vec::new(),
            screen: None,
            locked: BTreeMap::from([(ANN, true), (BOB, true)]),
            agents: BTreeMap::new(),
            card: None,
            typing: false,
            clients: BTreeMap::new(),
            ended: Vec::new(),
            answer: Some(true),
            prompt: None,
            refuses: 0,
            locks: true,
            moves: true,
            log: Vec::new(),
        };
        mac.says(Event::Screen(Screen::LoginWindow));
        for uid in [LOGIN_WINDOW, ANN, BOB] {
            mac.happens(Later::AgentStarts(uid));
        }
        mac
    }

    fn after(&mut self, millis: u64, what: Later) {
        self.later.push((self.now + Duration::from_millis(millis), what));
    }

    fn state_of(&mut self, uid: u32) {
        if !self.agents.contains_key(&uid) {
            return;
        }
        let on_screen = self.screen == Some(uid) || uid == LOGIN_WINDOW;
        let locked = uid == LOGIN_WINDOW || self.locked[&uid];
        self.says(Event::Agent { uid, message: FromAgent::State { locked, on_screen } });
    }

    fn happens(&mut self, what: Later) {
        match what {
            Later::Says(Event::Agent { uid, .. }) if !self.agents.contains_key(&uid) => {}
            Later::Says(event) => self.says(event),
            Later::Prompt(number) => {
                self.prompt = number;
                let prompt = number.map(|number| Prompt { number, what: format!("Prompt\n{number}") });
                let uid = self.screen.expect("a desktop");
                self.says(Event::Agent { uid, message: FromAgent::Prompt(prompt) });
            }
            Later::ToLoginWindow(uid) if self.moves && self.screen == Some(uid) => {
                self.screen = None;
                self.locked.insert(uid, true);
                self.says(Event::Screen(Screen::LoginWindow));
                self.state_of(uid);
                self.after(500, Later::AgentStarts(LOGIN_WINDOW));
            }
            Later::ToLoginWindow(_) => {}
            Later::LogIn(uid) => {
                if self.screen.is_none() {
                    self.screen = Some(uid);
                    self.known.borrow_mut().desktops.insert(uid);
                    self.agents.remove(&LOGIN_WINDOW);
                    self.locked.insert(uid, false);
                    self.says(Event::Screen(Screen::Person(person(uid))));
                    self.says(Event::AgentGone { uid: LOGIN_WINDOW });
                    if self.agents.contains_key(&uid) {
                        self.after(200, Later::AgentStarts(uid));
                    } else {
                        self.after(3000, Later::AgentStarts(uid));
                    }
                }
            }
            Later::Locked(uid, locked) if self.screen == Some(uid) => {
                self.locked.insert(uid, locked);
                self.state_of(uid);
            }
            Later::Locked(..) => {}
            Later::AgentStarts(LOGIN_WINDOW) if self.screen.is_some() => {}
            Later::AgentStarts(uid) => {
                self.agents.entry(uid).or_insert(None);
                self.state_of(uid);
            }
        }
    }

    fn says(&mut self, event: Event) {
        self.typing &= !matches!(event, Event::CardOpened | Event::CardRefused);
        for order in self.turns.handle(self.now, event) {
            self.does(order);
        }
        self.nobody_sees_others();
    }

    fn does(&mut self, order: Order) {
        self.log.push(order.clone());
        match order {
            Order::Service(ToService::Check { .. }) => {}
            Order::Service(ToService::Page { client, page }) => self.shows(client, Shows::Page(page)),
            Order::Service(ToService::Desktop { client, uid, permit }) => {
                self.shows(client, Shows::Desktop { uid, permit });
            }
            Order::Service(ToService::End { client, reason }) => {
                if self.clients.remove(&client).is_some() {
                    self.ended.push((client, reason));
                    self.after(50, Later::Says(Event::Service(FromService::Left { client })));
                }
            }
            Order::Agent { uid, order } => self.agent_does(uid, order),
            Order::InsertCard(person) => {
                assert_eq!(self.card, None, "two cards");
                self.card = Some(person.uid);
                self.after(2000, Later::Says(Event::CardRead));
            }
            Order::TypePin { uid } => {
                let card = self.card.expect("a card");
                self.typing = true;
                assert!(uid == LOGIN_WINDOW && self.screen.is_none() || uid == card && self.locked[&uid]);
                if self.refuses > 0 {
                    self.refuses -= 1;
                    return self.after(1000, Later::Says(Event::CardRefused));
                }
                self.after(1000, Later::Says(Event::CardOpened));
                self.after(1500, if uid == LOGIN_WINDOW { Later::LogIn(card) } else { Later::Locked(card, false) });
            }
            Order::Confirm { uid, prompt } => {
                assert_eq!((self.card, self.screen, self.locked[&uid]), (Some(uid), Some(uid), false));
                assert_eq!(self.prompt, Some(prompt));
                self.typing = true;
                if self.refuses > 0 {
                    self.refuses -= 1;
                    return self.after(1000, Later::Says(Event::CardRefused));
                }
                self.after(1000, Later::Says(Event::CardOpened));
                self.after(1500, Later::Prompt(None));
            }
            Order::CloseCard => assert!(!self.typing && self.card.is_some(), "the PIN is still needed"),
            Order::TakeCardOut => {
                assert!(!self.typing, "macOS takes the PIN for a password");
                assert!(self.card.take().is_some(), "no card");
            }
            Order::StartAgent { uid } => self.after(1000, Later::AgentStarts(uid)),
            Order::EndSession { uid } => {
                self.known.borrow_mut().desktops.remove(&uid);
                self.after(1000, Later::ToLoginWindow(uid));
            }
        }
    }

    fn agent_does(&mut self, uid: u32, order: ToAgent) {
        let Some(permit) = self.agents.get_mut(&uid) else { return };
        match order {
            ToAgent::Check { .. } => {}
            ToAgent::Permit { permit: new } => {
                assert_eq!(self.screen.unwrap_or(LOGIN_WINDOW), uid, "a permit for a desktop that isn't on the screen");
                *permit = Some(new);
            }
            ToAgent::Withdraw => *permit = None,
            ToAgent::Lock => {
                *permit = None;
                if self.locks {
                    self.after(100, Later::Locked(uid, true));
                }
            }
            ToAgent::ShowLoginWindow => {
                *permit = None;
                self.after(1000, Later::ToLoginWindow(uid));
            }
            ToAgent::Ask { ask, .. } => {
                if let Some(yes) = self.answer {
                    self.after(3000, Later::Says(Event::Agent { uid, message: FromAgent::Answer { ask, yes } }));
                }
            }
            ToAgent::Dismiss { prompt } => {
                assert_eq!(self.prompt, Some(prompt));
                self.after(300, Later::Prompt(None));
            }
            ToAgent::StopAsking | ToAgent::TypePin { .. } | ToAgent::Confirm { .. } => {}
        }
    }

    fn shows(&mut self, client: u32, shows: Shows) {
        self.clients.get_mut(&client).expect("a client").1 = shows;
    }

    fn nobody_sees_others(&self) {
        for (id, (own, shows)) in &self.clients {
            if let Shows::Desktop { uid, permit } = shows {
                assert!(uid == own || *uid == LOGIN_WINDOW, "client {id} of {own} sees the desktop of {uid}");
                let live = self.agents.get(uid).is_some_and(|given| *given == Some(*permit));
                assert!(!live || self.screen.is_none_or(|on| on == *own) || *uid == LOGIN_WINDOW);
            }
        }
        let sending = self.agents.values().filter(|permit| permit.is_some()).count();
        assert!(sending <= 1, "two desktops are sent");
    }

    fn runs(&mut self, seconds: f32) {
        let end = self.now + Duration::from_secs_f32(seconds);
        while self.now < end {
            self.now += STEP;
            while let Some(at) = self.later.iter().position(|(at, _)| *at <= self.now) {
                let what = self.later.remove(at).1;
                self.happens(what);
            }
            self.says(Event::Tick);
        }
    }

    fn comes(&mut self, client: u32, uid: u32) {
        self.clients.insert(client, (uid, Shows::Nothing));
        self.logs_on(client);
        self.says(Event::Knows { client, person: Ok(person(uid)) });
    }

    fn logs_on(&mut self, client: u32) {
        self.says(Event::Service(FromService::Came { client, name: vec![], realm: String::new() }));
    }

    fn leaves(&mut self, client: u32) {
        self.clients.remove(&client);
        self.says(Event::Service(FromService::Left { client }));
    }

    fn chooses(&mut self, client: u32, choice: Choice) {
        self.says(Event::Service(FromService::Chose { client, choice }));
    }

    fn sees(&self, client: u32) -> Shows {
        self.clients.get(&client).map_or(Shows::Nothing, |client| client.1.clone())
    }

    /// The desktop that the client sees and gets pictures of.
    fn desktop(&self, client: u32) -> Option<u32> {
        match self.sees(client) {
            Shows::Desktop { uid, permit } if self.agents.get(&uid) == Some(&Some(permit)) => Some(uid),
            _ => None,
        }
    }

    fn page(&self, client: u32) -> Page {
        match self.sees(client) {
            Shows::Page(page) => page,
            other => panic!("client {client} sees {other:?}"),
        }
    }

    fn open_without_client(&self) -> bool {
        self.screen.is_some_and(|uid| !self.locked[&uid] && !self.clients.keys().any(|c| self.desktop(*c) == Some(uid)))
    }
}

#[test]
fn a_ticket_opens_the_own_desktop() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    assert_eq!(mac.page(1), Page::Opening);
    mac.runs(8.0);
    assert_eq!(mac.desktop(1), Some(ANN));
    // The card of an administrator stays in, and goes with the client.
    mac.runs(6.0);
    assert_eq!((mac.card, mac.log.last()), (Some(ANN), Some(&Order::CloseCard)));
    mac.leaves(1);
    mac.runs(1.0);
    assert!(mac.locked[&ANN] && mac.screen == Some(ANN) && mac.card.is_none());
    // Back at the same desktop, unlocked by the card.
    mac.comes(2, ANN);
    mac.runs(8.0);
    assert_eq!((mac.desktop(2), mac.locked[&ANN]), (Some(ANN), false));
}

#[test]
fn two_people_change_ten_times() {
    let mut mac = Mac::new();
    mac.comes(0, ANN);
    mac.runs(15.0);
    for client in 1..=10 {
        let (uid, other) = if client % 2 == 0 { (ANN, "Bob") } else { (BOB, "Ann") };
        mac.comes(client, uid);
        assert_eq!(mac.page(client), Page::InUse { name: other.into(), declined: false });
        // Nobody is asked before that.
        mac.runs(20.0);
        assert!(mac.desktop(client - 1).is_some());
        mac.chooses(client, Choice::Ask);
        assert_eq!(mac.page(client), Page::Asking { name: other.into() });
        mac.runs(20.0);
        assert_eq!(mac.ended.pop(), Some((client - 1, Reason::TakenOver)));
        assert_eq!(mac.desktop(client), Some(uid));
    }
    assert!(mac.ended.is_empty());
}

#[test]
fn the_reason_comes_before_the_screen_changes() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.comes(2, BOB);
    mac.chooses(2, Choice::Ask);
    mac.log.clear();
    mac.runs(10.0);
    let at = |order: Order| mac.log.iter().position(|did| *did == order).expect("this order");
    let end = at(Order::Service(ToService::End { client: 1, reason: Reason::TakenOver }));
    let away = at(Order::Agent { uid: ANN, order: ToAgent::ShowLoginWindow });
    let next = at(Order::InsertCard(person(BOB)));
    assert!(end < away && away < next);
}

#[test]
fn a_no_counts_and_silence_is_a_yes() {
    let mut mac = Mac::new();
    mac.answer = Some(false);
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.comes(2, BOB);
    mac.chooses(2, Choice::Ask);
    mac.runs(10.0);
    assert_eq!(mac.page(2), Page::InUse { name: "Ann".into(), declined: true });
    assert_eq!(mac.desktop(1), Some(ANN));
    mac.answer = None;
    mac.chooses(2, Choice::Ask);
    mac.runs(30.0);
    assert_eq!(mac.desktop(1), Some(ANN));
    mac.runs(20.0);
    assert_eq!(mac.desktop(2), Some(BOB));
}

#[test]
fn a_question_ends_when_the_other_person_leaves_or_the_asker_does() {
    let mut mac = Mac::new();
    mac.answer = None;
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.comes(2, BOB);
    mac.chooses(2, Choice::Ask);
    mac.runs(2.0);
    mac.leaves(1);
    mac.runs(12.0);
    assert_eq!(mac.desktop(2), Some(BOB));
    mac.comes(3, ANN);
    mac.chooses(3, Choice::Ask);
    mac.log.clear();
    mac.chooses(3, Choice::Cancel);
    assert!(mac.log.contains(&Order::Agent { uid: BOB, order: ToAgent::StopAsking }));
    mac.runs(60.0);
    assert_eq!(mac.desktop(2), Some(BOB));
}

#[test]
fn who_waits_is_told_when_the_mac_is_free_and_doesn_t_take_it() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.comes(2, BOB);
    mac.runs(300.0);
    mac.leaves(1);
    mac.runs(5.0);
    assert_eq!(mac.page(2), Page::Available);
    assert_eq!(mac.screen, Some(ANN));
    mac.chooses(2, Choice::Open);
    mac.runs(12.0);
    assert_eq!(mac.desktop(2), Some(BOB));
}

#[test]
fn nobody_is_asked_for_a_locked_desktop() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(15.0);
    // Ann locks it herself, and stays connected.
    mac.happens(Later::Locked(ANN, true));
    mac.comes(2, BOB);
    mac.runs(12.0);
    assert_eq!(mac.desktop(2), Some(BOB));
    assert_eq!(mac.ended, [(1, Reason::TakenOver)]);
}

#[test]
fn a_new_login_takes_the_password_after_a_page_that_says_so() {
    let mut mac = Mac::new();
    mac.known.borrow_mut().desktops.remove(&BOB);
    mac.agents.remove(&BOB);
    mac.comes(1, BOB);
    mac.runs(1.0);
    assert_eq!(mac.page(1), Page::Password);
    mac.chooses(1, Choice::Open);
    assert_eq!(mac.desktop(1), Some(LOGIN_WINDOW));
    mac.runs(60.0);
    mac.happens(Later::LogIn(BOB));
    assert_eq!(mac.page(1), Page::Opening);
    mac.runs(5.0);
    assert_eq!(mac.desktop(1), Some(BOB));
}

#[test]
fn the_login_window_opens_no_other_account_for_a_client() {
    let mut mac = Mac::new();
    mac.known.borrow_mut().cards.clear();
    mac.comes(1, BOB);
    mac.chooses(1, Choice::Open);
    mac.runs(1.0);
    assert_eq!(mac.desktop(1), Some(LOGIN_WINDOW));
    mac.happens(Later::LogIn(ANN));
    assert_eq!(mac.page(1), Page::Failed(Trouble::WrongAccount));
    mac.runs(2.0);
    assert!(mac.locked[&ANN]);
}

/// As mstsc does when its window was still open: it connects by itself, leaves at once, and a new one comes.
#[test]
fn the_card_stays_while_the_pin_is_typed() {
    for millis in [100, 900, 3000] {
        let mut mac = Mac::new();
        mac.comes(1, ANN);
        mac.runs(15.0);
        mac.leaves(1);
        mac.runs(60.0);
        mac.log.clear();
        mac.comes(2, ANN);
        while !mac.log.iter().any(|order| matches!(order, Order::TypePin { .. })) {
            mac.runs(0.1);
        }
        mac.leaves(2);
        mac.runs(millis as f32 / 1000.0);
        mac.comes(3, ANN);
        mac.runs(20.0);
        assert_eq!(mac.desktop(3), Some(ANN), "{millis}");
    }
}

/// Who a client is takes a moment to find out.
#[test]
fn a_client_that_left_early_does_not_come_back() {
    let mut mac = Mac::new();
    mac.logs_on(1);
    mac.says(Event::Service(FromService::Left { client: 1 }));
    mac.logs_on(2);
    mac.says(Event::ServiceGone);
    mac.log.clear();
    for client in [1, 2] {
        mac.says(Event::Knows { client, person: Ok(person(ANN)) });
    }
    mac.runs(20.0);
    assert_eq!(mac.log, []);
    assert_eq!(mac.screen, None);
}

#[test]
fn the_card_goes_when_somebody_logs_in_at_the_mac() {
    let mut mac = Mac::new();
    mac.comes(1, BOB);
    mac.runs(1.0);
    assert_eq!(mac.card, Some(BOB));
    mac.happens(Later::LogIn(ANN));
    mac.runs(3.0);
    assert_eq!((mac.screen, mac.card), (Some(ANN), None));
    assert_eq!(mac.page(1), Page::InUse { name: "Ann".into(), declined: false });
}

#[test]
fn a_card_that_is_refused_twice_leaves_the_password() {
    let mut mac = Mac::new();
    mac.refuses = 1;
    mac.comes(1, ANN);
    mac.runs(12.0);
    assert_eq!(mac.desktop(1), Some(ANN));
    mac.refuses = 9;
    mac.comes(2, BOB);
    mac.chooses(2, Choice::Ask);
    mac.runs(20.0);
    assert_eq!((mac.page(2), mac.card, mac.refuses), (Page::Password, None, 7));
}

#[test]
fn a_desktop_that_opens_after_its_client_left_is_locked() {
    // At the login window, and at the own lock screen.
    for on_screen in [false, true] {
        for wait in 0..60 {
            let mut mac = Mac::new();
            if on_screen {
                mac.comes(1, ANN);
                mac.runs(15.0);
                mac.leaves(1);
                mac.runs(5.0);
            }
            mac.comes(2, ANN);
            mac.runs(wait as f32 / 10.0);
            mac.leaves(2);
            mac.runs(15.0);
            assert!(!mac.open_without_client(), "on_screen {on_screen}, {wait}");
            assert_eq!(mac.card, None);
        }
    }
}

#[test]
fn the_same_person_goes_on_at_another_device() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(1.0);
    mac.comes(2, ANN);
    mac.runs(15.0);
    assert_eq!(mac.desktop(2), Some(ANN));
    mac.comes(3, ANN);
    assert_eq!(mac.desktop(3), Some(ANN));
    assert_eq!(mac.ended, [(1, Reason::TakenOver), (2, Reason::TakenOver)]);
    mac.runs(5.0);
    assert_eq!((mac.desktop(3), mac.locked[&ANN]), (Some(ANN), false));
}

#[test]
fn an_agent_that_starts_again_goes_on_with_its_client() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.agents.remove(&ANN);
    mac.says(Event::AgentGone { uid: ANN });
    assert_eq!(mac.page(1), Page::Opening);
    mac.runs(9.0);
    assert_eq!(mac.desktop(1), Some(ANN));
    // The client leaves while the agent is away.
    mac.agents.remove(&ANN);
    mac.says(Event::AgentGone { uid: ANN });
    mac.leaves(1);
    mac.runs(12.0);
    assert!(mac.locked[&ANN]);
}

#[test]
fn a_desktop_that_doesn_t_lock_goes_behind_the_login_window() {
    let mut mac = Mac::new();
    mac.locks = false;
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.leaves(1);
    mac.runs(8.0);
    assert_eq!(mac.screen, None);
}

#[test]
fn a_desktop_that_doesn_t_go_away_opens_for_its_own_person() {
    let mut mac = Mac::new();
    (mac.locks, mac.moves) = (false, false);
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.comes(2, BOB);
    mac.chooses(2, Choice::Ask);
    mac.runs(5.0);
    // Bob still waits when Ann comes back, and is told that it doesn't work.
    mac.comes(3, ANN);
    mac.runs(60.0);
    assert_eq!(mac.page(2), Page::Failed(Trouble::CantLock));
    assert_eq!(mac.desktop(3), Some(ANN));
}

#[test]
fn someone_at_the_mac_itself_is_asked_too() {
    let mut mac = Mac::new();
    mac.happens(Later::LogIn(ANN));
    mac.runs(1.0);
    mac.comes(1, BOB);
    assert_eq!(mac.page(1), Page::InUse { name: "Ann".into(), declined: false });
    mac.chooses(1, Choice::Ask);
    mac.runs(15.0);
    assert_eq!(mac.desktop(1), Some(BOB));
    // Without an agent, nobody can be asked.
    let mut mac = Mac::new();
    mac.agents.remove(&ANN);
    mac.says(Event::AgentGone { uid: ANN });
    mac.happens(Later::LogIn(ANN));
    mac.comes(1, BOB);
    mac.runs(2.0);
    assert_eq!(mac.page(1), Page::Opening);
    mac.runs(7.0);
    assert_eq!(mac.page(1), Page::InUse { name: "Ann".into(), declined: false });
}

#[test]
fn logging_out_ends_the_connection() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.happens(Later::ToLoginWindow(ANN));
    mac.runs(3.0);
    assert_eq!(mac.ended, [(1, Reason::LoggedOff)]);
}

#[test]
fn without_the_right_there_is_one_page() {
    let mut mac = Mac::new();
    mac.clients.insert(1, (0, Shows::Nothing));
    mac.logs_on(1);
    mac.says(Event::Knows { client: 1, person: Err("eve@EXAMPLE.COM".to_owned()) });
    mac.chooses(1, Choice::Open);
    mac.runs(5.0);
    assert_eq!(mac.page(1), Page::NoRight { user: "eve@EXAMPLE.COM".to_owned() });
    mac.runs(60.0);
    assert_eq!(mac.ended, [(1, Reason::NoRight)]);
}

/// Everything at any time. `nobody_sees_others` runs after each event, and in the end nothing is left open.
#[test]
fn whatever_happens_desktops_stay_private() {
    let mut random = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = move |below: u64| {
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        random % below
    };
    let mut opened = 0;
    for round in 0..3000 {
        let mut mac = Mac::new();
        let mut last = 0;
        for _ in 0..next(40) {
            let uid = if next(2) == 0 { ANN } else { BOB };
            let clients: Vec<u32> = mac.clients.keys().copied().collect();
            let client = clients.get(next(clients.len().max(1) as u64) as usize).copied();
            match (next(12), client) {
                (0..=2, _) if clients.len() < 4 => {
                    last += 1;
                    mac.comes(last, uid);
                }
                (3, Some(client)) => mac.leaves(client),
                (4 | 5, Some(client)) => mac.chooses(client, Choice::Ask),
                (6 | 7, Some(client)) => mac.chooses(client, Choice::Open),
                (8, _) => mac.happens(Later::Locked(uid, true)),
                (9, _) if mac.agents.remove(&uid).is_some() => {
                    mac.says(Event::AgentGone { uid });
                    mac.after(1000, Later::AgentStarts(uid));
                }
                (10, _) => mac.refuses = next(4) as u32,
                (11, _) => mac.answer = [None, Some(true), Some(false)][next(3) as usize],
                _ => {}
            }
            mac.runs(next(80) as f32 / 10.0);
        }
        opened += u32::from(mac.clients.keys().any(|client| mac.desktop(*client).is_some()));
        for client in mac.clients.keys().copied().collect::<Vec<_>>() {
            mac.leaves(client);
        }
        mac.runs(45.0);
        assert!(!mac.open_without_client(), "round {round}");
        assert!(mac.agents.values().all(Option::is_none), "round {round}");
        assert_eq!(mac.card, None, "round {round}");
        assert!(matches!(mac.turns.state, State::Free), "round {round}");
    }
    assert!(opened > 500, "only {opened} rounds had a desktop in the end");
}

/// Ann's desktop, on which macOS asks for an administrator.
fn asked() -> Mac {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.happens(Later::Prompt(Some(7)));
    assert_eq!(mac.page(1), Page::Confirm { prompt: 7, what: "Prompt 7".into() });
    mac
}

#[test]
fn a_yes_answers_macos_with_the_card() {
    let mut mac = asked();
    mac.runs(5.0);
    assert!(!mac.log.iter().any(|order| matches!(order, Order::Confirm { .. })), "nobody said yes yet");
    mac.log.clear();
    mac.chooses(1, Choice::Allow(7));
    assert_eq!(mac.page(1), Page::Confirming { prompt: 7 });
    mac.runs(2.0);
    assert_eq!((mac.desktop(1), mac.prompt), (Some(ANN), None));
    mac.runs(2.0);
    assert!(mac.log.contains(&Order::CloseCard) && !mac.log.contains(&Order::TakeCardOut));
    // The next one goes the same way.
    mac.happens(Later::Prompt(Some(8)));
    mac.chooses(1, Choice::Allow(8));
    mac.runs(2.0);
    assert_eq!((mac.prompt, mac.card), (None, Some(ANN)));
}

#[test]
fn the_card_is_out_while_the_desktop_is_locked() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.happens(Later::Locked(ANN, true));
    mac.runs(0.2);
    assert_eq!(mac.card, None);
    mac.happens(Later::Locked(ANN, false));
    mac.runs(0.2);
    assert_eq!(mac.card, Some(ANN));
}

#[test]
fn a_pin_that_the_person_typed_takes_the_card_out_for_a_while() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(15.0);
    mac.says(Event::CardRefused);
    mac.runs(50.0);
    assert_eq!(mac.card, None);
    mac.runs(15.0);
    assert_eq!(mac.card, Some(ANN));
}

#[test]
fn a_no_cancels_the_prompt() {
    let mut mac = asked();
    mac.chooses(1, Choice::Deny(7));
    mac.runs(1.0);
    assert_eq!((mac.desktop(1), mac.prompt, mac.card), (Some(ANN), None, Some(ANN)));
}

#[test]
fn a_yes_is_only_for_the_prompt_that_was_read() {
    let mut mac = asked();
    mac.happens(Later::Prompt(Some(8)));
    mac.chooses(1, Choice::Allow(7));
    mac.runs(5.0);
    assert_eq!(mac.page(1), Page::Confirm { prompt: 8, what: "Prompt 8".into() });
    // Another client has no say.
    mac.comes(2, BOB);
    mac.chooses(2, Choice::Allow(8));
    mac.runs(1.0);
    assert!(!mac.log.iter().any(|order| matches!(order, Order::Confirm { .. })));
}

#[test]
fn a_prompt_that_changes_after_the_yes_gets_no_pin() {
    let mut mac = Mac::new();
    mac.comes(1, ANN);
    mac.runs(15.0);
    // The card was just out.
    mac.happens(Later::Locked(ANN, true));
    mac.runs(1.0);
    mac.happens(Later::Locked(ANN, false));
    mac.happens(Later::Prompt(Some(7)));
    mac.chooses(1, Choice::Allow(7));
    mac.runs(1.0);
    mac.happens(Later::Prompt(Some(8)));
    mac.runs(5.0);
    assert_eq!(mac.page(1), Page::Confirm { prompt: 8, what: "Prompt 8".into() });
    assert!(!mac.log.iter().any(|order| matches!(order, Order::Confirm { .. })));
}

#[test]
fn what_the_card_can_t_answer_is_left_on_the_desktop() {
    for refused in [true, false] {
        let mut mac = asked();
        mac.refuses = u32::from(refused);
        if !refused {
            // The card is on its way in again.
            mac.happens(Later::Locked(ANN, true));
            mac.runs(1.0);
            mac.happens(Later::Locked(ANN, false));
        }
        mac.chooses(1, Choice::Allow(7));
        if !refused {
            mac.says(Event::CardFailed);
        }
        mac.runs(8.0);
        assert_eq!((mac.desktop(1), mac.prompt, mac.card), (Some(ANN), Some(7), None));
    }
    let mut mac = asked();
    mac.chooses(1, Choice::Myself(7));
    mac.runs(30.0);
    assert_eq!((mac.desktop(1), mac.prompt, mac.card), (Some(ANN), Some(7), None));
}

#[test]
fn only_an_administrator_is_asked() {
    let mut mac = Mac::new();
    mac.comes(1, BOB);
    mac.runs(15.0);
    mac.happens(Later::Prompt(Some(7)));
    mac.runs(1.0);
    assert_eq!(mac.desktop(1), Some(BOB));
}

#[test]
fn a_client_that_leaves_takes_its_yes_along() {
    for seconds in [0.0, 1.0, 2.5, 3.6, 4.2] {
        let mut mac = asked();
        mac.chooses(1, Choice::Allow(7));
        mac.runs(seconds);
        mac.leaves(1);
        mac.runs(20.0);
        assert!(mac.card.is_none() && mac.locked[&ANN], "{seconds}");
        mac.comes(2, ANN);
        mac.runs(20.0);
        assert!(mac.sees(2) != Shows::Nothing);
    }
}

#[test]
fn what_a_prompt_says_fits_on_the_page() {
    assert_eq!(readable("one\ntwo\u{7}"), "one two");
    assert_eq!(readable(&"x".repeat(300)).chars().count(), WHAT_LENGTH + 1);
    assert_eq!(readable(&"安".repeat(300)).chars().count(), WHAT_LENGTH / 2 + 1);
}
