//! Between the manager, the connection service and the desktop. The agent connects to both of them, again and again if it
//! has to, since each may start later than the other.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Result};
use link::control::{self, Pin, Places, Prompt};
use link::{FromAgent, Keyboard, Monitor, ToAgent};
use tokio::net::UnixStream;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;
use tracing::{info, warn};

/// To the connection service, with its bytes.
pub type Outgoing = UnboundedSender<(FromAgent, Vec<u8>)>;

/// What the connection service wants to be shown.
#[derive(Clone, Debug)]
pub struct Wanted {
    pub show: u32,
    pub permit: u32,
    pub monitors: Vec<Monitor>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub keyboard: Keyboard,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fingers: u16,
    /// Bits per second for all monitors together.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub bitrate: u32,
}

/// A desktop that can be shown. Nothing here may take long.
pub trait Desktop {
    /// Starts to send pictures.
    fn show(&mut self, wanted: &Wanted, to: &Outgoing);
    /// Whether they still come, or are about to.
    fn check(&mut self) -> Result<()>;
    fn hide(&mut self);
    fn lock(&mut self);
    /// Whether it is locked, and whether it is on the Mac's screen.
    fn state(&self) -> (bool, bool);
    fn show_login_window(&mut self);
    /// Whether macOS lets it record the screen, and use the keyboard and the mouse.
    fn allowed(&self) -> (bool, bool);
    /// Asks the person at the desktop whether `name` may have the Mac.
    fn ask(&self, name: &str, withdrawn: Arc<AtomicBool>, answer: Box<dyn FnOnce(bool) + Send>);
    fn type_pin(&self, pin: Pin);
    /// What macOS asks an administrator right now.
    fn prompt(&self) -> Option<Prompt>;
    /// Types the PIN into the prompt with this number. `failed` is for a prompt that doesn't take it.
    fn confirm(&self, prompt: u32, pin: Pin, failed: Box<dyn FnOnce() + Send>);
    fn dismiss(&self, prompt: u32);
    /// The client has seen a picture of this monitor.
    fn seen(&mut self, monitor: usize);
    /// The pictures that come may take this many bits per second, all monitors together.
    fn set_bitrate(&mut self, bitrate: u32);
    fn input(&mut self, message: &ToAgent);
    /// The client's end of a device, with the bytes of the message. What the desktop says goes to `to` with the
    /// `permit`, until it is hidden.
    fn device(&mut self, message: ToAgent, bytes: Vec<u8>, permit: u32, to: &Outgoing);
}

const TICK: Duration = Duration::from_millis(50);
/// How often the state of the desktop is looked at, in ticks.
const LOOK: u32 = 4;
/// How long a picture that doesn't start, or stops, is tried again. The displays change while a desktop comes back to
/// the screen.
const TRIES: Duration = Duration::from_secs(9);
const TRY_AGAIN: Duration = Duration::from_millis(500);

enum Event {
    Manager(Option<UnboundedSender<(control::FromAgent, Vec<u8>)>>),
    Orders(control::ToAgent),
    Service(Option<Outgoing>),
    Says(ToAgent, Vec<u8>),
    Answer { ask: u32, yes: bool },
    CantConfirm { prompt: u32 },
}

struct Agent<D> {
    desktop: D,
    events: UnboundedSender<Event>,
    manager: Option<UnboundedSender<(control::FromAgent, Vec<u8>)>>,
    service: Option<Outgoing>,
    permit: Option<u32>,
    wanted: Option<Wanted>,
    shown: bool,
    /// It was shown, and is maybe not locked since.
    open: bool,
    /// When the pictures failed first and last.
    failed: Option<(Instant, Instant)>,
    /// What the manager knows.
    state: Option<(bool, bool)>,
    prompt: Option<Prompt>,
    asking: Option<(u32, Arc<AtomicBool>)>,
}

