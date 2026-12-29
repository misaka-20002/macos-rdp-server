//! What the client sees: a page of this service, or the desktop of an agent. Changing between them is up to this file
//! alone, and never touches the client's connection.
//!
//! In the trial, either the person changes (a button on the page, Ctrl+Alt+F12 on the desktop), or [`Cycle`] does.

use std::collections::VecDeque;
use std::time::Duration;

use ironrdp_server::{KeyboardEvent, MouseButton, MouseEvent};
use link::{Button, Finger, FromAgent, Keyboard, ToAgent};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;
use tracing::{info, warn};

/// How long an agent may take to its first picture.
const OPENING: Duration = Duration::from_secs(10);
/// A picture that the client doesn't confirm for this long doesn't hold up the next ones.
const UNSEEN: Duration = Duration::from_secs(1);
/// How long the client's window has to keep its size.
const SETTLED: Duration = Duration::from_millis(400);
const F12: u8 = 0x58;
const ENTER: u8 = 0x1C;
/// Extended, with Ctrl and Alt. mstsc sends it for Ctrl+Alt+End.
const DELETE: u8 = 0x53;

/// The client's side.
pub trait Client {
    fn page(&mut self, message: &str);
    /// Shows where a click arrived that hit nothing.
    fn mark(&self, x: u16, y: u16);
    /// Its window has this size from now on.
    fn resized(&mut self, size: (u16, u16));
    /// Whether a click there is one on the page's button.
    fn is_button(&self, x: u16, y: u16) -> bool;
    /// Pictures of this size follow.
    fn desktop(&mut self, width: u16, height: u16);
    /// The number of the picture, or None if it wasn't sent.
    fn picture(&mut self, h264: &[u8]) -> Option<u32>;
}

/// Changes by itself, this many times there and back.
#[derive(Clone, Copy, Debug)]
pub struct Cycle {
    pub times: u32,
    pub page: Duration,
    pub desktop: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum On {
    Page,
    /// The page, until the first picture is there.
    Opening,
    Desktop,
}

pub struct Stage<C> {
    client: Option<C>,
    size: Option<(u16, u16)>,
    agents: Vec<UnboundedSender<ToAgent>>,
    cycle: Option<Cycle>,
    on: On,
    since: Instant,
    /// The agent of [`On::Opening`] and [`On::Desktop`], and the next one otherwise.
    agent: usize,
    show: u32,
    done: u32,
    /// Pictures that the client hasn't confirmed.
    unseen: VecDeque<(u32, Instant)>,
    /// The client doesn't confirm pictures.
    silent: bool,
    /// The first picture of this desktop, until it is confirmed.
    first: Option<u32>,
    slowest: Duration,
    /// On the page.
    message: String,
    /// What the client's window had last, and what it has now.
    window: (u16, u16),
    new_window: Option<((u16, u16), Instant)>,
    keyboard: Keyboard,
    /// Of the client's touch screen.
    fingers: u16,
    /// Of the mouse, since the page is there.
    moves: u32,
    ctrl: bool,
    alt: bool,
}

impl<C: Client> Stage<C> {
    /// `size` is what the agents are asked for; None for the desktops' own.
    pub fn new(agents: Vec<UnboundedSender<ToAgent>>, size: Option<(u16, u16)>, cycle: Option<Cycle>) -> Self {
        Self {
            client: None,
            size,
            agents,
            cycle,
            on: On::Page,
            since: Instant::now(),
            agent: 0,
            show: 0,
            done: 0,
            unseen: VecDeque::new(),
            silent: false,
            first: None,
            slowest: Duration::ZERO,
            message: String::new(),
            window: (0, 0),
            new_window: None,
            keyboard: Keyboard::default(),
            fingers: 0,
            moves: 0,
            ctrl: false,
            alt: false,
        }
    }

    /// The client's window. Desktops take its size, unless they keep `own_size`.
    pub fn set_size(&mut self, window: (u16, u16), own_size: bool) {
        self.window = window;
        self.new_window = None;
        self.size = (!own_size).then_some(window);
    }

