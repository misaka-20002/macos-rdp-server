//! The front door (`macrdp --front-door`): one listener for a Mac that several people share, each with a Mac account
//! and an Active Directory account of their own.
//!
//! It runs as root, so only it can read the keytab. It logs a client on with Kerberos, looks up the Mac account that
//! goes with the Active Directory user, and passes the client on to the server that runs in that account
//! ([`crate::session_socket`]). People take turns at the Mac's screen ([`crate::turns`]).
//!
//! Trust goes both ways. The front door checks that the process behind an account's socket runs as that account, so
//! nobody else can be handed the session. That server takes clients only from root, so nobody can skip the logon.

use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{bail, Context as _, Result};
use clap::Parser;
use ironrdp_acceptor::KerberosAuth;
use ironrdp_server::front_door::{admit_client, AdmittedClient};
use ironrdp_server::{ConnectionHandler, ConnectionSource as _, ServerError, ServerErrorExt as _, TcpConnectionSource};
use sspi::credssp::KerberosAuthorizer;
use sspi::kerberos::ClientPrincipal;
use sspi::KerberosServerConfig;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream};
use tokio::net::UnixStream;
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;
use tracing::{info, warn};

use crate::rights::{Accounts as _, Users};
use crate::turns::{Destination, End, Mac, Person, ThisMac, Turn, Turns};
use crate::{auth_guard, kerberos, local_socket, proxy_v2, rights, tcp_drop, waiting_room};

/// `macrdp --front-door <options>`.
pub const ARG: &str = "--front-door";

/// How long a client has from connecting to the end of CredSSP.
const LOGON_TIMEOUT: Duration = Duration::from_secs(30);
/// Clients logging on at the same time, at most.
const MAX_LOGONS: usize = 32;
/// How long the account's server has to take a client.
const HAND_OVER_TIMEOUT: Duration = Duration::from_secs(5);
/// macOS keeps the user IDs below this for itself, root among them.
const FIRST_PERSON_UID: u32 = 500;

/// Accept Remote Desktop connections for several Mac accounts and pass each on to the server of its user.
#[derive(Parser, Debug)]
#[command(name = "macrdp --front-door")]
struct Args {
    #[arg(long, default_value = "0.0.0.0:3389")]
    bind: SocketAddr,
    /// The keytab for TERMSRV/<this Mac's DNS name>, readable by root only.
    #[arg(long)]
    kerberos_keytab: PathBuf,
    /// More names that clients may connect to, separated by commas.
    #[arg(long, value_delimiter = ',')]
    kerberos_names: Vec<String>,
    /// Domain controller. Defaults to the ones found in DNS.
    #[arg(long)]
    kerberos_kdc: Option<String>,
    /// The Mac accounts of people that Platform SSO didn't link to one, one `user@REALM = mac-account` per line.
    /// Changes count from the next logon. Who may log on is up to the group macrdp_remote_users (src/rights.rs).
    #[arg(long)]
    users: Option<PathBuf>,
    /// Directory of cert.pem and key.pem, made on the first run.
    #[arg(long)]
    cert_dir: PathBuf,
    /// Pass clients on to desktops that aren't on the Mac's screen too, so that people can work at the same time.
    /// Apple's license doesn't cover that for Windows PCs.
    #[arg(long)]
    off_screen_desktops: bool,
    /// Tell a client that waited to connect again now, as a Remote Desktop Connection Broker does. With "false" its
    /// connection breaks off, and the Remote Desktop client of Windows takes about 10 seconds to connect again.
    #[arg(long, default_value_t = true, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true")]
    redirect_clients: bool,
}

/// Where the server of a Mac account takes its clients.
pub fn destination(account: &str) -> Result<Destination> {
    let (uid, home) = local_socket::account(account)
        .with_context(|| format!("looking up the Mac account {account}"))?
        .with_context(|| format!("there is no Mac account {account}"))?;
    if uid < FIRST_PERSON_UID {
        bail!("{account} is a system account");
    }
    Ok(Destination { uid, folder: local_socket::app_support_path_in(&home, "") })
}

