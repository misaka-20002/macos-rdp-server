//! The connection service: it has the clients' connections from beginning to end, and speaks RDP. What a client sees
//! comes from here (a page) or from a session agent (a desktop), and can change without the client noticing more than a
//! new picture.
//!
//! This is the trial of ../docs/main-service-design.zh.md: one client, one person who may connect, no main service.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use ironrdp_displaycontrol::pdu::DisplayControlMonitorLayout;
use ironrdp_pdu::rdp::capability_sets::MajorPlatformType;
use ironrdp_server::{
    ConnectionHandler, ConnectionInfo, DesktopSize, DisplayContext, DisplayUpdate, KeyboardEvent, MouseEvent, PostConnectionAction,
    RdpServer, RdpServerDisplay, RdpServerDisplayUpdates, RdpServerInputHandler, ServerError, ServerResult,
};
use link::FromAgent;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tokio_rustls::TlsAcceptor;
use tracing::info;

mod agents;
mod graphics;
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/kerberos.rs"]
mod kerberos;
mod page;
mod stage;
#[cfg(test)]
mod tests;
mod tls;
mod touch;

use graphics::Graphics;
use stage::{Cycle, Stage};

pub enum Event {
    /// The client can show pictures.
    Ready(Graphics),
    /// The size of its window.
    Window((u16, u16)),
    Left,
    Seen { number: u32, silent: bool },
    Key(KeyboardEvent),
    Mouse(MouseEvent),
    /// One connects, with this keyboard.
    Client(link::Keyboard),
    TouchScreen { fingers: u16 },
    Touch(Vec<link::Finger>),
    Agent { agent: usize, message: FromAgent, bytes: Vec<u8> },
    AgentGone(usize),
}

#[derive(Parser)]
struct Args {
    #[arg(long)]
    listen: SocketAddr,
    /// The Mac's keytab, a file that only this account can read.
    #[arg(long)]
    keytab: PathBuf,
    /// The one who may connect: user@REALM. By default the user of this account's Platform SSO.
    #[arg(long)]
    user: Option<String>,
    /// Other names that clients connect to.
    #[arg(long, value_delimiter = ',')]
    names: Vec<String>,
    #[arg(long)]
    kdc: Option<String>,
    /// Where the certificate is kept.
    #[arg(long)]
    cert_dir: PathBuf,
    /// The socket of a session agent. More of them take turns.
    #[arg(long = "agent", required = true)]
    agents: Vec<PathBuf>,
    /// Show desktops in their own size instead of the client's.
    #[arg(long)]
    own_size: bool,
    /// Change between the page and the desktop this many times by itself.
    #[arg(long)]
    cycle: Option<u32>,
}

/// For [`kerberos`].
fn read_private_file(path: &std::path::Path, what: &str) -> Result<zeroize::Zeroizing<Vec<u8>>> {
    use std::io::Read as _;
    use std::os::unix::fs::MetadataExt as _;

    use anyhow::{ensure, Context as _};

    let mut file = std::fs::File::open(path).with_context(|| format!("opening {what} {}", path.display()))?;
    let info = file.metadata()?;
    // SAFETY: it can't fail.
    let me = unsafe { libc::geteuid() };
    ensure!(info.is_file() && info.uid() == me && info.mode() & 0o077 == 0, "{what}: only its owner may read it");
    let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(64 * 1024));
    file.by_ref().take(64 * 1024).read_to_end(&mut bytes)?;
    Ok(bytes)
}

struct Input(UnboundedSender<Event>);

impl RdpServerInputHandler for Input {
    fn keyboard(&mut self, event: KeyboardEvent) {
        let _ = self.0.send(Event::Key(event));
    }
    fn mouse(&mut self, event: MouseEvent) {
        let _ = self.0.send(Event::Mouse(event));
    }
}

/// What H.264 level 5.2 has room for.
const LARGEST: DesktopSize = DesktopSize { width: 4096, height: 2304 };

/// All pictures go through [`graphics`]; this only knows the size.
struct Display {
    size: Arc<Mutex<(u16, u16)>>,
    events: UnboundedSender<Event>,
}

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        let (width, height) = *self.size.lock().unwrap_or_else(PoisonError::into_inner);
        DesktopSize { width, height }
    }

    async fn request_initial_size(&mut self, client_size: DesktopSize) -> DesktopSize {
        *self.size.lock().unwrap_or_else(PoisonError::into_inner) = (client_size.width, client_size.height);
        client_size
    }

    async fn updates(&mut self, _ctx: DisplayContext) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        Ok(Box::new(Pointer { shown: false }))
    }

    fn request_layout(&mut self, layout: DisplayControlMonitorLayout) {
        let monitors = layout.monitors();
        let Some(monitor) = monitors.iter().find(|monitor| monitor.is_primary()).or(monitors.first()) else { return };
        let (width, height) = monitor.dimensions();
        // H.264 takes even sizes only.
        let part = |pixels: u32, most: u16| u16::try_from(pixels).unwrap_or(most).clamp(200, most) & !1;
        let size = (part(width, LARGEST.width), part(height, LARGEST.height));
        let _ = self.events.send(Event::Window(size));
    }
}