    /// The client's window changes its size, maybe not for the last time.
    pub fn window_changes(&mut self, window: (u16, u16)) {
        self.new_window = Some((window, Instant::now()));
    }

    fn resize(&mut self, window: (u16, u16)) {
        if window == self.window {
            return;
        }
        let Some(client) = &mut self.client else { return };
        info!(?window, before = ?self.window, "the client's window has a new size");
        client.resized(window);
        self.set_size(window, self.size.is_none());
        match self.on {
            On::Page => {
                let message = self.message.clone();
                self.page(&message);
            }
            On::Opening | On::Desktop if self.size.is_some() => self.open(),
            On::Opening | On::Desktop => {}
        }
    }

    fn tell(&self, message: ToAgent) {
        if let Some(agent) = self.agents.get(self.agent) {
            let _ = agent.send(message);
        }
    }

    fn change(&mut self, on: On) {
        self.on = on;
        self.since = Instant::now();
        self.unseen.clear();
        self.first = None;
    }

    /// A client connects. Its touch screen tells of itself later.
    pub fn set_keyboard(&mut self, keyboard: Keyboard) {
        self.keyboard = keyboard;
        self.fingers = 0;
    }

    pub fn set_fingers(&mut self, fingers: u16) {
        info!(fingers, "the client has a touch screen");
        self.fingers = fingers;
    }

    pub fn client_came(&mut self, client: C) {
        self.client_left();
        self.client = Some(client);
        self.done = 0;
        self.slowest = Duration::ZERO;
        self.silent = false;
        self.page("");
    }

    pub fn client_left(&mut self) {
        if self.client.take().is_none() {
            return;
        }
        // Every desktop that was shown may still be open, so none is left out.
        for agent in &self.agents {
            let _ = agent.send(ToAgent::Lock);
        }
        self.change(On::Page);
    }

    fn page(&mut self, message: &str) {
        self.change(On::Page);
        self.moves = 0;
        self.message = message.to_owned();
        if let Some(client) = &mut self.client {
            client.page(message);
        }
    }

    fn open(&mut self) {
        if self.client.is_none() || self.agents.is_empty() {
            return;
        }
        self.show += 1;
        self.tell(ToAgent::Show {
            show: self.show,
            size: self.size,
            keyboard: self.keyboard,
            fingers: self.fingers,
        });
        self.change(On::Opening);
    }

    /// Back to the page. The next desktop is that of the next agent.
    fn close(&mut self, message: &str) {
        self.tell(ToAgent::Hide);
        self.agent = (self.agent + 1) % self.agents.len().max(1);
        self.page(message);
    }

    pub fn agent_says(&mut self, agent: usize, message: FromAgent, bytes: &[u8]) {
        let current = agent == self.agent && self.on != On::Page;
        match message {
            FromAgent::Picture { show, width, height, key } if current && show == self.show => {
                self.picture(width, height, key, bytes);
            }
            FromAgent::Failed { show, reason } if current && show == self.show => {
                warn!(agent, reason, "the desktop can't be shown");
                self.close("无法显示桌面。\nThe desktop can't be shown.");
            }
            // Of a desktop that the client may not see any more.
            FromAgent::Picture { .. } | FromAgent::Failed { .. } | FromAgent::Hello { .. } => {}
        }
    }

    fn picture(&mut self, width: u16, height: u16, key: bool, h264: &[u8]) {
        let Some(client) = &mut self.client else { return };
        if self.on == On::Opening {
            if !key {
                return;
            }
            let took = self.since.elapsed();
            client.desktop(width, height);
            info!(agent = self.agent, width, height, ms = took.as_millis(), "the desktop's first picture is there");
            self.slowest = self.slowest.max(took);
            self.change(On::Desktop);
        }
        let Some(client) = &mut self.client else { return };
        let sent = client.picture(h264);
        if let Some(number) = sent {
            if self.first.is_none() && self.unseen.is_empty() && key {
                self.first = Some(number);
            }
            if !self.silent {
                self.unseen.push_back((number, Instant::now()));
                return;
            }
        }
        self.tell(ToAgent::Seen);
    }

