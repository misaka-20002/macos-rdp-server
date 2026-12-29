//! The front door (`macrdp --front-door`): one listener for a Mac that several people share, each with a Mac account
//! and an Active Directory account of their own.
//!
//! It runs as root, so only it can read the keytab. It logs a client on with Kerberos, looks up the Mac account that
//! goes with the Active Directory user, and passes the client on to the server that runs in that account
//! ([`crate::session_socket`]). Sessions of different accounts are independent of each other.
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
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _};
use tokio::net::UnixStream;
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;
use tracing::{info, warn};

use crate::kerberos::AllowedUser;
use crate::{auth_guard, kerberos, local_socket, proxy_v2, session_socket, tcp_drop};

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
    /// Who may log on, one `user@REALM = mac-account` per line. Changes count from the next logon.
    #[arg(long)]
    users: PathBuf,
    /// Directory of cert.pem and key.pem, made on the first run.
    #[arg(long)]
    cert_dir: PathBuf,
}

/// Which Mac account each Active Directory user gets.
#[derive(Debug)]
struct Users(Vec<(AllowedUser, String)>);

impl Users {
    fn parse(text: &str) -> Result<Self> {
        let mut users: Vec<(AllowedUser, String)> = Vec::new();
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let entry = || -> Result<_> {
                let (user, account) = line.split_once('=').context("not of the form user@REALM = mac-account")?;
                let (user, account) = (AllowedUser::parse(user.trim())?, account.trim());
                if account.is_empty() || account.contains(|c: char| c.is_whitespace() || c == '/' || c == '=') {
                    bail!("{account:?} is not a Mac account name");
                }
                if users.iter().any(|(other, _)| other.is(&user)) {
                    bail!("{user} is there twice");
                }
                Ok((user, account.to_owned()))
            };
            users.push(entry().with_context(|| format!("line {}", number + 1))?);
        }
        Ok(Self(users))
    }

    fn account(&self, client: &ClientPrincipal) -> Option<&str> {
        self.0
            .iter()
            .find(|(user, _)| user.matches(client.components(), client.realm()))
            .map(|(_, account)| account.as_str())
    }
}

/// Where the server of a Mac account takes its clients.
#[derive(Debug)]
struct Destination {
    uid: u32,
    socket: PathBuf,
}

fn destination(account: &str) -> Result<Destination> {
    let (uid, home) = local_socket::account(account)
        .with_context(|| format!("looking up the Mac account {account}"))?
        .with_context(|| format!("there is no Mac account {account}"))?;
    if uid < FIRST_PERSON_UID {
        bail!("{account} is a system account");
    }
    Ok(Destination { uid, socket: local_socket::app_support_path_in(&home, session_socket::SOCKET_NAME) })
}

/// The same configuration for every client, with an authorizer that puts the client's Mac account in the cell.
fn auth_for(config: &KerberosServerConfig, users: Users) -> (KerberosAuth, Arc<Mutex<Option<String>>>) {
    let found = Arc::new(Mutex::new(None));
    let cell = Arc::clone(&found);
    let authorizer = KerberosAuthorizer::new(move |client: &ClientPrincipal| {
        let account = users.account(client).map(str::to_owned);
        let name = format!("{}@{}", client.components().join("/"), client.realm());
        match &account {
            Some(account) => info!(client = name, account, "Kerberos logon accepted"),
            None => warn!(client = name, "Kerberos logon refused: not in the list of users"),
        }
        let ok = account.is_some();
        *cell.lock().unwrap_or_else(PoisonError::into_inner) = account;
        ok
    });
    (KerberosAuth { config: config.clone(), authorizer }, found)
}

/// Connects to the server at `to` and gives it `client`, which came from `peer`.
async fn hand_over<S>(client: &AdmittedClient<S>, peer: SocketAddr, local: SocketAddr, to: &Destination) -> Result<UnixStream> {
    let mut server = UnixStream::connect(&to.socket).await.with_context(|| {
        format!("no server takes clients at {}; is the user logged in to the Mac?", to.socket.display())
    })?;
    let uid = server.peer_cred().context("reading who serves the socket")?.uid();
    if uid != to.uid {
        bail!("{} is served by user {uid}, not {}", to.socket.display(), to.uid);
    }
    let mut first = proxy_v2::encode(peer, local);
    first.extend_from_slice(&client.replay);
    server.write_all(&first).await.context("passing the client on")?;
    Ok(server)
}

struct FrontDoor<F> {
    config: KerberosServerConfig,
    tls: TlsAcceptor,
    public_key: Vec<u8>,
    users: PathBuf,
    destination: F,
    /// The login lockout and the audit log, as in a server without a front door.
    guard: Mutex<Option<Box<dyn ConnectionHandler>>>,
}

impl<F: Fn(&str) -> Result<Destination>> FrontDoor<F> {
    fn guard<T>(&self, call: impl FnOnce(&mut dyn ConnectionHandler) -> T) -> Option<T> {
        let mut guard = self.guard.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_mut().map(|guard| call(guard.as_mut()))
    }

