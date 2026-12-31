//! What one client sees: a page of this service, or the desktop of an agent. The manager decides which; changing between
//! them never touches the client's connection.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use ironrdp_server::{KeyboardEvent, MouseButton, MouseEvent};
use link::control::{Choice, Page};
use link::{Area, Button, Finger, FromAgent, Keyboard, ToAgent};
use tokio::time::Instant;
use tracing::{info, warn};

use crate::devices::{Agent, Devices};
use crate::monitor_layout::Layout;
use crate::monitors;
use crate::page::{button_at, words, Words};
use crate::pointer::Pointer;
use crate::speed::{self, Speed};

/// How long an agent may take to its first picture, or to come back.
const OPENING: Duration = Duration::from_secs(12);
/// A picture that the client doesn't confirm for this long doesn't hold up the next ones.
const UNSEEN: Duration = Duration::from_secs(1);
/// How long the client's window has to keep its size.
const SETTLED: Duration = Duration::from_millis(400);
/// A page that comes over the desktop takes nothing before the person can have read it.
const READING: Duration = Duration::from_millis(700);
/// The user ID of its agent.
const LOGIN_WINDOW: u32 = 0;
const ESCAPE: u8 = 0x01;
const ENTER: u8 = 0x1C;

/// The client's side.
pub trait Client {
    /// A page on the main monitor of this window.
    fn page(&mut self, window: &Layout, words: &Words, keyboard: u32);
    /// Pictures for these monitors follow.
    fn desktop(&mut self, screen: &Layout);
    /// Whether pictures were lost since the last time. The next one is on an empty screen.
    fn is_blank(&mut self) -> bool;
    /// To the client and back, measured before the login. None if that isn't known.
    fn round_trip(&self) -> Option<Duration>;
    /// Whether the client has got this picture, as far as that is known. It may not have shown it yet.
    fn has_arrived(&self, _number: u32) -> bool {
        false
    }
    fn pointer(&mut self, pointer: Pointer);
    /// All pictures of a monitor have the same size. The number of this one, or None if it wasn't sent.
    fn picture(&mut self, monitor: usize, size: (u16, u16), areas: &[Area], h264: &[u8]) -> Option<u32>;
    /// Parts of the monitor in ClearCodec, with how long each is. The number, as for a picture.
    fn sharp(&mut self, monitor: usize, size: (u16, u16), areas: &[(Area, u32)], bytes: &[u8]) -> Option<u32>;
}

/// A picture that the client hasn't confirmed.
struct Unseen {
    number: u32,
    monitor: u8,
    sent: Instant,
    /// These are parts without loss.
    sharp: bool,
    /// What it says about the network: nothing if there are parts without loss on the way.
    speed: Option<speed::Picture>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum On {
    Page,
    /// What was there before, until the first picture is there.
    Opening,
    Desktop,
}

/// The desktop that the manager wants the client to see.
struct Desktop {
    uid: u32,
    permit: u32,
    /// None while its agent isn't there.
    agent: Option<Agent>,
}

/// Counts what is shown, over all clients: an agent serves one after the other.
pub type Shows = Rc<Cell<u32>>;

pub struct Stage<C> {
    client: C,
    /// They follow the desktop, except for the login window, which has no use for them.
    devices: Rc<RefCell<Devices>>,
    shows: Shows,
    on: On,
    since: Instant,
    page: Option<Page>,
    desktop: Option<Desktop>,
    show: u32,
    unseen: VecDeque<Unseen>,
    /// How many of them the agent of the desktop counts as on the way, for each monitor.
    counted: Vec<usize>,
    speed: Speed,
    /// The client doesn't confirm pictures.
    silent: bool,
    /// The first picture of this desktop, until it is confirmed.
    first: Option<u32>,
    /// What the client's window had last, and what it has now.
    window: Layout,
    new_window: Option<(Layout, Instant)>,
    keyboard: Keyboard,
    /// Of the client's touch screen.
    fingers: u16,
    /// The key that is down on a page. It repeats, and must not choose on the next page too.
    held: Option<u8>,
}

fn pixels(window: &Layout) -> u64 {
    window.monitors().iter().map(|monitor| u64::from(monitor.width) * u64::from(monitor.height)).sum()
}

impl<C: Client> Stage<C> {
    /// Shows nothing until it is told to.
    pub fn new(
        client: C,
        window: Layout,
        keyboard: Keyboard,
        fingers: u16,
        devices: Rc<RefCell<Devices>>,
        shows: Shows,
    ) -> Self {
        let mut speed = Speed::new(client.round_trip());
        speed.set_pixels(pixels(&window));
        Self {
            client,
            devices,
            shows,
            on: On::Page,
            since: Instant::now(),
            page: Some(Page::Opening),
            desktop: None,
            show: 0,
            unseen: VecDeque::new(),
            counted: Vec::new(),
            speed,
            silent: false,
            first: None,
            window,
            new_window: None,
            keyboard,
            fingers,
            held: None,
        }
    }

