//! The manager: it knows who uses the Mac ([`turns`]), and has desktops opened, shown and locked. It runs as root, has
//! nothing to do with the network, and never sees a picture or a key.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Context as _, Result};
use link::control::{self, FromAgent, FromService, FromSettings, Pin, Places, ToAgent, ToService, ToSettings};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;
use tracing::{info, warn};

pub mod check;
pub mod turns;

use check::{Account, Known, Permissions, Service, System};
use turns::{Event, Facts, Order, Person, Screen, Turns};

/// How long the parts may take to answer a check.
pub const CHECK_TIME: Duration = Duration::from_secs(20);

/// The login card in its reader. Dropping it takes it out.
pub trait Card {
    /// A new one each time. What the last one opened is closed.
    fn pin(&self) -> Pin;
    /// Whether macOS has read who it belongs to.
    fn was_read(&self) -> bool;
    /// Whether macOS gave it the PIN that is right now.
    fn was_opened(&self) -> bool;
    /// How many wrong PINs macOS gave it.
    fn refusals(&self) -> u8;
}

/// What the manager is about.
#[async_trait::async_trait(?Send)]
pub trait Mac: Facts + Send + Sync + 'static {
    /// None if macOS doesn't say.
    fn screen(&self) -> Option<Screen>;
    /// Whose client `name`@`realm` is, if they may log on. May take a moment.
    fn person(&self, name: &[String], realm: &str) -> Result<Person>;
    /// Whether that is the connection service.
    fn is_service(&self, peer: &UnixStream) -> bool;
    /// The user of an agent, if it is one.
    fn agent(&self, peer: &UnixStream) -> Option<u32>;
    /// Puts the person's card into the reader.
    async fn insert_card(&self, person: &Person) -> Result<Box<dyn Card + Send>>;
    /// Whether the user at the other end may see what a check finds.
    fn may_check(&self, peer: &UnixStream) -> bool;
    /// For a check. May take a moment.
    fn look(&self) -> (Result<Vec<Account>>, System);
    fn start_agent(&self, uid: u32);
    fn end_session(&self, uid: u32);
}

struct Shared<M>(Arc<M>);

impl<M: Mac> Facts for Shared<M> {
    fn has_card(&self, uid: u32) -> bool {
        self.0.has_card(uid)
    }
    fn has_desktop(&self, uid: u32) -> bool {
        self.0.has_desktop(uid)
    }
    fn may_confirm(&self, uid: u32) -> bool {
        self.0.may_confirm(uid)
    }
}

/// What reaches the manager, with the connection that it came on.
enum Heard {
    Service(u64, UnboundedSender<ToService>),
    Agent(u64, u32, UnboundedSender<ToAgent>),
    ServiceSays(u64, FromService),
    /// Who a client is, for the service that asked.
    Knows(u64, u32, Result<Person, String>),
    AgentSays(u64, FromAgent),
    Gone(u64),
    Card(Result<Box<dyn Card + Send>>, u64),
    /// Someone wants a check.
    Check(UnboundedSender<ToSettings>),
    Looked(u32, Result<Vec<Account>>, System),
}

/// A check that waits for the parts.
struct Check {
    ask: u32,
    to: UnboundedSender<ToSettings>,
    end: Instant,
    looked: Option<(Result<Vec<Account>, String>, System)>,
    /// None if there was no connection service.
    service: Option<Service>,
    agents: BTreeMap<u32, Option<Permissions>>,
}

impl Check {
    fn is_complete(&self) -> bool {
        self.looked.is_some()
            && !matches!(self.service, Some(Service::Silent))
            && self.agents.values().all(Option::is_some)
    }
}

const TICK: Duration = Duration::from_millis(100);
/// How often the screen is looked at, in ticks. macOS tells only programs in a login session about it.
const LOOK: u32 = 2;

struct Manager<M> {
    mac: Arc<M>,
    turns: Turns<Shared<M>>,
    heard: UnboundedSender<Heard>,
    service: Option<(u64, UnboundedSender<ToService>)>,
    agents: HashMap<u64, (u32, UnboundedSender<ToAgent>)>,
    card: Option<Box<dyn Card + Send>>,
    /// Counts the cards, so that one that comes too late doesn't stay.
    cards: u64,
    was_read: bool,
    was_opened: bool,
    refusals: u8,
    checks: Vec<Check>,
    /// Counts them.
    asked: u32,
    /// Why the connection service ended at its last start.
    cant_start: Option<String>,
}