    /// The client has decoded this picture and those before it. `silent` if it won't confirm the next ones.
    pub fn seen(&mut self, number: u32, silent: bool) {
        if self.first == Some(number) {
            self.first = None;
            info!(agent = self.agent, ms = self.since.elapsed().as_millis(), "the client shows the desktop");
        }
        self.silent = silent;
        while self.unseen.front().is_some_and(|(sent, _)| silent || *sent <= number) {
            self.unseen.pop_front();
            self.tell(ToAgent::Seen);
        }
    }

    pub fn agent_gone(&mut self, agent: usize) {
        if agent == self.agent && self.on != On::Page {
            warn!(agent, "the agent is gone");
            self.close("桌面断开了。\nThe desktop is gone.");
        }
    }

    pub fn tick(&mut self) {
        while self.unseen.front().is_some_and(|(_, at)| at.elapsed() > UNSEEN) {
            self.unseen.pop_front();
            self.tell(ToAgent::Seen);
        }
        if self.client.is_none() {
            return;
        }
        if let Some((window, _)) = self.new_window.take_if(|(_, at)| at.elapsed() >= SETTLED) {
            self.resize(window);
        }
        let cycle = self.cycle.filter(|cycle| self.done < cycle.times);
        match (self.on, cycle) {
            (On::Opening, _) if self.since.elapsed() > OPENING => {
                warn!(agent = self.agent, "the agent sends no picture");
                self.close("桌面没有响应。\nThe desktop doesn't answer.");
            }
            (On::Page, Some(cycle)) if self.since.elapsed() >= cycle.page => self.open(),
            (On::Desktop, Some(cycle)) if self.since.elapsed() >= cycle.desktop => {
                self.done += 1;
                info!(done = self.done, of = cycle.times, slowest_ms = self.slowest.as_millis(), "there and back");
                let message = format!("已切换 {0} / {1} 次。\nChanged {0} of {1} times.", self.done, cycle.times);
                self.close(&message);
            }
            _ => {}
        }
    }

    pub fn key(&mut self, event: &KeyboardEvent) {
        let (code, extended, down) = match *event {
            KeyboardEvent::Pressed { code, extended } => (code, extended, true),
            KeyboardEvent::Released { code, extended } => (code, extended, false),
            KeyboardEvent::UnicodePressed(unit) => return self.input(ToAgent::Unicode { unit, down: true }),
            KeyboardEvent::UnicodeReleased(unit) => return self.input(ToAgent::Unicode { unit, down: false }),
            KeyboardEvent::Synchronize(flags) => return self.input(ToAgent::Locks { flags: flags.bits() }),
        };
        match code {
            0x1D => self.ctrl = down,
            0x38 => self.alt = down,
            _ => {}
        }
        if self.on == On::Desktop && (code == F12 || code == DELETE && extended) && self.ctrl && self.alt {
            if down {
                self.close("");
            }
            return;
        }
        if self.on == On::Page && code == ENTER && down {
            info!("Enter on the page");
            return self.open();
        }
        self.input(ToAgent::Key { code, extended, down });
    }