    fn change(&mut self, on: On) {
        self.on = on;
        self.since = Instant::now();
        self.unseen.clear();
        self.counted.clear();
        self.speed.starts();
        self.first = None;
    }

    /// Tells the agent which pictures count as seen. A client that is far away gets more of them ahead.
    fn count(&mut self, monitor: u8) {
        let on_the_way = self.unseen.iter().filter(|unseen| unseen.monitor == monitor && !unseen.sharp).count();
        let Some(&counted) = self.counted.get(usize::from(monitor)) else { return };
        let left = counted.min(on_the_way.saturating_sub(self.speed.ahead()));
        self.counted[usize::from(monitor)] = left;
        (left..counted).for_each(|_| self.tell(ToAgent::Seen { monitor }));
    }

    fn new_bitrate(&mut self) {
        let bitrate = self.speed.bitrate();
        info!(bitrate, "the pictures follow the network");
        self.tell(ToAgent::Bitrate { bitrate });
        self.devices.borrow_mut().network(bitrate);
    }

    fn tell(&self, message: ToAgent) {
        if let Some(agent) = self.desktop.as_ref().and_then(|desktop| desktop.agent.as_ref()) {
            let _ = agent.send((message, Vec::new()));
        }
    }

    fn draw(&mut self) {
        self.client.page(&self.window, &words(self.page.as_ref()), self.keyboard.layout);
    }

    /// Shows a page. None is the one without the manager.
    pub fn show_page(&mut self, page: Option<Page>) {
        if !page.as_ref().is_some_and(Page::is_over_desktop) {
            self.leave_desktop();
        }
        self.page = page;
        self.change(On::Page);
        self.client.pointer(Pointer::Arrow);
        self.draw();
    }

    /// Shows a desktop as soon as its first picture is there.
    pub fn show_desktop(&mut self, uid: u32, permit: u32, agent: Option<Agent>) {
        // It was behind a page.
        if self.desktop.as_ref().is_none_or(|desktop| (desktop.uid, desktop.permit) != (uid, permit)) {
            self.leave_desktop();
        }
        self.desktop = Some(Desktop { uid, permit, agent });
        self.open();
    }

    /// Nothing of the desktop comes here after this.
    pub fn leave_desktop(&mut self) {
        self.devices.borrow_mut().desktop_goes();
        self.tell(ToAgent::Hide);
        self.desktop = None;
    }

    fn open(&mut self) {
        self.change(On::Opening);
        let Some(desktop) = &self.desktop else { return };
        if desktop.agent.is_none() {
            return;
        }
        self.show = self.shows.get() + 1;
        self.shows.set(self.show);
        self.tell(ToAgent::Show {
            show: self.show,
            permit: desktop.permit,
            monitors: monitors::for_agent(&self.window),
            keyboard: self.keyboard,
            fingers: self.fingers,
            bitrate: self.speed.bitrate(),
        });
    }

    pub fn agent_came(&mut self, uid: u32, agent: &Agent) {
        if let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.uid == uid) {
            desktop.agent = Some(agent.clone());
            self.open();
        }
    }

    pub fn agent_gone(&mut self, uid: u32) {
        if let Some(desktop) = self.desktop.as_mut().filter(|desktop| desktop.uid == uid) {
            warn!(uid, "the agent of the desktop is gone");
            desktop.agent = None;
            self.devices.borrow_mut().desktop_goes();
            self.change(On::Opening);
        }
    }

    pub fn set_fingers(&mut self, fingers: u16) {
        info!(fingers, "the client has a touch screen");
        self.fingers = fingers;
        // Its channel can open after the desktop.
        if self.on != On::Page {
            self.open();
        }
    }

    /// The client's window changes its size or its monitors, maybe not for the last time.
    pub fn window_changes(&mut self, window: Layout) {
        self.new_window = Some((window, Instant::now()));
    }

    fn resize(&mut self, window: Layout) {
        if window != self.window {
            let scales = window.scales();
            info!(now = ?window.monitors(), ?scales, before = ?self.window.monitors(), "the client's window has a new size");
            self.window = window;
            self.speed.set_pixels(pixels(&self.window));
            self.show_again();
        }
    }

    fn show_again(&mut self) {
        match self.on {
            On::Page => self.draw(),
            On::Opening | On::Desktop => self.open(),
        }
    }

