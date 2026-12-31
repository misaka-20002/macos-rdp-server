//! The connection service: it has the clients' connections from beginning to end, and speaks RDP. What a client sees
//! comes from here (a page) or from a session agent (a desktop), and can change without the client noticing more than a
//! new picture. The manager decides what that is. This service runs in an account of its own, which can do nothing
//! else than keep the password of the Mac's computer account.
//!
//! See ../docs/main-service-design.zh.md.

use std::net::SocketAddr;
use std::os::fd::AsFd as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{Context as _, Result};
use clap::Parser;
use ironrdp_acceptor::KerberosAuth;
use ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout;
use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp_server::{
    ConnectionHandler, ConnectionInfo, DesktopSize, DisplayContext, KeyboardEvent, MouseEvent, RdpServer,
    RdpServerDisplay, RdpServerDisplayUpdates, RdpServerInputHandler, ServerAutoReconnect,
    ServerError, ServerErrorExt as _, ServerEvent, ServerResult,
};
use link::control::Places;
use sspi::credssp::KerberosAuthorizer;
use sspi::kerberos::ClientPrincipal;
use sspi::KerberosServerConfig;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::{oneshot, watch, Notify, Semaphore};
use tokio_rustls::TlsAcceptor;
use tracing::{info, warn};

#[cfg(all(feature = "verify", target_os = "macos"))]
compile_error!("\"verify\" leaves out a check of logons, so nobody may use such a build");

mod authenticator;
mod camera;
mod certificate;
mod channel;
mod clipboard;
mod computer;
mod devices;
mod domain;
mod drives;
mod microphone;
mod printers;
mod rdpdr;
mod graphics;
mod hub;
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/monitor_layout.rs"]
mod monitor_layout;
mod monitors;
mod page;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/peer_signature.rs"]
mod peer_signature;
mod peers;
mod pointer;
mod sound;
mod speed;
mod limits;
mod local;
mod stage;
#[cfg(test)]
mod tests;
mod tls;
mod touch;
mod udp;

use local::Local;
use hub::{Event, FromClient, Hub, Who};
use monitor_layout::Layout;
use udp::Udp;

/// How long a client may take from connecting until it can show a page.
const LOGON_TIME: Duration = Duration::from_secs(40);
/// Clients at the same time, at most.
const MOST_CLIENTS: usize = 32;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    listen: SocketAddr,
    /// The Mac's computer account, in a folder that only this account can use. Its password is changed regularly.
    #[arg(long, required_unless_present = "passwords")]
    computer: Option<PathBuf>,
    /// Instead of a domain, people log on with the name of their Mac account and a password from this file, which
    /// `connection password` writes.
    #[arg(long, conflicts_with = "computer")]
    passwords: Option<PathBuf>,
    /// Other names that clients connect to.
    #[arg(long, value_delimiter = ',')]
    names: Vec<String>,
    #[arg(long)]
    kdc: Option<String>,
    /// Also offers UDP, on the same port, for the pictures.
    #[arg(long)]
    udp: bool,
    /// Disconnects a client that does nothing for so many minutes. 0 is never.
    #[arg(long, default_value_t = 0)]
    idle_minutes: u32,
    /// Disconnects every client after so many minutes. 0 is never.
    #[arg(long, default_value_t = 0)]
    session_minutes: u32,
    /// Where the certificates are kept.
    #[arg(long)]
    cert_dir: PathBuf,
    /// The one to use, as `connection certificate` called it. Without this, the Mac signs one itself.
    #[arg(long)]
    certificate: Option<String>,
    /// Where the manager's sockets are.
    #[arg(long)]
    run: PathBuf,
    /// How the agents are signed, by the same team as this.
    #[arg(long)]
    agent_identifier: String,
}

/// What a client's part of the server tells the hub.
#[derive(Clone)]
pub struct ToHub {
    client: u32,
    events: UnboundedSender<Event>,
}

impl ToHub {
    pub fn send(&self, event: FromClient) {
        let _ = self.events.send(Event::Client(self.client, event));
    }
}

struct Input(ToHub);

impl RdpServerInputHandler for Input {
    fn keyboard(&mut self, event: KeyboardEvent) {
        self.0.send(FromClient::Key(event));
    }
    fn mouse(&mut self, event: MouseEvent) {
        self.0.send(FromClient::Mouse(event));
    }
}

/// What H.264 level 5.2 has room for: the largest monitor.
const LARGEST: DesktopSize = DesktopSize { width: 4096, height: 2304 };