    pub fn mouse(&mut self, event: &MouseEvent) {
        let button = |button| match button {
            MouseButton::Left => Some(Button::Left),
            MouseButton::Right => Some(Button::Right),
            MouseButton::Middle => Some(Button::Middle),
            MouseButton::X1 => Some(Button::Back),
            MouseButton::X2 => Some(Button::Forward),
            _ => None,
        };
        if self.on == On::Page {
            return self.mouse_on_page(event);
        }
        match *event {
            MouseEvent::Move { x, y } => self.input(ToAgent::Move { x, y }),
            MouseEvent::Button { x, y, button: which, pressed: down } => {
                if let Some(button) = button(which) {
                    self.input(ToAgent::Click { x, y, button, down });
                }
            }
            MouseEvent::RelMove { x, y } => self.input(ToAgent::Nudge { x, y, button: None }),
            MouseEvent::ButtonRel { x, y, button: which, pressed } => {
                self.input(ToAgent::Nudge { x, y, button: button(which).map(|button| (button, pressed)) });
            }
            MouseEvent::VerticalScroll { value } => self.input(ToAgent::Wheel { x: 0, y: value }),
            MouseEvent::HorizontalScroll { value } => self.input(ToAgent::Wheel { x: value, y: 0 }),
            _ => {}
        }
    }

    pub fn touch(&mut self, fingers: Vec<Finger>) {
        if self.on != On::Page {
            return self.input(ToAgent::Fingers(fingers));
        }
        let on_button = |finger: &Finger| {
            let at = u16::try_from(finger.x).ok().zip(u16::try_from(finger.y).ok());
            at.is_some_and(|(x, y)| self.client.as_ref().is_some_and(|client| client.is_button(x, y)))
        };
        // On lifting, so that the desktop doesn't get the end of this touch.
        if let Some(finger) = fingers.iter().find(|finger| !finger.down && !finger.canceled) {
            let hit = on_button(finger);
            info!(x = finger.x, y = finger.y, hit, "a tap on the page");
            if hit {
                self.open();
            } else if let (Some(client), Ok(x), Ok(y)) = (&self.client, finger.x.try_into(), finger.y.try_into()) {
                client.mark(x, y);
            }
        }
    }

    /// Pressing the button is enough: not every client tells of the release at the same place.
    fn mouse_on_page(&mut self, event: &MouseEvent) {
        if matches!(event, MouseEvent::Move { .. } | MouseEvent::RelMove { .. }) {
            self.moves += 1;
            if self.moves == 1 {
                info!(?event, "the mouse moves on the page");
            }
            return;
        }
        let hit = matches!(*event, MouseEvent::Button { x, y, button: MouseButton::Left, pressed: true }
            if self.client.as_ref().is_some_and(|client| client.is_button(x, y)));
        info!(?event, hit, moves = self.moves, "the mouse on the page");
        if hit {
            self.open();
        } else if let (MouseEvent::Button { x, y, pressed: true, .. }, Some(client)) = (event, &self.client) {
            client.mark(*x, *y);
        }
    }