    /// The permit, if the agent says that the desktop can't be shown.
    pub fn agent_says(&mut self, uid: u32, message: &FromAgent, bytes: &[u8]) -> Option<u32> {
        let desktop = self.desktop.as_ref().filter(|desktop| desktop.uid == uid)?;
        match *message {
            FromAgent::Picture { show, monitor, width, height, key, ref areas } if show == self.show => {
                self.picture(monitor, (width, height), key, areas, bytes);
            }
            FromAgent::Sharp { show, monitor, width, height, ref areas } if show == self.show => {
                self.sharp(monitor, (width, height), areas, bytes);
            }
            // It can come before the first picture, and not again.
            FromAgent::Pointer { show, shape } if show == self.show && self.on != On::Page => {
                if let Some(pointer) = Pointer::from_agent(shape, bytes) {
                    self.client.pointer(pointer);
                }
            }
            FromAgent::Failed { show, ref reason } if show == self.show => {
                warn!(uid, reason, "the desktop can't be shown");
                return Some(desktop.permit);
            }
            FromAgent::Sound { permit, .. }
            | FromAgent::Clipboard { permit, .. }
            | FromAgent::Work { permit, .. }
            | FromAgent::UseXps { permit, .. }
            | FromAgent::Print { permit, .. }
            | FromAgent::InUse { permit, .. }
            | FromAgent::Authenticate { permit, .. }
            | FromAgent::Authenticated { permit, .. }
                if permit == desktop.permit =>
            {
                self.devices.borrow_mut().desktop_says(message, bytes);
            }
            // Of a desktop that the client may not see any more.
            _ => {}
        }
        None
    }

    fn picture(&mut self, monitor: u8, (width, height): (u16, u16), key: bool, areas: &[Area], h264: &[u8]) {
        // Behind a page.
        if self.on == On::Page {
            return self.tell(ToAgent::Seen { monitor });
        }
        if self.on == On::Opening {
            if !key {
                return;
            }
            info!(monitor, width, height, ms = self.since.elapsed().as_millis(), "the desktop's first picture is there");
            // One monitor is as large as its pictures, which can be a little smaller than the window.
            let single = self.window.monitors().len() == 1;
            self.client.desktop(&if single { monitors::one((width, height)) } else { self.window.clone() });
            self.change(On::Desktop);
            let desktop = self.desktop.as_ref().filter(|desktop| desktop.uid != LOGIN_WINDOW);
            if let Some(agent) = desktop.and_then(|desktop| desktop.agent.as_ref()) {
                self.devices.borrow_mut().desktop_comes(agent);
            }
        }
        let sent = self.client.picture(monitor.into(), (width, height), areas, h264);
        if let Some(number) = sent {
            if self.first.is_none() && self.unseen.is_empty() && key {
                self.first = Some(number);
            }
            if !self.silent {
                let sent = Instant::now();
                let alone = !self.unseen.iter().any(|unseen| unseen.sharp);
                let speed = alone.then_some(speed::Picture { sent, bytes: h264.len(), key });
                self.unseen.push_back(Unseen { number, monitor, sent, sharp: false, speed });
                let monitors = self.counted.len().max(usize::from(monitor) + 1);
                self.counted.resize(monitors, 0);
                self.counted[usize::from(monitor)] += 1;
                return self.count(monitor);
            }
        }
        self.tell(ToAgent::Seen { monitor });
    }

    fn sharp(&mut self, monitor: u8, size: (u16, u16), areas: &[(Area, u32)], bytes: &[u8]) {
        let sent = (self.on == On::Desktop).then(|| self.client.sharp(monitor.into(), size, areas, bytes)).flatten();
        match sent.filter(|_| !self.silent) {
            Some(number) => self.unseen.push_back(Unseen { number, monitor, sent: Instant::now(), sharp: true, speed: None }),
            None => self.tell(ToAgent::SeenSharp { monitor }),
        }
    }

    /// The agent may send one more.
    fn answer(&mut self, unseen: &Unseen) {
        match unseen.sharp {
            false => self.count(unseen.monitor),
            true => self.tell(ToAgent::SeenSharp { monitor: unseen.monitor }),
        }
    }