/// All pictures go through [`graphics`]; this only knows the monitors and the pointer.
struct Display {
    window: Arc<Mutex<Layout>>,
    pointer: watch::Receiver<pointer::Pointer>,
    way: Arc<udp::Way>,
    events: ToHub,
}

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        let (width, height) = self.window.lock().unwrap_or_else(PoisonError::into_inner).desktop();
        DesktopSize { width, height }
    }

    async fn request_initial_size(&mut self, client_size: DesktopSize) -> DesktopSize {
        let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
        monitors::starts_with(&mut window, (client_size.width, client_size.height));
        client_size
    }

    async fn updates(&mut self, ctx: DisplayContext) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        self.way.has_window(Arc::clone(&ctx.display_suppressed));
        self.events.send(FromClient::Device(devices::Event::Minimized(ctx.display_suppressed)));
        Ok(Box::new(pointer::Updates::new(self.pointer.clone())))
    }

    fn request_layout(&mut self, layout: DisplayControlMonitorLayout) {
        if let Some(window) = monitors::asked_for(layout.monitors()) {
            self.events.send(FromClient::Window(window));
        }
    }

    /// The most that a client may change to while it is connected; how many it connects with doesn't matter here.
    /// Windows App for Windows showed nothing with 16.
    async fn monitor_count(&mut self) -> u32 {
        2
    }
}

struct Watch {
    events: ToHub,
    window: Arc<Mutex<Layout>>,
    ready: Arc<Notify>,
}

impl ConnectionHandler for Watch {
    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        info!(client = self.events.client, build = info.client_build, "the client's version");
        let mac = info
            .client_general_capabilities
            .as_ref()
            .is_some_and(|general| general.major_platform_type == MajorPlatformType::OSX);
        // It comes before the graphics.
        if let Some(window) = info.monitor_layout.as_deref().and_then(Layout::from_client) {
            info!(client = self.events.client, monitors = ?window.monitors(), "the client uses several monitors");
            let scales = info.client_monitor_scales.iter().map(|percent| monitors::scale(*percent));
            *self.window.lock().unwrap_or_else(PoisonError::into_inner) = window.with_scales(scales);
        } else {
            let mut window = self.window.lock().unwrap_or_else(PoisonError::into_inner);
            *window = window.clone().with_scales([monitors::scale(info.desktop_scale_factor)]);
        }
        self.events.send(FromClient::Keyboard(link::Keyboard { layout: info.keyboard_layout, mac }));
        self.ready.notify_one();
    }
}

/// What clients log on with. It can change; what is there when a client connects counts for it.
#[derive(Clone)]
struct Domain {
    config: watch::Receiver<KerberosServerConfig>,
    computer: watch::Receiver<link::check::Computer>,
}

#[derive(Clone)]
enum Security {
    Kerberos(TlsAcceptor, Vec<u8>, Domain),
    /// With NTLM.
    Local(TlsAcceptor, Vec<u8>, Arc<Local>),
    #[cfg(test)]
    None(TlsAcceptor),
}

/// Every ticket is good for a logon. Whether that person may have a session comes after it, as on Windows, so that the
/// client can be told.
fn auth(config: KerberosServerConfig, who: &Who) -> KerberosAuth {
    let who = Arc::clone(who);
    let authorizer = KerberosAuthorizer::new(move |client: &ClientPrincipal| {
        let name = (client.components().to_vec(), client.realm().to_owned());
        *who.lock().unwrap_or_else(PoisonError::into_inner) = Some(name);
        true
    });
    KerberosAuth { config, authorizer }
}

/// With this, a client comes back by itself when its connection breaks. It stays away when it was told why it has to leave.
/// It logs on again like any other: each client has a server of its own, which knows no cookie of another one, so this
/// opens nothing to whoever has it.
fn cookie(client: u32) -> Option<ServerAutoReconnect> {
    let mut random_bits = [0; 16];
    getrandom::getrandom(&mut random_bits).inspect_err(|error| warn!(%error, "no random numbers")).ok()?;
    Some(ServerAutoReconnect { logon_id: client, random_bits })
}