/// The same configuration for every client, with an authorizer that puts the client in the cell. Every ticket is good
/// for a logon; whether that person may have a session comes after it, as on Windows, so that the client is told.
fn auth_for(config: &KerberosServerConfig) -> (KerberosAuth, Arc<Mutex<Option<ClientPrincipal>>>) {
    let found = Arc::new(Mutex::new(None));
    let cell = Arc::clone(&found);
    let authorizer = KerberosAuthorizer::new(move |client: &ClientPrincipal| {
        *cell.lock().unwrap_or_else(PoisonError::into_inner) = Some(client.clone());
        true
    });
    (KerberosAuth { config: config.clone(), authorizer }, found)
}

/// Connects to the server at `to` and gives it `client`, which came from `peer`.
async fn hand_over<S>(client: &AdmittedClient<S>, peer: SocketAddr, local: SocketAddr, to: &Destination) -> Result<UnixStream> {
    let socket = to.session_socket();
    let mut server = UnixStream::connect(&socket).await.with_context(|| {
        format!("no server takes clients at {}; is the user logged in to the Mac?", socket.display())
    })?;
    let uid = server.peer_cred().context("reading who serves the socket")?.uid();
    if uid != to.uid {
        bail!("{} is served by user {uid}, not {}", socket.display(), to.uid);
    }
    let mut first = proxy_v2::encode(peer, local);
    first.extend_from_slice(&client.replay);
    server.write_all(&first).await.context("passing the client on")?;
    Ok(server)
}

/// Ends when the client hangs up. What it sends until then is kept for its server.
async fn hung_up<S>(client: &mut AdmittedClient<S>)
where
    S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
{
    /// Far more than a client sends before a server answers.
    const MOST: usize = 256 * 1024;
    let mut buffer = [0; 4096];
    while client.replay.len() < MOST {
        match client.stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(read) => client.replay.extend_from_slice(&buffer[..read]),
        }
    }
}

/// Joins the client to the page session at the other end of `near`.
async fn carry<S>(client: &mut AdmittedClient<S>, mut near: DuplexStream) -> io::Result<(u64, u64)>
where
    S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
{
    near.write_all(&std::mem::take(&mut client.replay)).await?;
    tokio::io::copy_bidirectional(&mut client.stream, &mut near).await
}

struct FrontDoor<M: Mac + 'static> {
    config: KerberosServerConfig,
    tls: TlsAcceptor,
    public_key: Vec<u8>,
    users: Option<PathBuf>,
    turns: std::rc::Rc<Turns<M>>,
    off_screen_desktops: bool,
    redirect_clients: bool,
    /// The login lockout and the audit log, as in a server without a front door.
    guard: Mutex<Option<Box<dyn ConnectionHandler>>>,
}