impl<D: Desktop> Agent<D> {
    fn handle(&mut self, event: Event) {
        match event {
            Event::Manager(Some(manager)) => {
                self.manager = Some(manager);
                (self.state, self.prompt) = (None, None);
                self.look();
            }
            Event::Manager(None) => {
                self.manager = None;
                self.stop_asking();
                self.withdraw();
                if std::mem::take(&mut self.open) {
                    warn!("the manager is gone: locking the desktop");
                    self.desktop.lock();
                }
            }
            Event::Service(service) => {
                self.service = service;
                self.hide();
                self.wanted = None;
            }
            Event::Orders(order) => self.order(order),
            Event::Says(message, bytes) => match message {
                ToAgent::Show { show, permit, monitors, keyboard, fingers, bitrate } => {
                    self.wanted = Some(Wanted { show, permit, monitors, keyboard, fingers, bitrate });
                    self.failed = None;
                    self.shown = false;
                    self.show();
                }
                ToAgent::Hide => {
                    self.wanted = None;
                    self.hide();
                }
                ToAgent::Seen { monitor } => self.desktop.seen(monitor.into()),
                ToAgent::Bitrate { bitrate } => {
                    if let Some(wanted) = &mut self.wanted {
                        wanted.bitrate = bitrate;
                        self.desktop.set_bitrate(bitrate);
                    }
                }
                _ if !self.shown => {}
                ToAgent::Sound | ToAgent::Clipboard(_) | ToAgent::Microphone { .. } | ToAgent::Camera { .. } | ToAgent::Drives | ToAgent::Printers | ToAgent::Worked { .. } | ToAgent::Authenticator | ToAgent::Authenticated { .. } => {
                    if let (Some(permit), Some(service)) = (self.permit, &self.service) {
                        self.desktop.device(message, bytes, permit, service);
                    }
                }
                input => self.desktop.input(&input),
            },
            Event::Answer { ask, yes } => {
                if self.asking.take_if(|(now, _)| *now == ask).is_some() {
                    self.report(control::FromAgent::Answer { ask, yes });
                }
            }
            Event::CantConfirm { prompt } => self.report(control::FromAgent::CantConfirm { prompt }),
        }
    }

    fn order(&mut self, order: control::ToAgent) {
        info!(?order, "the manager wants");
        match order {
            control::ToAgent::Permit { permit } => {
                self.hide();
                self.permit = Some(permit);
                self.show();
            }
            control::ToAgent::Withdraw => self.withdraw(),
            control::ToAgent::Lock => {
                self.withdraw();
                self.open = false;
                self.desktop.lock();
            }
            control::ToAgent::ShowLoginWindow => {
                self.withdraw();
                self.desktop.show_login_window();
            }
            control::ToAgent::Ask { ask, name } => {
                self.stop_asking();
                let withdrawn = Arc::new(AtomicBool::new(false));
                self.asking = Some((ask, Arc::clone(&withdrawn)));
                let events = self.events.clone();
                let answer = move |yes| drop(events.send(Event::Answer { ask, yes }));
                self.desktop.ask(&name, withdrawn, Box::new(answer));
            }
            control::ToAgent::StopAsking => self.stop_asking(),
            control::ToAgent::TypePin { pin } => self.desktop.type_pin(pin),
            control::ToAgent::Confirm { prompt, pin } => {
                let events = self.events.clone();
                self.desktop.confirm(prompt, pin, Box::new(move || drop(events.send(Event::CantConfirm { prompt }))));
            }
            control::ToAgent::Dismiss { prompt } => self.desktop.dismiss(prompt),
            control::ToAgent::Check { ask } => {
                let (screen, input) = self.desktop.allowed();
                self.report(control::FromAgent::Checked { ask, screen, input });
            }
        }
    }

    fn report(&self, message: control::FromAgent) {
        if let Some(manager) = &self.manager {
            let _ = manager.send((message, Vec::new()));
        }
    }

    fn stop_asking(&mut self) {
        if let Some((_, withdrawn)) = self.asking.take() {
            withdrawn.store(true, Ordering::Relaxed);
        }
    }

    fn withdraw(&mut self) {
        self.permit = None;
        self.hide();
    }

    fn hide(&mut self) {
        self.shown = false;
        self.failed = None;
        self.desktop.hide();
    }