/// The RDP server of one client.
fn server(address: SocketAddr, security: Security, who: &Who, ready: Arc<Notify>, way: &Arc<udp::Way>, events: &ToHub) -> RdpServer {
    let window = Arc::new(Mutex::new(monitors::one((1024, 768))));
    let builder = RdpServer::builder().with_addr(address);
    let (builder, auth, passwords) = match security {
        Security::Kerberos(tls, public_key, domain) => {
            (builder.with_hybrid(tls, public_key), Some(auth(domain.config.borrow().clone(), who)), None)
        }
        Security::Local(tls, public_key, local) => {
            (builder.with_hybrid(tls, public_key), None, Some(local.credentials()))
        }
        #[cfg(test)]
        Security::None(tls) => (builder.with_tls(tls), None, None),
    };
    let (to_pointer, pointer) = watch::channel(pointer::Pointer::default());
    let graphics = graphics::Factory {
        events: events.clone(),
        window: Arc::clone(&window),
        to_client: Arc::default(),
        pointer: Arc::new(to_pointer),
        way: Arc::clone(way),
    };
    let watch = Watch { events: events.clone(), window: Arc::clone(&window), ready };
    let mut server = builder
        .with_input_handler(Input(events.clone()))
        .with_display_handler(Display { window, pointer, way: Arc::clone(way), events: events.clone() })
        .with_gfx_factory(Some(Box::new(graphics)))
        .with_cliprdr_factory(Some(Box::new(clipboard::Factory { events: events.clone(), to_client: None })))
        .with_sound_factory(Some(Box::new(sound::Factory { events: events.clone(), to_client: None })))
        .with_rdpdr_drive_factory(Some(Box::new(rdpdr::Factory(events.clone()))))
        .with_camera_factory(Some(Box::new(camera::Factory(events.clone()))))
        .with_rdpei_factory(Some(Box::new(touch::Factory(events.clone()))))
        .with_connection_handler(Some(Box::new(watch)))
        .with_honor_client_desktop_size(Some(LARGEST))
        .with_honor_client_monitor_layout(true)
        .with_auto_reconnect_cookie(cookie(events.client))
        .build();
    server.enable_autodetect();
    match passwords {
        Some(passwords) => server.set_credential_list(passwords),
        None => server.set_credentials(None),
    }
    server.set_kerberos_auth(auth);
    server
}

/// Has the server measure the network once a second and tell the client, which shows it as the quality of the connection.
async fn measure_network(events: UnboundedSender<ServerEvent>) -> std::convert::Infallible {
    let mut seconds = tokio::time::interval(Duration::from_secs(1));
    seconds.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        seconds.tick().await;
        // Without a server, the session ends anyway.
        let _ = events.send(ServerEvent::AutoDetectRttRequest);
    }
}

/// Serves one client until it is gone.
async fn serve(stream: TcpStream, security: Security, udp: Option<Arc<Udp>>, events: ToHub) {
    let (Ok(peer), Ok(address)) = (stream.peer_addr(), stream.local_addr()) else { return };
    let _ = stream.set_nodelay(true);
    let client = events.client;
    let logon = match &security {
        Security::Local(_, _, local) => {
            let Some(logon) = local.begin(peer) else {
                info!(client, %peer, "sent away: too many wrong passwords from there");
                return;
            };
            Some(logon)
        }
        _ => None,
    };
    info!(client, %peer, "a client connects");
    let started = tokio::time::Instant::now();
    let (who, ready) = (Who::default(), Arc::new(Notify::new()));
    let way = Arc::new(udp.as_deref().map(Udp::way).unwrap_or_default());
    let mut server = server(address, security, &who, Arc::clone(&ready), &way, &events);
    way.measure(&mut server, &stream);
    // Closed with the session, or the client would wait for its end.
    let line = stream.as_fd().try_clone_to_owned().ok();
    // The client knows from the start how good the network is, and not only after the first large picture that it answers
    // for. Far away, this would hold up the desktop for a second or two.
    if way.round_trip().is_some_and(|way| way < speed::NEAR) {
        server.enable_connect_time_autodetect();
    }
    if let Some(udp) = udp {
        udp.offer(&mut server, &way);
    }
    events.send(FromClient::Connects { who: Arc::clone(&who), end: server.error_info_disconnect_handle() });
    events.send(FromClient::Device(devices::Event::HasChannels(server.event_sender().clone(), events.clone())));
    // Its desktop is unlocked before its window opens, as on Windows.
    let session = async {
        let pending = server.run_connection_handshake(stream).await;
        if let Some(logon) = logon {
            let account = logon.done(&pending);
            if account.is_none() && pending.is_ok() {
                return Err(ServerError::reason("logon", "the name and the password don't belong together"));
            }
            *who.lock().unwrap_or_else(PoisonError::into_inner) = account.map(|account| (vec![account], String::new()));
        }
        let pending = pending?;
        // The tests have no Kerberos.
        #[cfg(test)]
        {
            *who.lock().unwrap() = tests::name_of(peer).map(|name| (vec![name], "TEST".into()));
        }
        let (go_on, may_go_on) = oneshot::channel();
        events.send(FromClient::LoggedOn(go_on));
        let _ = may_go_on.await;
        info!(client, ms = started.elapsed().as_millis(), "the client goes on");
        let events = server.event_sender().clone();
        tokio::select! {
            end = server.run_connection_session(pending) => end,
            never = way.watch(line) => match never {},
            never = measure_network(events) => match never {},
        }
    };
    let too_long = async {
        if tokio::time::timeout(LOGON_TIME, ready.notified()).await.is_ok() {
            std::future::pending::<()>().await;
        }
    };
    let end = tokio::select! {
        end = session => end.map_err(|error| chain(&error)),
        () = too_long => Err("it took too long to log on".into()),
    };
    // Without the name, the logs would tell who failed to log on only by address.
    let who = who.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|(name, _)| name.join("/"));
    info!(client, %peer, who, seconds = started.elapsed().as_secs(), error = end.err(), "the client is gone");
    events.send(FromClient::Left);
}

