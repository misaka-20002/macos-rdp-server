//! All clients and all agents, and the manager between them. Everything that happens is handled here, one after the other.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode, RdpSpecificCode};
use ironrdp_server::{ErrorInfoDisconnectHandle, KeyboardEvent, MouseEvent};
use link::control::{self, Choice, FromService, Page, Reason, ToService};
use link::{FromAgent, Keyboard};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::oneshot;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::devices::{self, Agent, Devices};
use crate::domain::Checker;
use crate::graphics::Graphics;
use crate::limits::{Limit, Limits, Step, Time};
use crate::monitor_layout::Layout;
use crate::stage::{Shows, Stage};

/// How long the login card may take before the client sees what happens. mstsc gives up after 30 seconds.
const WAITS: Duration = Duration::from_secs(15);

/// How long a client may take until it can show pictures. Without H.264 it never can.
const GRAPHICS_TIME: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 20 });

/// The Kerberos name of a client, and its realm, once it has logged on.
pub type Who = Arc<Mutex<Option<(Vec<String>, String)>>>;

pub enum Event {
    Client(u32, FromClient),
    /// An agent of this user is there.
    AgentCame(u32, Agent),
    Agent(u32, FromAgent, Vec<u8>),
    AgentGone(u32, Agent),
    ManagerCame(UnboundedSender<(FromService, Vec<u8>)>),
    Manager(ToService),
    ManagerGone,
}

pub enum FromClient {
    /// A connection began.
    Connects { who: Who, end: ErrorInfoDisconnectHandle },
    /// Its ticket is good. It waits until this is used or dropped, and its user sees "Configuring remote session".
    LoggedOn(oneshot::Sender<()>),
    Keyboard(Keyboard),
    /// It can show pictures.
    Ready(Graphics),
    /// The size of its window, or its monitors.
    Window(Layout),
    /// `arrived` is when it had got there, if that is known: the client needs time for it after that.
    Seen { number: u32, silent: bool, arrived: Option<Instant> },
    Key(KeyboardEvent),
    Mouse(MouseEvent),
    TouchScreen { fingers: u16 },
    Touch(Vec<link::Finger>),
    Device(devices::Event),
    Left,
}

/// What the manager wants a client to see.
#[derive(Clone)]
enum View {
    Page(Page),
    Desktop { uid: u32, permit: u32 },
    /// It has to leave.
    End(Reason),
}

struct Client {
    who: Who,
    logged_on: bool,
    /// While its desktop is made ready.
    waits: Option<(Instant, oneshot::Sender<()>)>,
    view: Option<View>,
    /// Since when it can be told to leave. Before that, the server would forget it.
    in_session: Option<Instant>,
    time: Time,
    /// It was told.
    ended: bool,
    end: ErrorInfoDisconnectHandle,
    keyboard: Keyboard,
    fingers: u16,
    devices: Rc<RefCell<Devices>>,
    /// Once it can show pictures, and until it is told to leave.
    stage: Option<Stage<Graphics>>,
}

impl Client {
    fn leave(&mut self, why: ErrorInfo) {
        if let Some(mut stage) = self.stage.take() {
            stage.leave_desktop();
        }
        self.ended = true;
        let _ = self.end.disconnect(why);
    }
}

pub struct Hub {
    checker: Checker,
    limits: Limits,
    clients: HashMap<u32, Client>,
    agents: HashMap<u32, Agent>,
    manager: Option<UnboundedSender<(FromService, Vec<u8>)>>,
    shows: Shows,
}

fn code(reason: Reason) -> ErrorInfo {
    ErrorInfo::ProtocolIndependentCode(match reason {
        Reason::TakenOver => ProtocolIndependentCode::DisconnectedByOtherconnection,
        Reason::LoggedOff => ProtocolIndependentCode::LogoffByUser,
        Reason::Closed => ProtocolIndependentCode::RpcInitiatedDisconnectByuser,
        Reason::NoRight => ProtocolIndependentCode::ServerInsufficientPrivileges,
    })
}

impl Hub {
    pub fn new(checker: Checker, limits: Limits) -> Self {
        Self { checker, limits, clients: HashMap::new(), agents: HashMap::new(), manager: None, shows: Shows::default() }
    }