impl<M: Mac + 'static> FrontDoor<M> {
    fn guard<T>(&self, call: impl FnOnce(&mut dyn ConnectionHandler) -> T) -> Option<T> {
        let mut guard = self.guard.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_mut().map(|guard| call(guard.as_mut()))
    }

    /// Whether the lockout lets `peer` try.
    fn accepts(&self, peer: SocketAddr) -> bool {
        self.guard(|guard| guard.on_accept(peer)).unwrap_or(true)
    }

    async fn log_on<S>(&self, stream: S, peer: SocketAddr) -> Result<(AdmittedClient<S>, ClientPrincipal), ServerError>
    where
        S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
    {
        let (auth, client) = auth_for(&self.config);
        let verdict = |accepted: bool, reason: Option<&str>| {
            self.guard(|guard| guard.on_authenticated_from(Some(peer), accepted, reason));
        };
        let admitted = tokio::time::timeout(
            LOGON_TIMEOUT,
            admit_client(stream, &self.tls, self.public_key.clone(), auth, verdict),
        )
        .await
        .map_err(|_| ServerError::reason("logon", "took too long"))??;
        let client = client.lock().unwrap_or_else(PoisonError::into_inner).take();
        // CredSSP doesn't succeed without the authorizer.
        let client = client.ok_or_else(|| ServerError::reason("logon", "no Kerberos client"))?;
        Ok((admitted, client))
    }

    /// Serves one client that [`Self::accepts`] let in, until it or its server hangs up. `logging_on` is dropped once
    /// it has logged on.
    async fn serve<S, P>(&self, stream: S, peer: SocketAddr, local: SocketAddr, logging_on: P)
    where
        S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
    {
        let started = Instant::now();
        let logon = self.log_on(stream, peer).await;
        drop(logging_on);
        let reason = logon.as_ref().err().map(|e| chain(e));
        let (client, principal) = match logon {
            Ok(logon) => logon,
            Err(error) => {
                warn!(%peer, error = reason, "logon failed");
                self.guard(|guard| guard.on_disconnected(peer, started.elapsed(), Some(&error)));
                return;
            }
        };
        let name = format!("{}@{}", principal.components().join("/"), principal.realm());
        let named = self.users.as_deref().map_or_else(|| Ok(Users::default()), read_users);
        let found = named.and_then(|named| self.turns.account_of(&principal, &named));
        match found.and_then(|account| Ok((self.turns.destination(&account)?, account))) {
            Ok((own, account)) => {
                info!(%peer, client = %name, account, "Kerberos logon accepted");
                self.serve_person(client, peer, local, Person { account, uid: own.uid, name }, own).await;
            }
            Err(error) => {
                warn!(%peer, client = %name, error = format!("{error:#}"), "logged on, but may not have a session");
                self.refuse(client).await;
            }
        }
        self.guard(|guard| guard.on_disconnected(peer, started.elapsed(), None));
    }

    /// Serves the client of `person`, whose own server is `own`.
    async fn serve_person<S>(
        &self,
        mut client: AdmittedClient<S>,
        peer: SocketAddr,
        local: SocketAddr,
        person: Person,
        own: Destination,
    ) where
        S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
    {
        if !self.turns.end_left_over_sessions(&person).await {
            // Logging in would open that session to this person.
            let _ = client.stream.shutdown().await;
            return;
        }
        if !self.off_screen_desktops {
            tokio::select! {
                () = self.turns.take_locked(&person) => {}
                () = hung_up(&mut client) => return,
            }
        }
        let mut turn = if self.off_screen_desktops { None } else { self.turns.turn(&person) };
        // With a card, the client is passed on once, to the desktop. It waits as for a server that is slow to answer.
        let mut login = None;
        if let Some(turn @ (Turn::LoginWindow | Turn::Own)) = &turn {
            login = self.turns.log_in(turn, &person).await;
        }
        if let Some(started) = login.take() {
            info!(%peer, account = person.account, ?turn, "opening the desktop with the login card first");
            let stays = tokio::select! {
                () = self.turns.logged_in(&started, &person) => true,
                () = hung_up(&mut client) => false,
            };
            if !stays {
                info!(%peer, account = person.account, "the client hung up meanwhile");
                started.gone();
                return;
            }
            turn = self.turns.turn(&person);
            // Otherwise it ends here, before the client is passed on to the desktop.
            login = (turn == Some(Turn::LoginWindow)).then_some(started);
        }
        if let Some(now) = turn {
            turn = Some(self.turns.or_entering(now, &person).await);
        }
        let to = match &turn {
            None => Some(own),
            Some(turn) => self.turns.server(turn, &person).await,
        };
        let account = &person.account;
        let server = match &to {
            None => None,
            Some(to) => tokio::time::timeout(HAND_OVER_TIMEOUT, hand_over(&client, peer, local, to))
                .await
                .context("the server doesn't answer")
                .and_then(|server| server)
                .inspect_err(|error| warn!(%peer, account, error = format!("{error:#}"), "can't pass the client on"))
                .ok(),
        };
        match (server, turn) {
            (Some(mut server), turn) => {
                info!(%peer, account, ?turn, "passed on");
                client.replay = Vec::new();
                let _passed = login.or_else(|| turn.as_ref().map(|turn| self.turns.passed(turn, &person)));
                let over = async {
                    match &turn {
                        Some(turn) => self.turns.over(turn, &person).await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    // An error here is a connection that broke, which ends the session like any other end.
                    end = tokio::io::copy_bidirectional(&mut client.stream, &mut server) => {
                        info!(%peer, account, error = ?end.err(), "session ended");
                    }
                    () = over => info!(%peer, account, "session ended: the Mac's screen shows something else now"),
                }
            }
            (None, None) => {
                let _ = client.stream.shutdown().await;
            }
            (None, Some(turn)) => {
                info!(%peer, account, ?turn, "the client has to wait");
                self.wait(client, &person).await;
            }
        }
    }

    /// Tells the client that its person may not log on remotely, as Windows does. Windows also logs them on before.
    async fn refuse<S>(&self, mut client: AdmittedClient<S>)
    where
        S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
    {
        let (near, far) = tokio::io::duplex(256 * 1024);
        let (room, session) = waiting_room::open(self.tls.clone(), self.public_key.clone(), far);
        let session = async { tokio::join!(room.refuse(), session, carry(&mut client, near)) };
        let _ = tokio::time::timeout(LOGON_TIMEOUT, session).await;
    }

    /// Shows the client a page until its person can have the Mac or gives up.
    async fn wait<S>(&self, mut client: AdmittedClient<S>, person: &Person)
    where
        S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
    {
        let (near, far) = tokio::io::duplex(256 * 1024);
        let (mut room, session) = waiting_room::open(self.tls.clone(), self.public_key.clone(), far);
        let session = async {
            tokio::select! {
                end = session => end.map_err(|e| chain(&e)),
                end = carry(&mut client, near) => end.map(|_| ()).map_err(|e| e.to_string()),
            }
        };
        tokio::pin!(session);
        let end = tokio::select! {
            end = &mut session => {
                info!(account = person.account, error = end.err(), "the client left the waiting room");
                return;
            }
            end = self.turns.wait(&mut room, person) => end,
        };
        info!(account = person.account, ?end, "waiting room closed");
        if end == End::Leave {
            room.close();
            let _ = tokio::time::timeout(Duration::from_secs(5), session).await;
        } else if self.redirect_clients && room.redirect() {
            info!(account = person.account, "told the client to connect again");
            let _ = tokio::time::timeout(Duration::from_secs(3), session).await;
        }
        // Otherwise the connection just breaks off, which is what makes a client connect again.
    }
}

