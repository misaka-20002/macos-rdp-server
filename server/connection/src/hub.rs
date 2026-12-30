//! All clients and all agents, and the manager between them. Everything that happens is handled here, one after the other.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};
use ironrdp_server::{ErrorInfoDisconnectHandle, KeyboardEvent, MouseEvent};
use link::control::{self, Choice, FromService, Reason, ToService};
use link::{FromAgent, Keyboard};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tracing::{info, warn};

use crate::devices::{self, Agent, Devices};
use crate::domain::Checker;
use crate::graphics::Graphics;
use crate::stage::{Shows, Stage};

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
    Keyboard(Keyboard),
    /// It can show pictures.
    Ready(Graphics),
    /// The size of its window.
    Window((u16, u16)),
    Seen { number: u32, silent: bool },
    Key(KeyboardEvent),
    Mouse(MouseEvent),
    TouchScreen { fingers: u16 },
    Touch(Vec<link::Finger>),
    Device(devices::Event),
    Left,
}

struct Client {
    who: Who,
    end: ErrorInfoDisconnectHandle,
    keyboard: Keyboard,
    fingers: u16,
    devices: Rc<RefCell<Devices>>,
    /// Once it can show pictures, and until it is told to leave.
    stage: Option<Stage<Graphics>>,
}

pub struct Hub {
    checker: Checker,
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
    pub fn new(checker: Checker) -> Self {
        Self { checker, clients: HashMap::new(), agents: HashMap::new(), manager: None, shows: Shows::default() }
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
                    if client.stage.is_some() {
                        self.came(*id, client);
                    }
                }
            }
            Event::Manager(message) => self.manager_says(message),
            Event::ManagerGone => {
                warn!("the manager is gone");
                self.manager = None;
                for stage in self.clients.values_mut().filter_map(|client| client.stage.as_mut()) {
                    stage.show_page(None);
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
                if let Some(stage) = self.stage(client) {
                    info!(client, ?page, "a page");
                    stage.show_page(Some(page));
                }
            }
            ToService::Desktop { client, uid, permit } => {
                let agent = self.agents.get(&uid).cloned();
                if let Some(stage) = self.stage(client) {
                    info!(client, uid, permit, agent = agent.is_some(), "a desktop");
                    stage.show_desktop(uid, permit, agent);
                }
            }
            ToService::End { client, reason } => {
                if let Some(ended) = self.clients.get_mut(&client) {
                    info!(client, ?reason, "the client has to leave");
                    if let Some(mut stage) = ended.stage.take() {
                        stage.leave_desktop();
                    }
                    let _ = ended.end.disconnect(code(reason));
                }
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

    fn stage(&mut self, client: u32) -> Option<&mut Stage<Graphics>> {
        self.clients.get_mut(&client)?.stage.as_mut()
    }

    fn client(&mut self, id: u32, event: FromClient) {
        if let FromClient::Connects { who, end } = event {
            self.clients.insert(id, Client { who, end, keyboard: Keyboard::default(), fingers: 0, devices: Rc::default(), stage: None });
            return;
        }
        let Some(client) = self.clients.get_mut(&id) else { return };
        let chosen: Option<Choice> = match event {
            FromClient::Keyboard(keyboard) => {
                client.keyboard = keyboard;
                None
            }
            FromClient::Ready(graphics) => {
                let (size, shows) = (graphics.client_size(), self.shows.clone());
                let stage = Stage::new(graphics, size, client.keyboard, client.fingers, Rc::clone(&client.devices), shows);
                client.stage = Some(stage);
                let client = &self.clients[&id];
                self.came(id, client);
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
                FromClient::Window(size) => {
                    stage.window_changes(size);
                    None
                }
                FromClient::Seen { number, silent } => {
                    stage.seen(number, silent);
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