    pub async fn run(mut self, mut events: UnboundedReceiver<Event>) {
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(event) => self.handle(event),
                    None => return,
                },
                _ = ticks.tick() => self.tick(),
            }
        }
    }

    fn tell(&self, message: FromService) {
        if let Some(manager) = &self.manager {
            let _ = manager.send((message, Vec::new()));
        }
    }

    fn tick(&mut self) {
        for (id, client) in &mut self.clients {
            if client.waits.take_if(|(since, _)| since.elapsed() > WAITS).is_some() {
                info!(client = *id, "the desktop takes long: the client sees a page");
            }
            let blind = client.stage.is_none() && !client.ended;
            if blind && client.in_session.is_some_and(|since| since.elapsed() > GRAPHICS_TIME) {
                warn!(client = *id, "the client can't show pictures, and has to leave");
                client.leave(ErrorInfo::RdpSpecificCode(RdpSpecificCode::GraphicsSubsystemFailed));
            }
            let step = client.in_session.filter(|_| !client.ended).and_then(|_| client.time.look(&self.limits));
            match (step, &client.view, &mut client.stage) {
                (Some(Step::End(limit)), ..) => {
                    info!(client = *id, ?limit, "the client's time is up");
                    client.leave(ErrorInfo::ProtocolIndependentCode(match limit {
                        Limit::Idle => ProtocolIndependentCode::IdleTimeout,
                        Limit::Session => ProtocolIndependentCode::LogonTimeout,
                    }));
                }
                (Some(Step::Warn(page)), Some(View::Desktop { .. }), Some(stage)) => stage.show_page(Some(page)),
                _ => {}
            }
            let late = client.stage.as_mut().and_then(Stage::tick);
            if let (Some(permit), Some(manager)) = (late, &self.manager) {
                let _ = manager.send((FromService::NoPicture { client: *id, permit }, Vec::new()));
            }
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Client(id, event) => self.client(id, event),
            Event::AgentCame(uid, agent) => {
                for stage in self.clients.values_mut().filter_map(|client| client.stage.as_mut()) {
                    stage.agent_came(uid, &agent);
                }
                self.agents.insert(uid, agent);
            }
            Event::Agent(uid, message, bytes) => {
                let mut failed = Vec::new();
                for (id, client) in &mut self.clients {
                    let permit = client.stage.as_mut().and_then(|stage| stage.agent_says(uid, &message, &bytes));
                    failed.extend(permit.map(|permit| (*id, permit)));
                }
                for (client, permit) in failed {
                    self.tell(FromService::NoPicture { client, permit });
                }
            }
            // Another one of the same user may be there already.
            Event::AgentGone(uid, agent) => {
                if self.agents.get(&uid).is_some_and(|now| now.same_channel(&agent)) {
                    self.agents.remove(&uid);
                    for stage in self.clients.values_mut().filter_map(|client| client.stage.as_mut()) {
                        stage.agent_gone(uid);
                    }
                }
            }
            Event::ManagerCame(manager) => {
                info!("the manager is there");
                self.manager = Some(manager);
                for (id, client) in &self.clients {
                    if client.logged_on {
                        self.came(*id, client);
                    }
                }
            }
            Event::Manager(message) => self.manager_says(message),
            Event::ManagerGone => {
                warn!("the manager is gone");
                self.manager = None;
                for client in self.clients.values_mut() {
                    (client.waits, client.view) = (None, None);
                    if let Some(stage) = &mut client.stage {
                        stage.show_page(None);
                    }
                }
            }
        }
    }

    fn came(&self, id: u32, client: &Client) {
        if let Some((name, realm)) = client.who.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            self.tell(FromService::Came { client: id, name, realm });
        }
    }

    fn manager_says(&mut self, message: ToService) {
        match message {
            ToService::Page { client, page } => {
                info!(client, ?page, "a page");
                self.view(client, View::Page(page));
            }
            ToService::Desktop { client, uid, permit } => {
                info!(client, uid, permit, agent = self.agents.contains_key(&uid), "a desktop");
                self.view(client, View::Desktop { uid, permit });
            }
            ToService::End { client, reason } => {
                info!(client, ?reason, "the client has to leave");
                self.view(client, View::End(reason));
            }
            ToService::Check { ask } => {
                let (checker, manager) = (self.checker.clone(), self.manager.clone());
                tokio::task::spawn_local(async move {
                    let domain = checker.check().await;
                    let _ = manager.map(|manager| manager.send((FromService::Checked { ask, domain }, Vec::new())));
                });
            }
        }
    }

    fn view(&mut self, id: u32, view: View) {
        let Some(client) = self.clients.get_mut(&id) else { return };
        // There is nothing to see or to choose yet with these.
        if !matches!(view, View::Page(Page::Opening | Page::Switching)) {
            client.waits = None;
        }
        client.view = Some(view);
        self.shows(id);
    }

    /// Shows the client what it should see. One that can't show anything yet comes back to this when it can.
    fn shows(&mut self, id: u32) {
        let Some(client) = self.clients.get_mut(&id).filter(|client| !client.ended) else { return };
        if let (Some(View::End(reason)), Some(_)) = (&client.view, client.in_session) {
            let why = code(*reason);
            return client.leave(why);
        }
        let Some(stage) = &mut client.stage else { return };
        match client.view.clone() {
            _ if self.manager.is_none() => stage.show_page(None),
            None => stage.show_page(Some(Page::Opening)),
            Some(View::Page(page)) => stage.show_page(Some(page)),
            Some(View::Desktop { uid, permit }) => stage.show_desktop(uid, permit, self.agents.get(&uid).cloned()),
            Some(View::End(_)) => {}
        }
    }

    /// The manager hears of a client as soon as it has logged on.
    fn logged_on(&mut self, id: u32) {
        if let Some(client) = self.clients.get_mut(&id).filter(|client| !client.logged_on) {
            client.logged_on = true;
            let client = &self.clients[&id];
            self.came(id, client);
        }
    }

    fn client(&mut self, id: u32, event: FromClient) {
        if let FromClient::Connects { who, end } = event {
            self.clients.insert(id, Client {
                who,
                logged_on: false,
                waits: None,
                view: None,
                in_session: None,
                time: Time::new(),
                ended: false,
                end,
                keyboard: Keyboard::default(),
                fingers: 0,
                devices: Rc::default(),
                stage: None,
            });
            return;
        }
        let Some(client) = self.clients.get_mut(&id) else { return };
        if matches!(event, FromClient::Key(_) | FromClient::Mouse(_) | FromClient::Touch(_)) && client.time.input() {
            // What was pressed was for the warning.
            return self.shows(id);
        }
        let chosen: Option<Choice> = match event {
            FromClient::LoggedOn(go_on) => {
                // Without the manager it sees at once that something is wrong.
                client.waits = self.manager.is_some().then(|| (Instant::now(), go_on));
                self.logged_on(id);
                None
            }
            FromClient::Keyboard(keyboard) => {
                client.keyboard = keyboard;
                client.in_session.get_or_insert_with(Instant::now);
                self.shows(id);
                None
            }
            FromClient::Ready(_) if client.ended => None,
            FromClient::Ready(graphics) => {
                let (window, shows) = (graphics.window(), self.shows.clone());
                let stage = Stage::new(graphics, window, client.keyboard, client.fingers, Rc::clone(&client.devices), shows);
                client.stage = Some(stage);
                self.logged_on(id);
                self.shows(id);
                None
            }
            FromClient::TouchScreen { fingers } => {
                client.fingers = fingers;
                client.stage.iter_mut().for_each(|stage| stage.set_fingers(fingers));
                None
            }
            FromClient::Device(event) => {
                client.devices.borrow_mut().client(event);
                None
            }
            FromClient::Left => {
                if let Some(mut stage) = self.clients.remove(&id).and_then(|client| client.stage) {
                    stage.leave_desktop();
                }
                self.tell(FromService::Left { client: id });
                None
            }
            FromClient::Connects { .. } => None,
            other => client.stage.as_mut().and_then(|stage| match other {
                FromClient::Window(window) => {
                    stage.window_changes(window);
                    None
                }
                FromClient::Seen { number, silent, arrived } => {
                    stage.seen(number, silent, arrived);
                    None
                }
                FromClient::Key(event) => stage.key(&event),
                FromClient::Mouse(event) => stage.mouse(&event),
                FromClient::Touch(fingers) => stage.touch(fingers),
                _ => None,
            }),
        };
        let Some(choice) = chosen else { return };
        info!(client = id, ?choice, "chosen");
        if self.manager.is_some() {
            self.tell(FromService::Chose { client: id, choice });
        } else if choice == Choice::Cancel {
            self.manager_says(ToService::End { client: id, reason: control::Reason::Closed });
        }
    }
}