/// The error with its causes.
fn chain(error: &ServerError) -> String {
    let mut text = error.to_string();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

async fn run(args: Args) -> Result<()> {
    // One user that a configuration profile allows is not a list of users.
    if crate::policy::managed().contains_key("AllowedUser") {
        bail!("a configuration profile allows one user (AllowedUser), so the front door can't admit several");
    }
    let config = kerberos::server_config(&args.kerberos_keytab, &args.kerberos_names, args.kerberos_kdc.as_deref())?;
    if let Some(users) = &args.users {
        check_users(users)?;
    }
    let tls = crate::make_tls_acceptor(&args.cert_dir, None, None)?;
    let mut listener = tcp_drop::TcpDropSource::new(
        TcpConnectionSource::bind(args.bind).with_context(|| format!("bind {}", args.bind))?,
        tcp_drop::configured(true),
    );
    let door = std::rc::Rc::new(FrontDoor {
        config,
        tls: tls.acceptor,
        public_key: tls.spki_der,
        users: args.users,
        turns: Turns::new(ThisMac),
        off_screen_desktops: args.off_screen_desktops,
        redirect_clients: args.redirect_clients,
        guard: Mutex::new(auth_guard::AuthGuardHandler::from_env(args.bind.ip().is_loopback())),
    });
    info!(addr = %args.bind, "front door: accepting connections");
    let logons = Arc::new(Semaphore::new(MAX_LOGONS));
    loop {
        let incoming = match listener.accept().await {
            Ok(Some(incoming)) => incoming,
            Ok(None) => return Ok(()),
            Err(error) => {
                warn!(%error, "front door: accept failed");
                continue;
            }
        };
        let (Some(peer), Some(local)) = (incoming.peer, incoming.local_addr) else { continue };
        let Ok(permit) = Arc::clone(&logons).try_acquire_owned() else {
            warn!(%peer, "front door: too many clients logging on; closed one");
            continue;
        };
        if !door.accepts(peer) {
            continue;
        }
        let door = std::rc::Rc::clone(&door);
        // CredSSP is not `Send`.
        tokio::task::spawn_local(async move { door.serve(incoming.stream, peer, local, permit).await });
    }
}

fn read_users(path: &Path) -> Result<Users> {
    let text = crate::read_private_file(path, "list of users")?;
    Users::parse(std::str::from_utf8(&text)?).with_context(|| path.display().to_string())
}

/// Refuses to start with a list that would refuse everyone later.
fn check_users(path: &Path) -> Result<()> {
    for (user, account) in &read_users(path)?.0 {
        match destination(account).and_then(|_| rights::ThisMac.may_log_on(account)) {
            Ok(true) => info!(%user, account, "may log on"),
            Ok(false) => warn!(%user, account, "may not log on: not in the group {}", rights::GROUP),
            Err(error) => warn!(%user, account, "can't log on: {error:#}"),
        }
    }
    Ok(())
}

/// Runs the front door with the arguments after [`ARG`].
pub fn main(args: impl Iterator<Item = String>) -> Result<()> {
    let args = Args::parse_from(std::iter::once("macrdp --front-door".to_owned()).chain(args));
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,sspi=info"));
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(io::stderr).with_ansi(false).init();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    tokio::task::LocalSet::new().block_on(&runtime, run(args))
}

/// Serves one client on `stream`, with everything that [`run`] would find on the Mac given instead.
#[cfg(test)]
pub async fn serve_for_test<S, M: Mac + 'static>(
    stream: S,
    config: KerberosServerConfig,
    tls: TlsAcceptor,
    public_key: Vec<u8>,
    users: Option<PathBuf>,
    mac: M,
    guard: Option<Box<dyn ConnectionHandler>>,
) where
    S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
{
    let turns = Turns::new(mac);
    let door = FrontDoor {
        config,
        tls,
        public_key,
        users,
        turns,
        off_screen_desktops: false,
        redirect_clients: false,
        guard: Mutex::new(guard),
    };
    door.serve(stream, ([192, 0, 2, 7], 50123).into(), ([192, 0, 2, 1], 3389).into(), ()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_are_redirected_unless_turned_off() {
        let redirects = |more: &[&str]| {
            let args = ["door", "--kerberos-keytab", "k", "--cert-dir", "c"];
            Args::try_parse_from(args.iter().chain(more)).unwrap().redirect_clients
        };
        assert!(redirects(&[]));
        assert!(redirects(&["--redirect-clients", "--off-screen-desktops"]));
        assert!(!redirects(&["--redirect-clients=false"]));
    }

    #[test]
    fn system_accounts_and_unknown_ones_get_no_session() {
        assert!(destination("root").unwrap_err().to_string().contains("system account"));
        assert!(format!("{:#}", destination("no-such-account-here").unwrap_err()).contains("no Mac account"));
    }
}