struct Pointer {
    shown: bool,
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Pointer {
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        if self.shown {
            return std::future::pending().await;
        }
        self.shown = true;
        Ok(Some(DisplayUpdate::DefaultPointer))
    }
}

/// Counts the connections, which is what the trial is about.
struct Watch {
    events: UnboundedSender<Event>,
    clients: u32,
}

impl ConnectionHandler for Watch {
    fn on_accept(&mut self, peer: SocketAddr) -> bool {
        self.clients += 1;
        info!(%peer, number = self.clients, "a client connects");
        true
    }

    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        let mac = info
            .client_general_capabilities
            .as_ref()
            .is_some_and(|general| general.major_platform_type == MajorPlatformType::OSX);
        let _ = self.events.send(Event::Client(link::Keyboard { layout: info.keyboard_layout, mac }));
    }

    fn on_disconnected(&mut self, peer: SocketAddr, duration: Duration, error: Option<&ServerError>) -> PostConnectionAction {
        info!(%peer, number = self.clients, seconds = duration.as_secs(), ?error, "the client is gone");
        let _ = self.events.send(Event::Left);
        PostConnectionAction::Continue
    }
}

enum Security {
    Kerberos(TlsAcceptor, Vec<u8>, ironrdp_acceptor::KerberosAuth),
    #[cfg(test)]
    None(TlsAcceptor),
}

/// The RDP server. It serves one client after the other.
fn server(listen: SocketAddr, security: Security, events: &UnboundedSender<Event>) -> RdpServer {
    let size = Arc::new(Mutex::new((1024, 768)));
    let builder = RdpServer::builder().with_addr(listen);
    let (builder, auth) = match security {
        Security::Kerberos(tls, public_key, auth) => (builder.with_hybrid(tls, public_key), Some(auth)),
        #[cfg(test)]
        Security::None(tls) => (builder.with_tls(tls), None),
    };
    let graphics = graphics::Factory {
        events: events.clone(),
        size: Arc::clone(&size),
        to_client: Arc::default(),
    };
    let mut server = builder
        .with_input_handler(Input(events.clone()))
        .with_display_handler(Display { size, events: events.clone() })
        .with_gfx_factory(Some(Box::new(graphics)))
        .with_rdpei_factory(Some(Box::new(touch::Factory(events.clone()))))
        .with_connection_handler(Some(Box::new(Watch { events: events.clone(), clients: 0 })))
        .with_honor_client_desktop_size(Some(LARGEST))
        .build();
    server.set_credentials(None);
    server.set_kerberos_auth(auth);
    server
}

/// Handles everything that happens, one after the other.
async fn direct(mut stage: Stage<Graphics>, own_size: bool, mut events: UnboundedReceiver<Event>) {
    let mut ticks = tokio::time::interval(Duration::from_millis(100));
    loop {
        let event = tokio::select! {
            event = events.recv() => event,
            _ = ticks.tick() => {
                stage.tick();
                continue;
            }
        };
        match event {
            None => return,
            Some(Event::Ready(graphics)) => {
                stage.set_size(graphics.client_size(), own_size);
                stage.client_came(graphics);
            }
            Some(Event::Window(size)) => stage.window_changes(size),
            Some(Event::Left) => stage.client_left(),
            Some(Event::Seen { number, silent }) => stage.seen(number, silent),
            Some(Event::Key(event)) => stage.key(&event),
            Some(Event::Client(keyboard)) => stage.set_keyboard(keyboard),
            Some(Event::TouchScreen { fingers }) => stage.set_fingers(fingers),
            Some(Event::Touch(fingers)) => stage.touch(fingers),
            Some(Event::Mouse(event)) => stage.mouse(&event),
            Some(Event::Agent { agent, message, bytes }) => stage.agent_says(agent, message, &bytes),
            Some(Event::AgentGone(agent)) => stage.agent_gone(agent),
        }
    }
}

/// Starts what the server needs beside itself.
fn start(
    agents: Vec<PathBuf>,
    own_size: bool,
    cycle: Option<Cycle>,
    (events, received): (UnboundedSender<Event>, UnboundedReceiver<Event>),
) {
    let mut senders = Vec::new();
    for (agent, path) in agents.into_iter().enumerate() {
        let (sender, messages) = unbounded_channel();
        senders.push(sender);
        tokio::task::spawn_local(agents::keep(agent, path, messages, events.clone()));
    }
    tokio::task::spawn_local(direct(Stage::new(senders, None, cycle), own_size, received));
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    let auth = kerberos::auth_from_keytab(&args.keytab, args.user.as_deref(), &args.names, args.kdc.as_deref())?;
    let name = args.names.first().map_or("macos-rdp-server", String::as_str);
    let (tls, public_key) = tls::acceptor(&args.cert_dir, name)?;
    let cycle =
        args.cycle.map(|times| Cycle { times, page: Duration::from_secs(3), desktop: Duration::from_secs(5) });
    tokio::task::LocalSet::new()
        .run_until(async move {
            let events = unbounded_channel();
            let mut server = server(args.listen, Security::Kerberos(tls, public_key, auth), &events.0);
            start(args.agents, args.own_size, cycle, events);
            info!(listen = %args.listen, "ready");
            server.run().await.map_err(|error| anyhow::anyhow!("{error}"))
        })
        .await
}