/// The error with its causes.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// Runs the service. Doesn't end.
async fn run(
    clients: TcpListener,
    udp: Option<Udp>,
    limits: limits::Limits,
    names: Vec<String>,
    certificate: Option<link::check::Certificate>,
    security: Security,
    places: Places,
    manager: u32,
    check: peers::Check,
) -> Result<()> {
    let udp = udp.map(Arc::new);
    let (events, received) = unbounded_channel();
    // The manager makes the folder.
    while !places.service_folder().is_dir() {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let agents = peers::listen(&places.desktops())?;
    let (domain, local) = match &security {
        Security::Kerberos(_, _, domain) => (Some(domain.clone()), None),
        Security::Local(_, _, local) => (None, Some(Arc::clone(local))),
        #[cfg(test)]
        Security::None(_) => (None, None),
    };
    let checker = domain::Checker { port: clients.local_addr()?.port(), names, domain, local, certificate };
    tokio::task::spawn_local(Hub::new(checker, limits).run(received));
    tokio::task::spawn_local(peers::agents(agents, check, events.clone()));
    tokio::task::spawn_local(peers::manager(places.service(), manager, events.clone()));
    let places = Arc::new(Semaphore::new(MOST_CLIENTS));
    let mut last = 0;
    loop {
        let stream = match clients.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                warn!(%error, "can't take a client");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let Ok(place) = Arc::clone(&places).try_acquire_owned() else {
            warn!("too many clients; closed one");
            continue;
        };
        last += 1;
        let served = serve(stream, security.clone(), udp.clone(), ToHub { client: last, events: events.clone() });
        // CredSSP is not `Send`.
        tokio::task::spawn_local(async move {
            served.await;
            drop(place);
        });
    }
}

/// Agents run as people, or as root at the login window.
#[cfg(target_os = "macos")]
fn check_agents(identifier: &str) -> Result<peers::Check> {
    let agent = peer_signature::Provider::of_this_signer(identifier).context("this program isn't signed with a certificate")?;
    Ok(Box::new(move |peer| {
        let uid = peer.peer_cred().ok()?.uid();
        ((uid == 0 || uid >= 500) && agent.is_peer(peer)).then_some(uid)
    }))
}

#[cfg(not(target_os = "macos"))]
fn check_agents(_: &str) -> Result<peers::Check> {
    warn!("not a Mac: clients can log on, but there are no desktops");
    Ok(Box::new(|_| None))
}

/// `connection join`: checks a computer account that an administrator has just made, and makes it this Mac's.
#[derive(Parser)]
#[command(bin_name = "connection join")]
struct Join {
    /// What the administrator chose, with the one-time password.
    #[arg(long)]
    from: PathBuf,
    #[arg(long)]
    computer: PathBuf,
    #[arg(long)]
    kdc: Option<String>,
}

/// `connection password`: gives a Mac account a password for remote logons, or takes it away.
#[derive(Parser)]
#[command(bin_name = "connection password")]
struct ChangePassword {
    #[arg(long)]
    passwords: PathBuf,
    #[arg(long)]
    account: String,
    /// The new password comes from standard input. Without this, the account has none from now on.
    #[arg(long)]
    set: bool,
}

/// `connection certificate`: takes a certificate from standard input, after a line with the password of its file, and
/// prints what it is called here; or prints a request for one.
#[derive(Parser)]
#[command(bin_name = "connection certificate")]
struct ChangeCertificate {
    #[arg(long)]
    cert_dir: PathBuf,
    /// These certificates may still be needed.
    #[arg(long, value_delimiter = ',')]
    keep: Vec<String>,
    /// Asks for a certificate with these names.
    #[arg(long, value_delimiter = ',')]
    request: Vec<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,sspi=warn".into()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    if std::env::args_os().nth(1).is_some_and(|first| first == "password") {
        let ChangePassword { passwords, account, set } = ChangePassword::parse_from(std::env::args_os().skip(1));
        // For service.sh.
        local::change(&passwords, &account, set.then(std::io::stdin))?.iter().for_each(|account| println!("{account}"));
        return Ok(());
    }
    if std::env::args_os().nth(1).is_some_and(|first| first == "certificate") {
        let ChangeCertificate { cert_dir, keep, request } = ChangeCertificate::parse_from(std::env::args_os().skip(1));
        let now = std::time::SystemTime::now();
        if request.is_empty() {
            println!("{}", certificate::import(&cert_dir, std::io::stdin(), &keep, now)?);
        } else {
            print!("{}", certificate::request(&cert_dir, &request)?);
        }
        return Ok(());
    }
    if std::env::args_os().nth(1).is_some_and(|first| first == "join") {
        let Join { from, computer, kdc } = Join::parse_from(std::env::args_os().skip(1));
        let has_name = computer::join(&from, &computer, kdc.as_deref()).await?;
        println!("joined; the name is {}", if has_name { "the account's" } else { "still another account's, or nobody's" });
        return Ok(());
    }
    let args = Args::parse();
    let places = Places::new(&args.run);
    let end = start(args).await;
    if let Err(error) = &end {
        peers::cant_start(&places.service(), ROOT, &format!("{error:#}")).await;
    }
    end
}