    /// Shows the desktop if both of them want the same.
    fn show(&mut self) {
        let (Some(wanted), Some(service)) = (&self.wanted, &self.service) else { return };
        if self.shown || self.permit != Some(wanted.permit) {
            return;
        }
        info!(?wanted, "showing the desktop");
        (self.shown, self.open) = (true, true);
        self.desktop.show(wanted, service);
    }

    fn look(&mut self) {
        let state = self.desktop.state();
        let (locked, on_screen) = state;
        if !self.shown && (locked || !on_screen) {
            self.open = false;
        }
        if self.state != Some(state) {
            self.state = Some(state);
            self.report(control::FromAgent::State { locked, on_screen });
        }
        let prompt = self.desktop.prompt();
        if self.prompt != prompt {
            self.prompt.clone_from(&prompt);
            self.report(control::FromAgent::Prompt(prompt));
        }
    }

    /// The pictures go on, or start again, or it is clear that they don't.
    fn check(&mut self) {
        let (true, Some(wanted), Some(service)) = (self.shown, &self.wanted, &self.service) else { return };
        let now = Instant::now();
        if self.failed.is_some_and(|(_, last)| now - last < TRY_AGAIN) {
            return;
        }
        let Err(error) = self.desktop.check() else { return };
        // One from long ago is over: the pictures came again since.
        let since = self.failed.filter(|(_, last)| now - *last < TRIES).map_or(now, |(since, _)| since);
        let reason = format!("{error:#}");
        warn!(reason, "the desktop can't be shown");
        if now - since > TRIES {
            let _ = service.send((FromAgent::Failed { show: wanted.show, reason }, Vec::new()));
            self.wanted = None;
            return self.hide();
        }
        self.failed = Some((since, now));
        self.desktop.show(wanted, service);
    }
}