    /// The client has decoded this picture and those before it. It `arrived` before that, if that is known. `silent` if it
    /// won't confirm the next ones.
    pub fn seen(&mut self, number: u32, silent: bool, arrived: Option<Instant>) {
        if self.first == Some(number) {
            self.first = None;
            // service.sh looks for this after an update.
            let uid = self.desktop.as_ref().map(|desktop| desktop.uid);
            info!(uid, ms = self.since.elapsed().as_millis(), "the client shows the desktop");
        }
        self.silent = silent;
        let mut seen = Vec::new();
        while let Some(unseen) = self.unseen.pop_front_if(|unseen| silent || unseen.number <= number) {
            seen.push(unseen);
        }
        for unseen in &seen {
            self.answer(unseen);
        }
        let pictures: Vec<_> = seen.iter().filter_map(|unseen| unseen.speed).collect();
        if !silent && self.speed.seen(&pictures, arrived) {
            self.new_bitrate();
        }
    }

    /// The permit of a desktop that takes too long.
    pub fn tick(&mut self) -> Option<u32> {
        while let Some(unseen) = self.unseen.pop_front_if(|unseen| unseen.sent.elapsed() > UNSEEN) {
            self.answer(&unseen);
            if !self.client.has_arrived(unseen.number) && unseen.speed.is_some_and(|picture| self.speed.lost(picture)) {
                self.new_bitrate();
            }
        }
        if let Some((window, _)) = self.new_window.take_if(|(_, at)| at.elapsed() >= SETTLED) {
            self.resize(window);
        }
        if self.client.is_blank() {
            self.show_again();
        }
        if self.on == On::Opening && self.since.elapsed() > OPENING {
            warn!("the agent sends no picture");
            self.since = Instant::now();
            return self.desktop.as_ref().map(|desktop| desktop.permit);
        }
        None
    }

    /// What was chosen on a page.
    pub fn key(&mut self, event: &KeyboardEvent) -> Option<Choice> {
        let (code, extended, down) = match *event {
            KeyboardEvent::Pressed { code, extended } => (code, extended, true),
            KeyboardEvent::Released { code, extended } => (code, extended, false),
            KeyboardEvent::UnicodePressed(unit) => return self.input(ToAgent::Unicode { unit, down: true }),
            KeyboardEvent::UnicodeReleased(unit) => return self.input(ToAgent::Unicode { unit, down: false }),
            KeyboardEvent::Synchronize(flags) => return self.input(ToAgent::Locks { flags: flags.bits() }),
        };
        if self.on != On::Page {
            self.held = down.then_some(code);
            return self.input(ToAgent::Key { code, extended, down });
        }
        if !down {
            self.held = None;
            // It may have gone down on the desktop, before the page came over it.
            self.tell(ToAgent::Key { code, extended, down });
            return None;
        }
        if self.held.replace(code) == Some(code) {
            return None;
        }
        let words = words(self.page.as_ref());
        match (code, extended) {
            // Return is pressed easily once too often, which must not end the connection.
            (ENTER, _) => {
                let first = words.buttons.first().map(|button| button.1);
                first.filter(|choice| *choice != Choice::Cancel)
            }
            (ESCAPE, false) => words.buttons.last().map(|button| button.1),
            _ => None,
        }
        .filter(|_| self.was_read())
    }

    pub fn mouse(&mut self, event: &MouseEvent) -> Option<Choice> {
        let button = |button| match button {
            MouseButton::Left => Some(Button::Left),
            MouseButton::Right => Some(Button::Right),
            MouseButton::Middle => Some(Button::Middle),
            MouseButton::X1 => Some(Button::Back),
            MouseButton::X2 => Some(Button::Forward),
            _ => None,
        };
        if self.on == On::Page {
            // Pressing is enough: not every client tells of the release at the same place.
            return match *event {
                MouseEvent::Button { x, y, button: MouseButton::Left, pressed: true } => {
                    // The mouse counts from the corner of all monitors, a finger from the main one's.
                    let main = self.window.monitors()[self.window.primary()];
                    self.press(x.checked_sub(main.x)?, y.checked_sub(main.y)?)
                }
                MouseEvent::Button { x, y, button: which, pressed: false } => {
                    self.tell(ToAgent::Click { x, y, button: button(which)?, down: false });
                    None
                }
                _ => None,
            };
        }
        match *event {
            MouseEvent::Move { x, y } => self.input(ToAgent::Move { x, y }),
            MouseEvent::Button { x, y, button: which, pressed: down } => {
                self.input(ToAgent::Click { x, y, button: button(which)?, down })
            }
            MouseEvent::RelMove { x, y } => self.input(ToAgent::Nudge { x, y, button: None }),
            MouseEvent::ButtonRel { x, y, button: which, pressed } => {
                self.input(ToAgent::Nudge { x, y, button: button(which).map(|button| (button, pressed)) })
            }
            MouseEvent::VerticalScroll { value } => self.input(ToAgent::Wheel { x: 0, y: value }),
            MouseEvent::HorizontalScroll { value } => self.input(ToAgent::Wheel { x: value, y: 0 }),
            _ => None,
        }
    }