/// The manager's.
const ROOT: u32 = 0;

/// Clients also use the first part of a name alone, as inside the domain of a Windows host.
fn with_short(names: Vec<String>) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for name in &names {
        let short = name.split('.').next().unwrap_or_default();
        for name in [name.as_str(), short] {
            if !all.iter().any(|known| known.eq_ignore_ascii_case(name)) {
                all.push(name.to_owned());
            }
        }
    }
    all
}

async fn start(args: Args) -> Result<()> {
    let computer = args.computer.map(|path| computer::Keeper::open(path, args.names.clone(), args.kdc)).transpose()?;
    let names = computer.as_ref().map_or_else(|| with_short(args.names), computer::Keeper::names);
    let name = names.first().map_or("macos-rdp-server", String::as_str);
    let tls::Tls { acceptor: tls, public_key, certificate } = tls::open(&args.cert_dir, name, args.certificate.as_deref())?;
    let check = check_agents(&args.agent_identifier)?;
    let clients = TcpListener::bind(args.listen).await.with_context(|| args.listen.to_string())?;
    // Clients do without it.
    let udp = if args.udp {
        let listening = Udp::listen(args.listen, Arc::clone(tls.config())).await;
        listening.inspect_err(|error| warn!(%error, "no UDP")).ok()
    } else {
        None
    };
    info!(listen = %args.listen, udp = udp.is_some(), "ready");
    let local = tokio::task::LocalSet::new();
    let security = if let Some(computer) = computer {
        let (to_clients, config) = watch::channel(computer.config()?);
        let (to_check, state) = watch::channel(computer.state());
        local.spawn_local(computer.run(to_clients, to_check));
        Security::Kerberos(tls, public_key, Domain { config, computer: state })
    } else {
        Security::Local(tls, public_key, Arc::new(Local::new(args.passwords.context("no passwords")?)))
    };
    let minutes = |minutes: u32| (minutes > 0).then(|| Duration::from_secs(u64::from(minutes) * 60));
    let limits = limits::Limits { idle: minutes(args.idle_minutes), session: minutes(args.session_minutes) };
    let service = run(clients, udp, limits, names, Some(certificate), security, Places::new(&args.run), ROOT, check);
    local.run_until(service).await
}