/// Keeps a connection to the program at `path` that runs as `uid`. `event` gets the way to it, and None at the end.
async fn keep<In, Out>(
    path: &Path,
    uid: u32,
    hello: Out,
    events: &UnboundedSender<Event>,
    here: impl Fn(Option<UnboundedSender<(Out, Vec<u8>)>>) -> Event,
    says: impl Fn(In, Vec<u8>) -> Event,
) where
    In: serde::de::DeserializeOwned,
    Out: serde::Serialize + Clone,
{
    loop {
        let end: Result<()> = async {
            let peer = UnixStream::connect(path).await?;
            let runs_as = peer.peer_cred()?.uid();
            ensure!(runs_as == uid, "it runs as user {runs_as}, not {uid}");
            let (mut from, mut to) = peer.into_split();
            let (out, mut messages): (_, UnboundedReceiver<(Out, Vec<u8>)>) = unbounded_channel();
            link::write(&mut to, &hello, &[]).await?;
            info!(path = %path.display(), "connected");
            let _ = events.send(here(Some(out)));
            // On its own, so that a picture on its way doesn't hold up the input.
            let writes = async {
                while let Some((message, bytes)) = messages.recv().await {
                    link::write(&mut to, &message, &bytes).await?;
                }
                Ok(())
            };
            let reads = async {
                loop {
                    let (message, bytes) = link::read(&mut from).await?;
                    let _ = events.send(says(message, bytes));
                }
            };
            let end = tokio::select! { end = reads => end, end = writes => end };
            let _ = events.send(here(None));
            end
        }
        .await;
        if let Err(error) = end {
            tracing::debug!(path = %path.display(), error = format!("{error:#}"), "no connection");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Serves the manager, which runs as the user `manager`, and the connection service. Doesn't end.
pub async fn run(places: &Places, manager: u32, service: u32, desktop: impl Desktop) {
    let (events, mut received) = unbounded_channel();
    let mut agent = Agent {
        desktop,
        events: events.clone(),
        manager: None,
        service: None,
        permit: None,
        wanted: None,
        shown: false,
        open: false,
        failed: None,
        state: None,
        prompt: None,
        asking: None,
    };
    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ticked = 0_u32;
    let handles = async {
        loop {
            tokio::select! {
                Some(event) = received.recv() => agent.handle(event),
                _ = ticks.tick() => {
                    ticked = ticked.wrapping_add(1);
                    if ticked % LOOK == 0 {
                        agent.look();
                    }
                    agent.check();
                }
            }
        }
    };
    let (agents, desktops) = (places.agents(), places.desktops());
    let hello = control::FromAgent::Hello { version: control::VERSION };
    tokio::join!(
        handles,
        keep(&agents, manager, hello, &events, Event::Manager, |order, _| Event::Orders(order)),
        keep(&desktops, service, FromAgent::Hello { version: link::VERSION }, &events, Event::Service, Event::Says),
    );
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    #[derive(Clone)]
    struct Fake {
        did: Rc<RefCell<Vec<&'static str>>>,
        works: bool,
    }

    impl Fake {
        fn note(&self, what: &'static str) {
            self.did.borrow_mut().push(what);
        }
    }

    impl Desktop for Fake {
        fn show(&mut self, _: &Wanted, _: &Outgoing) {
            self.note("show");
        }
        fn check(&mut self) -> Result<()> {
            ensure!(self.works, "no screen");
            Ok(())
        }
        fn hide(&mut self) {
            if self.did.borrow().last() == Some(&"show") {
                self.note("hide");
            }
        }
        fn lock(&mut self) {
            self.note("lock");
        }
        fn state(&self) -> (bool, bool) {
            (false, true)
        }
        fn show_login_window(&mut self) {
            self.note("login window");
        }
        fn allowed(&self) -> (bool, bool) {
            (true, true)
        }
        fn ask(&self, _: &str, _: Arc<AtomicBool>, answer: Box<dyn FnOnce(bool) + Send>) {
            answer(true);
        }
        fn type_pin(&self, _: Pin) {
            self.note("pin");
        }
        fn prompt(&self) -> Option<Prompt> {
            self.did.borrow().contains(&"show").then(|| Prompt { number: 7, what: "?".into() })
        }
        fn confirm(&self, _: u32, _: Pin, failed: Box<dyn FnOnce() + Send>) {
            failed();
        }
        fn dismiss(&self, _: u32) {}
        fn seen(&mut self, _: usize) {}
        fn set_bitrate(&mut self, _: u32) {}
        fn input(&mut self, _: &ToAgent) {
            self.note("input");
        }
        fn device(&mut self, _: ToAgent, _: Vec<u8>, permit: u32, _: &Outgoing) {
            assert_eq!(permit, 5);
            self.note("device");
        }
    }

    struct Setup {
        agent: Agent<Fake>,
        did: Rc<RefCell<Vec<&'static str>>>,
        service: UnboundedReceiver<(FromAgent, Vec<u8>)>,
        manager: UnboundedReceiver<(control::FromAgent, Vec<u8>)>,
        events: UnboundedReceiver<Event>,
    }

    fn setup(works: bool) -> Setup {
        let did = Rc::new(RefCell::new(Vec::new()));
        let (events, received) = unbounded_channel();
        let mut agent = Agent {
            desktop: Fake { did: Rc::clone(&did), works },
            events,
            manager: None,
            service: None,
            permit: None,
            wanted: None,
            shown: false,
            open: false,
            failed: None,
            state: None,
            prompt: None,
            asking: None,
        };
        let ((to_service, service), (to_manager, manager)) = (unbounded_channel(), unbounded_channel());
        agent.handle(Event::Manager(Some(to_manager)));
        agent.handle(Event::Service(Some(to_service)));
        Setup { agent, did, service, manager, events: received }
    }

    fn show(permit: u32) -> Event {
        let monitors = vec![Monitor { left: 0, top: 0, width: 800, height: 600 }];
        says(ToAgent::Show { show: 1, permit, monitors, keyboard: Keyboard::default(), fingers: 0, bitrate: 1 })
    }

    fn says(message: ToAgent) -> Event {
        Event::Says(message, Vec::new())
    }

    const INPUT: ToAgent = ToAgent::Move { x: 1, y: 1 };

    #[tokio::test]
    async fn nothing_is_shown_without_the_permit() {
        let mut s = setup(true);
        s.agent.handle(show(5));
        s.agent.handle(says(INPUT));
        s.agent.handle(says(ToAgent::Sound));
        s.agent.handle(Event::Orders(control::ToAgent::Permit { permit: 4 }));
        assert!(s.did.borrow().is_empty());
        // Whichever comes first.
        s.agent.handle(Event::Orders(control::ToAgent::Permit { permit: 5 }));
        s.agent.handle(says(INPUT));
        s.agent.handle(says(ToAgent::Sound));
        s.agent.handle(Event::Orders(control::ToAgent::Withdraw));
        s.agent.handle(says(INPUT));
        s.agent.handle(says(ToAgent::Sound));
        s.agent.handle(show(5));
        assert_eq!(*s.did.borrow(), ["show", "input", "device"]);
    }

    #[tokio::test]
    async fn a_desktop_that_was_shown_is_locked_when_the_manager_goes() {
        let mut s = setup(true);
        s.agent.handle(Event::Manager(None));
        assert!(s.did.borrow().is_empty());
        s.agent.handle(Event::Orders(control::ToAgent::Permit { permit: 1 }));
        s.agent.handle(show(1));
        s.agent.handle(Event::Manager(None));
        s.agent.handle(Event::Manager(None));
        assert_eq!(*s.did.borrow(), ["show", "hide", "lock"]);
    }

    #[tokio::test(start_paused = true)]
    async fn pictures_that_don_t_start_are_tried_again_for_a_while() {
        let mut s = setup(false);
        s.agent.handle(Event::Orders(control::ToAgent::Permit { permit: 1 }));
        s.agent.handle(show(1));
        for _ in 0..300 {
            tokio::time::advance(TICK).await;
            s.agent.check();
        }
        assert!((15..25).contains(&s.did.borrow().len()));
        assert_eq!(s.service.try_recv().unwrap().0, FromAgent::Failed { show: 1, reason: "no screen".into() });
        assert!(s.service.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_failure_from_long_ago_doesn_t_count() {
        let mut s = setup(false);
        s.agent.handle(Event::Orders(control::ToAgent::Permit { permit: 1 }));
        s.agent.handle(show(1));
        for works in [false, true, false] {
            s.agent.desktop.works = works;
            for _ in 0..100 {
                tokio::time::advance(TICK * 2).await;
                s.agent.check();
                if !works {
                    break;
                }
            }
        }
        assert!(s.service.try_recv().is_err());
    }

    #[tokio::test]
    async fn the_manager_hears_the_state_and_the_answer() {
        let mut s = setup(true);
        s.agent.look();
        s.agent.handle(Event::Orders(control::ToAgent::Ask { ask: 3, name: "Bob".into() }));
        let answer = s.events.try_recv().unwrap();
        s.agent.handle(answer);
        assert_eq!(s.manager.try_recv().unwrap().0, control::FromAgent::State { locked: false, on_screen: true });
        assert_eq!(s.manager.try_recv().unwrap().0, control::FromAgent::Answer { ask: 3, yes: true });
        assert!(s.manager.try_recv().is_err());
    }
    #[tokio::test]
    async fn the_manager_hears_of_a_prompt_and_of_one_that_takes_no_pin() {
        let mut s = setup(true);
        s.agent.handle(Event::Orders(control::ToAgent::Permit { permit: 1 }));
        s.agent.handle(show(1));
        for _ in 0..3 {
            s.agent.look();
        }
        let pin = Pin("123456".into());
        s.agent.handle(Event::Orders(control::ToAgent::Confirm { prompt: 7, pin }));
        let failed = s.events.try_recv().unwrap();
        s.agent.handle(failed);
        let heard: Vec<_> = std::iter::from_fn(|| s.manager.try_recv().ok()).map(|(message, _)| message).collect();
        let prompt = control::FromAgent::Prompt(Some(Prompt { number: 7, what: "?".into() }));
        assert_eq!(heard[1..], [prompt, control::FromAgent::CantConfirm { prompt: 7 }]);
    }
}