impl<M: Mac> Manager<M> {
    fn hears(&mut self, heard: Heard) {
        match heard {
            Heard::Service(link, to) => {
                if self.service.replace((link, to)).is_some() {
                    self.happens(Event::ServiceGone);
                }
                self.cant_start = None;
                info!("the connection service is there");
            }
            Heard::Agent(link, uid, to) => {
                info!(uid, "an agent is there");
                // The newer one counts.
                let before = self.agents.len();
                self.agents.retain(|_, (other, _)| *other != uid);
                if self.agents.len() < before {
                    self.happens(Event::AgentGone { uid });
                }
                self.agents.insert(link, (uid, to));
            }
            Heard::ServiceSays(link, message) => {
                if self.service.as_ref().is_some_and(|(now, _)| *now == link) {
                    self.service_says(link, message);
                }
            }
            Heard::AgentSays(link, message) => {
                if let Some((uid, _)) = self.agents.get(&link) {
                    let uid = *uid;
                    if let FromAgent::Checked { ask, screen, input } = message {
                        if let Some(check) = self.checks.iter_mut().find(|check| check.ask == ask) {
                            check.agents.insert(uid, Some(Permissions { screen, input }));
                        }
                        return;
                    }
                    self.happens(Event::Agent { uid, message });
                }
            }
            Heard::Gone(link) => {
                if let Some((uid, _)) = self.agents.remove(&link) {
                    self.happens(Event::AgentGone { uid });
                } else if self.service.take_if(|(now, _)| *now == link).is_some() {
                    warn!("the connection service is gone");
                    self.happens(Event::ServiceGone);
                }
            }
            // Another connection service counts its clients from the beginning.
            Heard::Knows(link, client, person) => {
                if self.service.as_ref().is_some_and(|(now, _)| *now == link) {
                    self.happens(Event::Knows { client, person });
                }
            }
            Heard::Check(to) => self.check(to),
            Heard::Looked(ask, accounts, system) => {
                if let Some(check) = self.checks.iter_mut().find(|check| check.ask == ask) {
                    check.looked = Some((accounts.map_err(|error| format!("{error:#}")), system));
                }
            }
            Heard::Card(_, number) if number != self.cards => {}
            Heard::Card(Ok(card), _) => {
                (self.was_read, self.was_opened, self.refusals) = (false, false, 0);
                self.card = Some(card);
            }
            Heard::Card(Err(error), _) => {
                warn!(error = format!("{error:#}"), "can't put the login card in");
                self.happens(Event::CardFailed);
            }
        }
    }

    fn check(&mut self, to: UnboundedSender<ToSettings>) {
        self.asked += 1;
        let ask = self.asked;
        if let Some((_, service)) = &self.service {
            let _ = service.send(ToService::Check { ask });
        }
        for (_, agent) in self.agents.values() {
            let _ = agent.send(ToAgent::Check { ask });
        }
        self.checks.push(Check {
            ask,
            to,
            end: Instant::now() + CHECK_TIME,
            looked: None,
            service: self.service.as_ref().map(|_| Service::Silent),
            agents: self.agents.values().map(|(uid, _)| (*uid, None)).collect(),
        });
        let (mac, heard) = (Arc::clone(&self.mac), self.heard.clone());
        tokio::task::spawn_blocking(move || {
            let (accounts, system) = mac.look();
            let _ = heard.send(Heard::Looked(ask, accounts, system));
        });
    }

    /// Answers the checks that have everything, or have waited long enough.
    fn end_checks(&mut self) {
        let now = Instant::now();
        let done = |check: &mut Check| check.is_complete() || now > check.end;
        for check in self.checks.extract_if(.., done) {
            let (accounts, system) =
                check.looked.unwrap_or_else(|| (Err("macOS doesn't answer".to_owned()), System::default()));
            let known = Known {
                service: check.service,
                cant_start: self.cant_start.clone(),
                accounts,
                system,
                agents: check.agents,
            };
            let _ = check.to.send(ToSettings::Checked(check::findings(&known)));
        }
    }