    pub fn touch(&mut self, fingers: Vec<Finger>) -> Option<Choice> {
        if self.on != On::Page {
            return self.input(ToAgent::Fingers(fingers));
        }
        // On lifting, so that the desktop doesn't get the end of this touch.
        let finger = fingers.iter().find(|finger| !finger.down && !finger.canceled)?;
        self.press(finger.x.try_into().ok()?, finger.y.try_into().ok()?)
    }

    fn press(&self, x: u16, y: u16) -> Option<Choice> {
        let main = self.window.monitors()[self.window.primary()];
        let hit = button_at((main.width, main.height), &words(self.page.as_ref()), (x, y));
        info!(x, y, ?hit, "a press on the page");
        hit.filter(|_| self.was_read())
    }

    fn was_read(&self) -> bool {
        !self.page.as_ref().is_some_and(Page::is_over_desktop) || self.since.elapsed() > READING
    }

    fn input(&self, message: ToAgent) -> Option<Choice> {
        if self.on == On::Desktop {
            self.tell(message);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
    use tokio::time::advance;

    use super::*;

    type Log = Rc<RefCell<Vec<String>>>;
    struct Fake(Log, u32, Option<Duration>);

    impl Client for Fake {
        fn page(&mut self, window: &Layout, words: &Words, _: u32) {
            let (width, height) = window.desktop();
            self.0.borrow_mut().push(format!("page {width}x{height} {}", words.buttons.len()));
        }
        fn desktop(&mut self, screen: &Layout) {
            let (width, height) = screen.desktop();
            self.0.borrow_mut().push(format!("desktop {width}x{height}"));
        }
        fn is_blank(&mut self) -> bool {
            false
        }
        fn round_trip(&self) -> Option<Duration> {
            self.2
        }
        fn pointer(&mut self, pointer: Pointer) {
            self.0.borrow_mut().push(format!("pointer {pointer:?}"));
        }
        fn sharp(&mut self, _: usize, _: (u16, u16), _: &[(Area, u32)], bytes: &[u8]) -> Option<u32> {
            self.1 += 1;
            self.0.borrow_mut().push(format!("sharp {}", bytes[0]));
            Some(self.1)
        }
        fn picture(&mut self, monitor: usize, _: (u16, u16), _: &[Area], h264: &[u8]) -> Option<u32> {
            self.1 += 1;
            let of = if monitor == 0 { String::new() } else { format!(" of {monitor}") };
            self.0.borrow_mut().push(format!("picture {}{of}", h264[0]));
            Some(self.1)
        }
    }

    const KEYBOARD: Keyboard = Keyboard { layout: 0x804, mac: false };
    const SIZE: (u16, u16) = (800, 600);

    /// A client that sees the desktop of user 501, except for its pictures.
    fn stage() -> (Stage<Fake>, UnboundedReceiver<(ToAgent, Vec<u8>)>, Log) {
        stage_at(None)
    }

    fn stage_at(round_trip: Option<Duration>) -> (Stage<Fake>, UnboundedReceiver<(ToAgent, Vec<u8>)>, Log) {
        let (agent, told) = unbounded_channel();
        let log = Log::default();
        let mut stage = Stage::new(Fake(Rc::clone(&log), 0, round_trip), monitors::one(SIZE), KEYBOARD, 0, Rc::default(), Shows::default());
        stage.show_desktop(501, 7, Some(agent));
        log.borrow_mut().clear();
        (stage, told, log)
    }

    fn told(agent: &mut UnboundedReceiver<(ToAgent, Vec<u8>)>) -> Vec<ToAgent> {
        std::iter::from_fn(|| agent.try_recv().ok()).map(|(message, _)| message).collect()
    }

    fn picture(show: u32, key: bool) -> FromAgent {
        FromAgent::Picture { show, monitor: 0, width: 800, height: 600, key, areas: Vec::new() }
    }

    const SEEN: ToAgent = ToAgent::Seen { monitor: 0 };

    fn show(show: u32, size: (u16, u16)) -> ToAgent {
        ToAgent::Show { show, permit: 7, monitors: monitors::for_agent(&monitors::one(size)), keyboard: KEYBOARD, fingers: 0, bitrate: speed::START }
    }

    #[tokio::test(start_paused = true)]
    async fn a_warning_covers_the_desktop_and_takes_no_hasty_answer() {
        let (mut stage, mut agent, log) = stage();
        let first = stage.show;
        stage.agent_says(501, &picture(first, true), &[1]);
        stage.key(&KeyboardEvent::Pressed { code: ENTER, extended: false });
        told(&mut agent);
        log.borrow_mut().clear();
        stage.show_page(Some(Page::Ends { idle: false }));
        // The desktop goes on, without its pictures and without the keys.
        stage.agent_says(501, &picture(first, false), &[2]);
        let up = ToAgent::Key { code: ENTER, extended: false, down: false };
        stage.key(&KeyboardEvent::Released { code: ENTER, extended: false });
        assert_eq!(told(&mut agent), [SEEN, up.clone()]);
        assert!(!log.borrow().iter().any(|line| line.starts_with("picture")));
        let press = |stage: &mut Stage<Fake>, code| {
            let chosen = stage.key(&KeyboardEvent::Pressed { code, extended: false });
            stage.key(&KeyboardEvent::Released { code, extended: false });
            chosen
        };
        let click = |stage: &mut Stage<Fake>| {
            let button = crate::page::layout(SIZE, 1).1[0];
            let (x, y) = (button.x as u16 + 2, button.y as u16 + 2);
            stage.mouse(&MouseEvent::Button { x, y, button: MouseButton::Left, pressed: true })
        };
        assert_eq!((press(&mut stage, ESCAPE), click(&mut stage)), (None, None));
        advance(READING * 2).await;
        assert_eq!((press(&mut stage, ESCAPE), click(&mut stage)), (Some(Choice::Cancel), Some(Choice::Cancel)));
        told(&mut agent);
        // The same permit: nothing was left.
        let (to, _) = unbounded_channel();
        stage.show_desktop(501, 7, stage.desktop.as_ref().unwrap().agent.clone());
        assert_eq!(told(&mut agent), [show(first + 1, SIZE)]);
        // Any other page leaves it.
        stage.show_desktop(501, 8, Some(to));
        assert_eq!(told(&mut agent), [ToAgent::Hide]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_page_stays_until_the_desktop_is_there() {
        let (mut stage, mut agent, log) = stage();
        assert_eq!(told(&mut agent), [show(1, SIZE)]);
        // It couldn't be decoded without a key frame, and that one is another person's.
        stage.agent_says(501, &picture(1, false), &[1]);
        stage.agent_says(502, &picture(1, true), &[1]);
        assert!(log.borrow().is_empty());
        stage.agent_says(501, &picture(1, true), &[2]);
        stage.agent_says(501, &picture(1, false), &[3]);
        assert_eq!(*log.borrow(), ["desktop 800x600", "picture 2", "picture 3"]);
        assert_eq!(told(&mut agent), []);
        stage.seen(2, false, None);
        assert_eq!(told(&mut agent), [SEEN, SEEN]);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_of_a_desktop_that_was_left_reaches_the_client() {
        let (mut stage, mut agent, log) = stage();
        stage.agent_says(501, &picture(1, true), &[1]);
        stage.show_page(Some(Page::Switching));
        assert_eq!(told(&mut agent).last(), Some(&ToAgent::Hide));
        log.borrow_mut().clear();
        stage.agent_says(501, &picture(1, true), &[2]);
        stage.key(&KeyboardEvent::Pressed { code: 0x1E, extended: false });
        stage.mouse(&MouseEvent::Move { x: 1, y: 1 });
        assert!(log.borrow().is_empty());
        assert_eq!(told(&mut agent), []);
    }

    #[tokio::test(start_paused = true)]
    async fn the_pointer_is_the_desktop_s_and_an_arrow_on_a_page() {
        let (mut stage, _agent, log) = stage();
        let shape = |hot| Some(link::PointerShape { width: 1, height: 1, hot });
        let pointer = |show, shape| FromAgent::Pointer { show, shape };
        stage.agent_says(501, &pointer(1, shape((0, 0))), &[1, 2, 3, 4]);
        // Not a shape, of another desktop, and of one that was left.
        stage.agent_says(501, &pointer(1, shape((0, 0))), &[1]);
        stage.agent_says(501, &pointer(1, shape((1, 0))), &[1, 2, 3, 4]);
        stage.agent_says(502, &pointer(1, None), &[]);
        stage.agent_says(501, &pointer(1, None), &[]);
        stage.show_page(Some(Page::Switching));
        stage.agent_says(501, &pointer(1, None), &[]);
        let log = log.borrow();
        assert!(log[0].starts_with("pointer Shape") && log[0].ends_with("[1, 2, 3, 4])"), "{log:?}");
        assert_eq!(log[1..], ["pointer Hidden", "pointer Arrow", "page 800x600 1"]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_page_and_the_desktop_follow_the_client_s_window() {
        let (mut stage, mut agent, log) = stage();
        told(&mut agent);
        // While it is dragged, nothing happens.
        for width in [900, 1000, 1100] {
            stage.window_changes(monitors::one((width, 700)));
            advance(Duration::from_millis(100)).await;
            stage.tick();
        }
        assert_eq!(told(&mut agent), []);
        advance(Duration::from_secs(1)).await;
        stage.tick();
        assert_eq!(told(&mut agent), [show(2, (1100, 700))]);
        // The size it has already.
        stage.window_changes(monitors::one((1100, 700)));
        advance(Duration::from_secs(1)).await;
        stage.tick();
        assert_eq!(told(&mut agent), []);
        stage.show_page(None);
        stage.window_changes(monitors::one((640, 480)));
        advance(Duration::from_secs(1)).await;
        stage.tick();
        assert_eq!(*log.borrow(), ["pointer Arrow", "page 1100x700 1", "page 640x480 1"]);
    }

    /// The main one of 800x600 with a smaller one on its left.
    fn two_monitors() -> Layout {
        let monitor = |left: i32, right, bottom, flags| Monitor { left, top: 0, right, bottom, flags };
        let monitors = [monitor(-640, -1, 479, MonitorFlags::empty()), monitor(0, 799, 599, MonitorFlags::PRIMARY)];
        Layout::from_client(&monitors).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn every_monitor_has_its_own_pictures() {
        let (mut stage, mut agent, log) = stage();
        stage.window_changes(two_monitors());
        advance(SETTLED).await;
        stage.tick();
        let Some(ToAgent::Show { show: 2, monitors, .. }) = told(&mut agent).pop() else { panic!("not asked for") };
        assert_eq!((monitors.len(), monitors[0].left, monitors[1].left), (2, -640, 0));
        let picture = |monitor, key| FromAgent::Picture { show: 2, monitor, width: 640, height: 480, key, areas: Vec::new() };
        stage.agent_says(501, &picture(1, true), &[1]);
        stage.agent_says(501, &picture(0, true), &[2]);
        stage.agent_says(501, &picture(1, false), &[3]);
        assert_eq!(*log.borrow(), ["desktop 1440x600", "picture 1 of 1", "picture 2", "picture 3 of 1"]);
        stage.seen(2, false, None);
        assert_eq!(told(&mut agent), [ToAgent::Seen { monitor: 1 }, ToAgent::Seen { monitor: 0 }]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_page_is_on_the_main_monitor() {
        let (mut stage, _agent, _) = stage();
        stage.show_page(Some(Page::Available));
        stage.window_changes(two_monitors());
        advance(SETTLED).await;
        stage.tick();
        let button = crate::page::layout(SIZE, 2).1[0];
        let (x, y) = ((button.x + 1) as u16, (button.y + 1) as u16);
        let click = |x| MouseEvent::Button { x, y, button: MouseButton::Left, pressed: true };
        assert_eq!((stage.mouse(&click(x)), stage.mouse(&click(640 + x))), (None, Some(Choice::Open)));
        // Fingers count from the main monitor's corner.
        let finger = Finger { id: 1, x: x.into(), y: y.into(), down: false, canceled: false };
        assert_eq!(stage.touch(vec![finger]), Some(Choice::Open));
    }

    #[tokio::test(start_paused = true)]
    async fn parts_without_loss_are_no_pictures() {
        let (mut stage, mut agent, log) = stage();
        stage.agent_says(501, &picture(1, true), &[1]);
        told(&mut agent);
        let sharp = |show| FromAgent::Sharp { show, monitor: 0, width: 800, height: 600, areas: Vec::new() };
        stage.agent_says(501, &sharp(1), &[2]);
        stage.agent_says(501, &sharp(7), &[3]);
        stage.agent_says(501, &picture(1, false), &[4]);
        assert_eq!(*log.borrow(), ["desktop 800x600", "picture 1", "sharp 2", "picture 4"]);
        // The picture had to wait for them, whatever the network.
        assert_eq!(stage.unseen.iter().map(|unseen| unseen.speed.is_some()).collect::<Vec<_>>(), [true, false, false]);
        stage.seen(3, false, None);
        assert_eq!(told(&mut agent), [SEEN, SEEN, ToAgent::SeenSharp { monitor: 0 }]);
        // Without an answer, and behind a page.
        stage.agent_says(501, &sharp(1), &[5]);
        advance(UNSEEN * 2).await;
        stage.tick();
        assert_eq!(told(&mut agent), [ToAgent::SeenSharp { monitor: 0 }]);
        stage.show_page(Some(Page::Ends { idle: true }));
        told(&mut agent);
        stage.agent_says(501, &sharp(1), &[6]);
        assert_eq!(told(&mut agent), [ToAgent::SeenSharp { monitor: 0 }]);
        assert!(!log.borrow().contains(&"sharp 6".to_owned()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_far_away_gets_more_pictures_ahead() {
        let (mut stage, mut agent, _) = stage_at(Some(Duration::from_millis(33 + 34)));
        told(&mut agent);
        stage.agent_says(501, &picture(1, true), &[1]);
        stage.agent_says(501, &picture(1, false), &[2]);
        assert_eq!(told(&mut agent), [SEEN, SEEN]);
        stage.agent_says(501, &picture(1, false), &[3]);
        stage.agent_says(501, &picture(1, false), &[4]);
        assert_eq!(told(&mut agent), []);
        stage.seen(1, false, None);
        assert_eq!(told(&mut agent), [SEEN]);
        // With the last ones, there is nothing left to tell twice.
        stage.seen(4, false, None);
        assert_eq!(told(&mut agent), [SEEN]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_network_gets_smaller_pictures() {
        let (mut stage, mut agent, _) = stage();
        let large = vec![1; 60_000];
        stage.agent_says(501, &picture(1, true), &large);
        advance(Duration::from_millis(20)).await;
        stage.seen(1, false, None);
        let mut bitrate = speed::START;
        // The first two seconds don't count.
        for number in 2..30 {
            stage.agent_says(501, &picture(1, false), &large);
            advance(Duration::from_millis(200)).await;
            stage.seen(number, false, None);
            for message in told(&mut agent) {
                if let ToAgent::Bitrate { bitrate: new } = message {
                    assert!(new < bitrate);
                    bitrate = new;
                }
            }
        }
        // 60 kB in 200 ms are 2.4 Mbit/s.
        assert!(bitrate < 3_000_000, "{bitrate}");
        stage.window_changes(monitors::one((640, 480)));
        advance(SETTLED).await;
        stage.tick();
        assert!(matches!(told(&mut agent)[..], [ToAgent::Show { bitrate: now, .. }] if now == bitrate));
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_starts_again_goes_on() {
        let (mut stage, mut agent, _) = stage();
        stage.agent_says(501, &picture(1, true), &[1]);
        stage.agent_gone(501);
        told(&mut agent);
        let (again, mut agent) = unbounded_channel();
        stage.agent_came(502, &again);
        assert_eq!(told(&mut agent), []);
        stage.agent_came(501, &again);
        assert_eq!(told(&mut agent), [show(2, SIZE)]);
        advance(OPENING + UNSEEN).await;
        assert_eq!((stage.tick(), stage.tick()), (Some(7), None));
        assert_eq!(stage.agent_says(501, &FromAgent::Failed { show: 2, reason: String::new() }, &[]), Some(7));
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_confirms_nothing_doesn_t_stop_the_pictures() {
        let (mut stage, mut agent, _) = stage();
        stage.agent_says(501, &picture(1, true), &[1]);
        advance(UNSEEN * 2).await;
        stage.tick();
        assert_eq!(told(&mut agent).last(), Some(&SEEN));
        stage.seen(1, true, None);
        stage.agent_says(501, &picture(1, false), &[2]);
        assert_eq!(told(&mut agent), [SEEN]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_chooses_once_and_a_finger_when_it_lifts() {
        let (mut stage, _agent, _) = stage();
        stage.show_page(Some(Page::Available));
        let enter = KeyboardEvent::Pressed { code: ENTER, extended: false };
        assert_eq!(stage.key(&enter), Some(Choice::Open));
        stage.show_page(Some(Page::InUse { name: String::new(), declined: false }));
        // Still held.
        assert_eq!(stage.key(&enter), None);
        stage.key(&KeyboardEvent::Released { code: ENTER, extended: false });
        assert_eq!(stage.key(&enter), Some(Choice::Ask));
        stage.key(&KeyboardEvent::Released { code: ENTER, extended: false });
        stage.show_page(Some(Page::Opening));
        assert_eq!(stage.key(&enter), None);
        assert_eq!(stage.key(&KeyboardEvent::Pressed { code: ESCAPE, extended: false }), Some(Choice::Cancel));
        stage.show_page(Some(Page::InUse { name: String::new(), declined: false }));
        let button = crate::page::layout(SIZE, 2).1[0];
        let (x, y) = ((button.x + 1) as i32, (button.y + 1) as i32);
        let finger = |down| vec![Finger { id: 1, x, y, down, canceled: false }];
        assert_eq!(stage.touch(finger(true)), None);
        assert_eq!(stage.touch(finger(false)), Some(Choice::Ask));
    }
}