    fn input(&self, message: ToAgent) {
        if self.on == On::Desktop {
            self.tell(message);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
    use tokio::time::advance;

    use super::*;

    type Log = Rc<RefCell<Vec<String>>>;
    struct Fake(Log, u32);

    impl Client for Fake {
        fn page(&mut self, _message: &str) {
            self.0.borrow_mut().push("page".into());
        }
        fn mark(&self, x: u16, _y: u16) {
            self.0.borrow_mut().push(format!("mark {x}"));
        }
        fn resized(&mut self, (width, height): (u16, u16)) {
            self.0.borrow_mut().push(format!("window {width}x{height}"));
        }
        fn is_button(&self, x: u16, _y: u16) -> bool {
            x == 5
        }
        fn desktop(&mut self, width: u16, height: u16) {
            self.0.borrow_mut().push(format!("desktop {width}x{height}"));
        }
        fn picture(&mut self, h264: &[u8]) -> Option<u32> {
            self.1 += 1;
            self.0.borrow_mut().push(format!("picture {}", h264[0]));
            Some(self.1)
        }
    }

    fn stage(agents: usize, cycle: Option<Cycle>) -> (Stage<Fake>, Vec<UnboundedReceiver<ToAgent>>, Log) {
        let (senders, receivers) = (0..agents).map(|_| unbounded_channel()).unzip();
        let log = Log::default();
        let mut stage = Stage::new(senders, Some((800, 600)), cycle);
        stage.client_came(Fake(Rc::clone(&log), 0));
        (stage, receivers, log)
    }

    fn told(agent: &mut UnboundedReceiver<ToAgent>) -> Vec<ToAgent> {
        std::iter::from_fn(|| agent.try_recv().ok()).collect()
    }

    fn picture(show: u32, key: bool) -> FromAgent {
        FromAgent::Picture { show, width: 800, height: 600, key }
    }

    const CLICK: MouseEvent = MouseEvent::Button { x: 5, y: 5, button: MouseButton::Left, pressed: true };

    #[tokio::test(start_paused = true)]
    async fn the_page_and_the_desktop_follow_the_client_s_window() {
        let (mut stage, mut agents, log) = stage(1, None);
        stage.set_size((800, 600), false);
        log.borrow_mut().clear();
        // While it is dragged, nothing happens.
        for width in [900, 1000, 1100] {
            stage.window_changes((width, 700));
            advance(Duration::from_millis(100)).await;
            stage.tick();
        }
        assert!(log.borrow().is_empty());
        advance(Duration::from_secs(1)).await;
        stage.tick();
        assert_eq!(*log.borrow(), ["window 1100x700", "page"]);

        stage.mouse(&CLICK);
        stage.agent_says(0, picture(1, true), &[1]);
        told(&mut agents[0]);
        stage.window_changes((1920, 1080));
        advance(Duration::from_secs(1)).await;
        stage.tick();
        let asked = told(&mut agents[0]);
        assert!(matches!(asked[..], [ToAgent::Show { show: 2, size: Some((1920, 1080)), .. }]), "{asked:?}");
        // The old picture stays until then.
        assert_eq!(log.borrow().last().unwrap(), "window 1920x1080");
        // The size it has already.
        stage.window_changes((1920, 1080));
        advance(Duration::from_secs(1)).await;
        stage.tick();
        assert_eq!(told(&mut agents[0]), []);
    }

    #[tokio::test(start_paused = true)]
    async fn fingers_open_the_desktop_and_then_reach_it() {
        let (mut stage, mut agents, _log) = stage(1, None);
        stage.set_keyboard(Keyboard { layout: 0x804, mac: false });
        stage.set_fingers(5);
        let finger = |down| vec![Finger { id: 1, x: 5, y: 5, down, canceled: false }];
        stage.touch(finger(true));
        assert_eq!(told(&mut agents[0]), []);
        stage.touch(finger(false));
        let keyboard = Keyboard { layout: 0x804, mac: false };
        assert_eq!(told(&mut agents[0]), [ToAgent::Show { show: 1, size: Some((800, 600)), keyboard, fingers: 5 }]);
        // Not before the desktop is there.
        stage.touch(finger(true));
        assert_eq!(told(&mut agents[0]), []);
        stage.agent_says(0, picture(1, true), &[1]);
        stage.touch(finger(true));
        assert_eq!(told(&mut agents[0]), [ToAgent::Fingers(finger(true))]);
        // mstsc's Ctrl+Alt+End.
        for (code, extended) in [(0x1D, false), (0x38, false), (DELETE, true)] {
            stage.key(&KeyboardEvent::Pressed { code, extended });
        }
        assert_eq!(told(&mut agents[0]).last(), Some(&ToAgent::Hide));
    }

    #[tokio::test(start_paused = true)]
    async fn the_page_stays_until_the_desktop_is_there() {
        let (mut stage, mut agents, log) = stage(1, None);
        stage.mouse(&CLICK);
        assert_eq!(told(&mut agents[0]), [ToAgent::Show { show: 1, size: Some((800, 600)), keyboard: Keyboard::default(), fingers: 0 }]);
        // It couldn't be decoded without a key frame.
        stage.agent_says(0, picture(1, false), &[1]);
        assert_eq!(*log.borrow(), ["page"]);
        stage.agent_says(0, picture(1, true), &[2]);
        stage.agent_says(0, picture(1, false), &[3]);
        assert_eq!(*log.borrow(), ["page", "desktop 800x600", "picture 2", "picture 3"]);
        assert_eq!(told(&mut agents[0]), []);
        stage.seen(2, false);
        assert_eq!(told(&mut agents[0]), [ToAgent::Seen, ToAgent::Seen]);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_of_a_desktop_that_was_left_reaches_the_client() {
        let (mut stage, mut agents, log) = stage(2, None);
        stage.mouse(&CLICK);
        stage.agent_says(0, picture(1, true), &[1]);
        for (code, down) in [(0x1D, true), (0x38, true), (F12, true)] {
            stage.key(&if down {
                KeyboardEvent::Pressed { code, extended: false }
            } else {
                KeyboardEvent::Released { code, extended: false }
            });
        }
        assert_eq!(told(&mut agents[0]).last(), Some(&ToAgent::Hide));
        log.borrow_mut().clear();
        stage.agent_says(0, picture(1, true), &[2]);
        // The next one is the other agent's, and only its pictures count.
        stage.mouse(&CLICK);
        assert_eq!(told(&mut agents[1]), [ToAgent::Show { show: 2, size: Some((800, 600)), keyboard: Keyboard::default(), fingers: 0 }]);
        stage.agent_says(0, picture(1, true), &[3]);
        stage.agent_says(0, picture(2, true), &[4]);
        stage.key(&KeyboardEvent::Pressed { code: 0x1E, extended: false });
        assert!(log.borrow().is_empty());
        assert_eq!((told(&mut agents[0]), told(&mut agents[1])), (vec![], vec![]));
        stage.agent_says(1, picture(2, true), &[5]);
        assert_eq!(*log.borrow(), ["desktop 800x600", "picture 5"]);
    }

    #[tokio::test(start_paused = true)]
    async fn it_changes_by_itself_as_often_as_asked() {
        let seconds = Duration::from_secs;
        let (mut stage, mut agents, log) = stage(1, Some(Cycle { times: 3, page: seconds(3), desktop: seconds(5) }));
        for _ in 0..60 {
            advance(Duration::from_secs(1)).await;
            stage.tick();
            for message in told(&mut agents[0]) {
                if let ToAgent::Show { show, .. } = message {
                    stage.agent_says(0, picture(show, true), &[1]);
                }
            }
        }
        assert_eq!(log.borrow().iter().filter(|entry| *entry == "desktop 800x600").count(), 3);
        assert_eq!(log.borrow().last().unwrap(), "page");
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_is_silent_or_gone_leads_back_to_the_page() {
        let (mut stage, mut agents, log) = stage(1, None);
        stage.mouse(&CLICK);
        advance(OPENING + UNSEEN).await;
        stage.tick();
        assert_eq!(told(&mut agents[0]).last(), Some(&ToAgent::Hide));
        assert_eq!(*log.borrow(), ["page", "page"]);
        stage.mouse(&CLICK);
        stage.agent_says(0, picture(2, true), &[1]);
        stage.agent_gone(0);
        assert_eq!(log.borrow().last().unwrap(), "page");
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_confirms_nothing_doesn_t_stop_the_pictures() {
        let (mut stage, mut agents, _) = stage(1, None);
        stage.mouse(&CLICK);
        stage.agent_says(0, picture(1, true), &[1]);
        advance(UNSEEN * 2).await;
        stage.tick();
        assert_eq!(told(&mut agents[0]).last(), Some(&ToAgent::Seen));
        stage.seen(1, true);
        stage.agent_says(0, picture(1, false), &[2]);
        assert_eq!(told(&mut agents[0]), [ToAgent::Seen]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_desktops_are_locked_when_the_client_leaves() {
        let (mut stage, mut agents, _) = stage(2, None);
        stage.mouse(&CLICK);
        stage.client_left();
        assert_eq!(told(&mut agents[0]).last(), Some(&ToAgent::Lock));
        assert_eq!(told(&mut agents[1]), [ToAgent::Lock]);
        stage.client_left();
        assert_eq!(told(&mut agents[1]), []);
    }
}