    fn service_says(&mut self, link: u64, message: FromService) {
        match message {
            FromService::CantStart { reason } => {
                warn!(reason, "the connection service can't start");
                self.cant_start = Some(reason);
                return;
            }
            FromService::Checked { ask, domain } => {
                if let Some(check) = self.checks.iter_mut().find(|check| check.ask == ask) {
                    check.service = Some(Service::Says(domain));
                }
                return;
            }
            _ => {}
        }
        if let FromService::Came { client, ref name, ref realm } = message {
            let (mac, heard, name, realm) = (Arc::clone(&self.mac), self.heard.clone(), name.clone(), realm.clone());
            tokio::task::spawn_blocking(move || {
                let person = mac.person(&name, &realm);
                if let Err(error) = &person {
                    warn!(client, error = format!("{error:#}"), "logged on, but may not have a session");
                }
                let user = format!("{}@{realm}", name.join("/"));
                let _ = heard.send(Heard::Knows(link, client, person.map_err(|_| user)));
            });
        }
        self.happens(Event::Service(message));
    }

    fn happens(&mut self, event: Event) {
        for order in self.turns.handle(Instant::now(), event) {
            self.does(order);
        }
    }

    fn does(&mut self, order: Order) {
        match order {
            Order::Service(message) => {
                if let Some((_, service)) = &self.service {
                    let _ = service.send(message);
                }
            }
            Order::Agent { uid, order } => self.tell(uid, order),
            Order::TypePin { uid } => {
                if let Some(pin) = self.card.as_ref().map(|card| card.pin()) {
                    self.tell(uid, ToAgent::TypePin { pin });
                }
            }
            Order::Confirm { uid, prompt } => {
                if let Some(pin) = self.card.as_ref().map(|card| card.pin()) {
                    self.tell(uid, ToAgent::Confirm { prompt, pin });
                }
            }
            Order::InsertCard(person) => {
                info!(account = person.account, "putting the login card in");
                self.cards += 1;
                self.card = None;
                let (mac, heard, number) = (Arc::clone(&self.mac), self.heard.clone(), self.cards);
                tokio::task::spawn_local(async move {
                    let card = mac.insert_card(&person).await;
                    let _ = heard.send(Heard::Card(card, number));
                });
            }
            Order::CloseCard => {
                if let Some(card) = &self.card {
                    info!("the login card stays in, with another PIN");
                    drop(card.pin());
                }
            }
            Order::TakeCardOut => {
                self.cards += 1;
                self.card = None;
            }
            Order::StartAgent { uid } => {
                let mac = Arc::clone(&self.mac);
                tokio::task::spawn_blocking(move || mac.start_agent(uid));
            }
            Order::EndSession { uid } => {
                let mac = Arc::clone(&self.mac);
                tokio::task::spawn_blocking(move || mac.end_session(uid));
            }
        }
    }

    fn tell(&self, uid: u32, order: ToAgent) {
        if let Some((_, agent)) = self.agents.values().find(|(other, _)| *other == uid) {
            info!(uid, ?order, "to an agent");
            let _ = agent.send(order);
        }
    }

    /// What macOS did with the card since the last time.
    fn look_at_card(&mut self) {
        let Some(card) = &self.card else { return };
        let (read, opened, refusals) = (card.was_read(), card.was_opened(), card.refusals());
        if read && !std::mem::replace(&mut self.was_read, true) {
            self.happens(Event::CardRead);
        }
        if refusals > std::mem::replace(&mut self.refusals, refusals) {
            self.happens(Event::CardRefused);
        }
        if !std::mem::replace(&mut self.was_opened, opened) && opened {
            self.happens(Event::CardOpened);
        }
    }
}

/// Carries the messages of one connection until it ends.
async fn carry<In, Out>(
    peer: UnixStream,
    mut out: UnboundedReceiver<Out>,
    version: impl Fn(&In) -> Option<u32>,
    mut hears: impl FnMut(In),
) -> Result<()>
where
    In: serde::de::DeserializeOwned,
    Out: serde::Serialize,
{
    let (mut from, mut to) = peer.into_split();
    let hello = tokio::time::timeout(Duration::from_secs(5), link::read(&mut from)).await.context("it says nothing")??;
    let version = version(&hello.0).context("it doesn't say hello")?;
    ensure!(version == control::VERSION, "it has version {version} of the messages, not {}", control::VERSION);
    let reads = async {
        loop {
            hears(link::read(&mut from).await?.0);
        }
    };
    let writes = async {
        while let Some(message) = out.recv().await {
            link::write(&mut to, &message, &[]).await?;
        }
        anyhow::Ok(())
    };
    tokio::select! { end = reads => end, end = writes => end }
}