    /// Whether the lockout lets `peer` try.
    fn accepts(&self, peer: SocketAddr) -> bool {
        self.guard(|guard| guard.on_accept(peer)).unwrap_or(true)
    }

    async fn log_on<S>(&self, stream: S, peer: SocketAddr) -> Result<(AdmittedClient<S>, String), ServerError>
    where
        S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
    {
        let users = crate::read_private_file(&self.users, "list of users")
            .and_then(|text| Users::parse(std::str::from_utf8(&text)?))
            .map_err(|e| ServerError::reason("list of users", format!("{e:#}")))?;
        let (auth, account) = auth_for(&self.config, users);
        let verdict = |accepted: bool, reason: Option<&str>| {
            self.guard(|guard| guard.on_authenticated_from(Some(peer), accepted, reason));
        };
        let admitted = tokio::time::timeout(
            LOGON_TIMEOUT,
            admit_client(stream, &self.tls, self.public_key.clone(), auth, verdict),
        )
        .await
        .map_err(|_| ServerError::reason("logon", "took too long"))??;
        let account = account.lock().unwrap_or_else(PoisonError::into_inner).take();
        // CredSSP doesn't succeed without the authorizer.
        let account = account.ok_or_else(|| ServerError::reason("logon", "no Mac account"))?;
        Ok((admitted, account))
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
        let (mut client, account) = match logon {
            Ok(logon) => logon,
            Err(error) => {
                warn!(%peer, error = reason, "logon failed");
                self.guard(|guard| guard.on_disconnected(peer, started.elapsed(), Some(&error)));
                return;
            }
        };
        let server = async {
            let to = (self.destination)(&account)?;
            tokio::time::timeout(HAND_OVER_TIMEOUT, hand_over(&client, peer, local, &to))
                .await
                .context("the account's server doesn't answer")?
        };
        match server.await {
            Ok(mut server) => {
                info!(%peer, account, "passed on to the account's server");
                client.replay = Vec::new();
                // An error here is a connection that broke, which ends the session like any other end.
                let end = tokio::io::copy_bidirectional(&mut client.stream, &mut server).await;
                info!(%peer, account, seconds = started.elapsed().as_secs(), error = ?end.err(), "session ended");
            }
            Err(error) => {
                warn!(%peer, account, error = format!("{error:#}"), "can't pass the client on");
                let _ = client.stream.shutdown().await;
            }
        }
        self.guard(|guard| guard.on_disconnected(peer, started.elapsed(), None));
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
    check_users(&args.users)?;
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
        destination,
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

/// Refuses to start with a list that would refuse everyone later.
fn check_users(path: &Path) -> Result<()> {
    let text = crate::read_private_file(path, "list of users")?;
    let users = Users::parse(std::str::from_utf8(&text)?).with_context(|| path.display().to_string())?;
    if users.0.is_empty() {
        bail!("{} names nobody", path.display());
    }
    for (user, account) in &users.0 {
        match destination(account) {
            Ok(_) => info!(%user, account, "may log on"),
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
pub async fn serve_for_test<S>(
    stream: S,
    config: KerberosServerConfig,
    tls: TlsAcceptor,
    public_key: Vec<u8>,
    users: PathBuf,
    (uid, socket): (u32, PathBuf),
    guard: Option<Box<dyn ConnectionHandler>>,
) where
    S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
{
    let destination = move |account: &str| -> Result<Destination> {
        assert_eq!(account, "alice-mac");
        Ok(Destination { uid, socket: socket.clone() })
    };
    let door = FrontDoor { config, tls, public_key, users, destination, guard: Mutex::new(guard) };
    door.serve(stream, ([192, 0, 2, 7], 50123).into(), ([192, 0, 2, 1], 3389).into(), ()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn users_are_one_per_line() {
        let users = Users::parse("# staff\n\nalice@EXAMPLE.COM = alice\nbob@EXAMPLE.COM=bob.b\n").unwrap();
        let accounts: Vec<_> = users.0.iter().map(|(user, account)| (user.to_string(), account.as_str())).collect();
        assert_eq!(accounts, [("alice@EXAMPLE.COM".to_owned(), "alice"), ("bob@EXAMPLE.COM".to_owned(), "bob.b")]);
    }

    #[test]
    fn a_line_that_is_not_understood_is_refused() {
        for text in [
            "alice@EXAMPLE.COM",
            "alice = alice",
            "alice@EXAMPLE.COM =",
            "alice@EXAMPLE.COM = al ice",
            "alice@EXAMPLE.COM = ../alice",
            "alice@EXAMPLE.COM = alice\nALICE@example.com = bob",
        ] {
            let error = format!("{:#}", Users::parse(text).unwrap_err());
            assert!(error.starts_with("line "), "{text:?}: {error}");
        }
    }

    #[test]
    fn system_accounts_and_unknown_ones_get_no_session() {
        assert!(destination("root").unwrap_err().to_string().contains("system account"));
        assert!(format!("{:#}", destination("no-such-account-here").unwrap_err()).contains("no Mac account"));
    }
}