fn listen(path: &std::path::Path) -> Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).with_context(|| path.display().to_string())?;
    // Who is there is checked for each connection.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

/// Runs the manager. Its sockets are at `places`, in a folder that only root may change.
pub async fn run(mac: impl Mac, places: &Places) -> Result<()> {
    let mac = Arc::new(mac);
    let (services, agents, settings) =
        (listen(&places.service())?, listen(&places.agents())?, listen(&places.settings())?);
    let (heard, mut hears) = unbounded_channel();
    let mut manager = Manager {
        turns: Turns::new(Shared(Arc::clone(&mac))),
        mac: Arc::clone(&mac),
        heard: heard.clone(),
        service: None,
        agents: HashMap::new(),
        card: None,
        cards: 0,
        was_read: false,
        was_opened: false,
        refusals: 0,
        checks: Vec::new(),
        asked: 0,
        cant_start: None,
    };
    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (mut ticked, mut links) = (0_u32, 0_u64);
    info!("the manager runs");
    loop {
        tokio::select! {
            Some(message) = hears.recv() => manager.hears(message),
            _ = ticks.tick() => {
                if ticked % LOOK == 0 {
                    if let Some(screen) = mac.screen() {
                        manager.happens(Event::Screen(screen));
                    }
                }
                ticked = ticked.wrapping_add(1);
                manager.look_at_card();
                manager.happens(Event::Tick);
                manager.end_checks();
            }
            Ok((peer, _)) = settings.accept() => {
                if !mac.may_check(&peer) {
                    warn!(uid = ?peer.peer_cred().map(|peer| peer.uid()).ok(), "refused a check: not an administrator");
                    continue;
                }
                let (heard, (to, out)) = (heard.clone(), unbounded_channel());
                tokio::task::spawn_local(async move {
                    let version = |hello: &FromSettings| match hello {
                        FromSettings::Hello { version } => Some(*version),
                        FromSettings::Check => None,
                    };
                    let hears = |message| {
                        if message == FromSettings::Check {
                            let _ = heard.send(Heard::Check(to.clone()));
                        }
                    };
                    let _ = carry(peer, out, version, hears).await;
                });
            }
            Ok((peer, _)) = services.accept() => {
                if !mac.is_service(&peer) {
                    warn!(uid = ?peer.peer_cred().map(|peer| peer.uid()).ok(), "refused a program that isn't the connection service");
                    continue;
                }
                links += 1;
                let (link, heard, (to, out)) = (links, heard.clone(), unbounded_channel());
                let _ = heard.send(Heard::Service(link, to));
                tokio::task::spawn_local(async move {
                    let version = |hello: &FromService| match hello {
                        FromService::Hello { version } => Some(*version),
                        _ => None,
                    };
                    let end = carry(peer, out, version, |message| drop(heard.send(Heard::ServiceSays(link, message)))).await;
                    info!(end = ?end.err().map(|error| error.to_string()), "the connection service hung up");
                    let _ = heard.send(Heard::Gone(link));
                });
            }
            Ok((peer, _)) = agents.accept() => {
                let Some(uid) = mac.agent(&peer) else {
                    warn!(uid = ?peer.peer_cred().map(|peer| peer.uid()).ok(), "refused a program that isn't an agent");
                    continue;
                };
                links += 1;
                let (link, heard, (to, out)) = (links, heard.clone(), unbounded_channel());
                let _ = heard.send(Heard::Agent(link, uid, to));
                tokio::task::spawn_local(async move {
                    let version = |hello: &FromAgent| match hello {
                        FromAgent::Hello { version } => Some(*version),
                        _ => None,
                    };
                    let end = carry(peer, out, version, |message| drop(heard.send(Heard::AgentSays(link, message)))).await;
                    info!(uid, end = ?end.err().map(|error| error.to_string()), "an agent hung up");
                    let _ = heard.send(Heard::Gone(link));
                });
            }
        }
    }
}
