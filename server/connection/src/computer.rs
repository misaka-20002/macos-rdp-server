//! The Mac's computer account in Active Directory, in place of a service account and its keytab. macOS itself isn't
//! in the domain. As on Windows, only this side knows the password and changes it regularly.
//!
//! There may be a keytab as well. A name belongs to one account of the domain at a time, so the domain is asked again and
//! again which one that is, and that one is used. Whoever moves the name from one to the other, or back, does it in the
//! domain only, and nobody is disconnected.
//!
//! See ../docs/computer-account-design.zh.md.

use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, ensure, Context as _, Result};
use ironrdp_tokio::reqwest::ReqwestNetworkClient;
use link::check::Computer;
use link::read_private_file;
use picky_krb::crypto::CipherSuite;
use serde::{Deserialize, Serialize};
use sspi::builders::ChangePasswordBuilder;
use sspi::generator::{Generator, GeneratorState, NetworkRequest};
use sspi::kerberos::ServerProperties;
use sspi::{
    AuthIdentity, BufferType, ClientRequestFlags, CredentialsBuffers, DataRepresentation, ErrorKind, KdcResolution,
    Kerberos, KerberosConfig, KerberosServerConfig, SecurityBuffer, SecurityStatus, ServerRequestFlags, Sspi,
    SspiImpl as _, Username,
};
use tokio::sync::watch;
use tracing::instrument::WithSubscriber as _;
use tracing::subscriber::NoSubscriber;
use tracing::{info, warn};
use zeroize::Zeroizing;

const SERVICE: &str = "TERMSRV";
/// As in ../../../macrdp-kerberos/src/kerberos.rs.
const MAX_TIME_SKEW: Duration = Duration::from_secs(5 * 60);

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;
/// As Windows does.
const PASSWORD_AGE: u64 = 30 * DAY;
/// Tickets made with the last password are good for 10 hours, unless the domain says otherwise.
const OLD_TICKETS: u64 = DAY;
/// How often to look at the file and the clock, since a timer stands still while the Mac sleeps, and beside a keytab
/// at whose the name is: nobody can log on from when it changes hands until this is noticed.
const LOOK: Duration = Duration::from_secs(15);
/// For an answer to one message.
const ANSWER: Duration = Duration::from_secs(20);

type Password = Zeroizing<String>;

#[derive(Clone, Serialize, Deserialize)]
struct Previous {
    password: Password,
    /// Seconds since 1970, as all times here.
    until: u64,
}

/// What is on disk.
#[derive(Clone, Serialize, Deserialize)]
struct Account {
    /// What clients connect to.
    name: String,
    realm: String,
    /// Without the $.
    account: String,
    password: Password,
    /// On its way to the domain: it may be there or not. Kept until it is known to work.
    next: Option<Password>,
    /// For tickets that clients still have.
    #[serde(default)]
    previous: Option<Previous>,
    /// None while the password is the one-time one that the administrator typed.
    #[serde(default)]
    changed: Option<u64>,
    /// The name was this account's when the domain was last asked. Only of interest beside a keytab.
    #[serde(default)]
    has_name: bool,
}

impl Account {
    fn load(path: &Path) -> Result<Self> {
        let bytes = read_private_file(path, "computer account")?;
        let account: Self = serde_json::from_slice(&bytes).with_context(|| format!("computer account {}", path.display()))?;
        for name in [&account.name, &account.realm, &account.account] {
            ensure!(is_host(name), "computer account: \"{name}\" is not a name");
        }
        Ok(account)
    }

    /// After this returns, the file is there even if the power goes.
    fn save(&self, path: &Path) -> Result<()> {
        let new = path.with_extension("new");
        // An interrupted save may have left one.
        let _ = fs::remove_file(&new);
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&new)?;
        file.write_all(&Zeroizing::new(serde_json::to_vec(self)?))?;
        file.sync_all()?;
        fs::rename(&new, path)?;
        File::open(path.parent().context("no folder")?)?.sync_all()?;
        Ok(())
    }

    /// `next` works.
    fn adopt(&mut self, next: Password, now: u64) {
        let password = std::mem::replace(&mut self.password, next);
        self.previous = Some(Previous { password, until: now + OLD_TICKETS });
        self.next = None;
        self.changed = Some(now);
    }

    fn is_due(&self, now: u64) -> bool {
        // A clock that was wrong must not put it off for years.
        self.changed.is_none_or(|changed| now >= changed + PASSWORD_AGE || changed > now + DAY)
    }

    fn user(&self) -> String {
        format!("{}$", self.account)
    }
}

fn is_host(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
}

/// 64 characters, 6 bits each.
fn random_password() -> Result<Password> {
    const CHARACTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut bytes = Zeroizing::new([0; 64]);
    File::open("/dev/urandom")?.read_exact(&mut *bytes)?;
    Ok(Zeroizing::new(bytes.iter().map(|byte| char::from(CHARACTERS[usize::from(byte % 64)])).collect()))
}

/// Why the domain didn't do something.
#[derive(Debug)]
enum Trouble {
    Silent(String),
    Refused(String),
    /// Nothing to do with the domain.
    Here(String),
}

impl Trouble {
    fn of(error: &sspi::Error) -> Self {
        // What follows is for programs.
        let text = error.description.split(". Additional error").next().unwrap_or_default().to_owned();
        match error.error_type {
            ErrorKind::NoAuthenticatingAuthority => Self::Silent(text),
            _ => Self::Refused(text),
        }
    }

    fn here(error: impl Into<anyhow::Error>) -> Self {
        Self::Here(format!("{:#}", error.into()))
    }
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Silent(text) => write!(f, "no domain controller answers: {text}"),
            Self::Refused(text) => write!(f, "the domain refuses: {text}"),
            Self::Here(text) => f.write_str(text),
        }
    }
}

/// The domain controllers, as far as the account needs them.
trait Domain {
    /// Forget which one answered last.
    fn start(&mut self);
    /// Returns the salt of the account's keys.
    async fn log_on(&mut self, account: &Account, password: &Password) -> Result<String, Trouble>;
    async fn change(&mut self, account: &Account, new: &Password) -> Result<(), Trouble>;
    /// Refused unless clients that ask for the account's name get to the account.
    async fn has_name(&mut self, account: &Account) -> Result<(), Trouble>;
}

struct Controllers {
    given: Option<url::Url>,
    /// The others learn of a change later.
    answered: Option<url::Url>,
}

impl Controllers {
    fn new(kdc: Option<&str>) -> Result<Self> {
        Ok(Self { given: kdc.map(kdc_url).transpose()?, answered: None })
    }

    fn config(&self, account: &Account) -> KerberosConfig {
        let kdc = self.answered.clone().or_else(|| self.given.clone());
        KerberosConfig::new(KdcResolution::KdcUrl(kdc), account.name.clone())
    }
}

fn kdc_url(kdc: &str) -> Result<url::Url> {
    let kdc = if kdc.contains("://") { kdc.to_owned() } else { format!("tcp://{kdc}:88") };
    kdc.parse().with_context(|| format!("--kdc {kdc}"))
}

impl Domain for Controllers {
    fn start(&mut self) {
        self.answered = None;
    }

    async fn log_on(&mut self, account: &Account, password: &Password) -> Result<String, Trouble> {
        let properties = properties(account, password, Arc::default()).map_err(Trouble::here)?;
        let mut kerberos =
            Kerberos::new_server_from_config(self.config(account), properties).map_err(|error| Trouble::of(&error))?;
        let own = answer(kerberos.request_own_ticket()).await?;
        self.answered = kerberos.get_kdc().map(|(_, kdc)| kdc);
        Ok(own.salt)
    }

    async fn change(&mut self, account: &Account, new: &Password) -> Result<(), Trouble> {
        let change = ChangePasswordBuilder::new()
            .with_domain_name(&account.realm)
            .with_account_name(account.user())
            .with_old_password(account.password.as_str())
            .with_new_password(new.as_str())
            .with_output(&mut [])
            .build()
            .map_err(|error| Trouble::of(&error))?;
        let mut kerberos =
            Kerberos::new_client_from_config(self.config(account)).map_err(|error| Trouble::of(&error))?;
        let asks = Sspi::change_password(&mut kerberos, change).map_err(|error| Trouble::of(&error))?;
        answer(asks).await
    }

    /// The account logs on to its own service, user to user, as mstsc does with the account of a person.
    async fn has_name(&mut self, account: &Account) -> Result<(), Trouble> {
        let of = |error: sspi::Error| Trouble::of(&error);
        let properties = properties(account, &account.password, Arc::default()).map_err(Trouble::here)?;
        let mut mine = properties.user.clone();
        let mut credentials = mine.clone();
        let mut client = Kerberos::new_client_from_config(self.config(account)).map_err(of)?;
        let mut service = Kerberos::new_server_from_config(self.config(account), properties).map_err(of)?;
        let target = format!("{SERVICE}/{}", account.name);
        let mut to_client = Vec::new();
        for _ in 0..6 {
            let mut input = [SecurityBuffer::new(to_client, BufferType::Token)];
            let mut output = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
            let mut step = client
                .initialize_security_context()
                .with_credentials_handle(&mut credentials)
                .with_context_requirements(ClientRequestFlags::MUTUAL_AUTH | ClientRequestFlags::USE_SESSION_KEY)
                .with_target_data_representation(DataRepresentation::Native)
                .with_target_name(&target)
                .with_input(&mut input)
                .with_output(&mut output);
            let client_is = answer(client.initialize_security_context_impl(&mut step).map_err(of)?).await?.status;
            let [token] = output;
            if token.buffer.is_empty() {
                return if client_is == SecurityStatus::Ok { Ok(()) } else { break };
            }
            let mut input = [token];
            let mut output = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
            let step = service
                .accept_security_context()
                .with_credentials_handle(&mut mine)
                .with_context_requirements(ServerRequestFlags::MUTUAL_AUTH | ServerRequestFlags::USE_SESSION_KEY)
                .with_target_data_representation(DataRepresentation::Native)
                .with_input(&mut input)
                .with_output(&mut output);
            let service_is = answer(service.accept_security_context_impl(step).map_err(of)?).await?.status;
            let [token] = output;
            to_client = token.buffer;
            if client_is == SecurityStatus::Ok && service_is == SecurityStatus::Ok && to_client.is_empty() {
                return Ok(());
            }
        }
        Err(Trouble::Refused("the logon doesn't end".to_owned()))
    }
}

async fn answer<T: Send>(
    mut asks: Generator<'_, NetworkRequest, sspi::Result<Vec<u8>>, sspi::Result<T>>,
) -> Result<T, Trouble> {
    let mut network = ReqwestNetworkClient::new();
    let mut state = asks.start();
    loop {
        match state {
            GeneratorState::Suspended(request) => {
                let answer = match tokio::time::timeout(ANSWER, network.send_request(&request)).await {
                    Ok(answer) => answer.map_err(|error| error.report().to_string()),
                    Err(_) => Err("it took too long".to_owned()),
                };
                state = asks.resume(answer.map_err(|error| {
                    sspi::Error::new(ErrorKind::NoAuthenticatingAuthority, format!("{}: {error}", request.url))
                }));
            }
            GeneratorState::Completed(end) => return end.map_err(|error| Trouble::of(&error)),
        }
    }
}

type SeenTickets = Arc<Mutex<sspi::kerberos::server::AuthenticatorsCache>>;

fn properties(account: &Account, password: &Password, seen: SeenTickets) -> Result<ServerProperties> {
    // Active Directory takes no service name here.
    let username = Username::new_down_level_logon_name(&account.user(), &account.realm)
        .map_err(|error| anyhow!("computer account: {error}"))?;
    let identity = AuthIdentity { username, password: password.as_str().to_owned().into() };
    let credentials = CredentialsBuffers::AuthIdentity(identity.into());
    ServerProperties::new(&[SERVICE, &account.name], Some(credentials), MAX_TIME_SKEW, None, seen)
        .map_err(|error| anyhow!("Kerberos server properties: {error}"))
}

/// Does what is due. Afterwards `account` is right as far as the domain tells, and so is the file. The salt is returned
/// if one of the passwords works, along with what went wrong nevertheless.
async fn keep(
    account: &mut Account,
    path: &Path,
    domain: &mut impl Domain,
    now: u64,
) -> (Option<String>, Result<(), Trouble>) {
    domain.start();
    let mut salt = None;
    // The change may have been made without this side getting to know.
    if let Some(next) = account.next.clone() {
        match domain.log_on(account, &next).await {
            Ok(works) => {
                info!("the changed password of the computer account works");
                salt = Some(works);
                account.adopt(next, now);
                if let Err(error) = account.save(path) {
                    return (salt, Err(Trouble::here(error)));
                }
            }
            Err(Trouble::Refused(_)) => {}
            Err(trouble) => return (None, Err(trouble)),
        }
    }
    let salt = match salt {
        Some(salt) => salt,
        None => match domain.log_on(account, &account.password.clone()).await {
            Ok(salt) => salt,
            Err(trouble) => return (None, Err(trouble)),
        },
    };
    if account.previous.as_ref().is_some_and(|previous| now >= previous.until) {
        account.previous = None;
        if let Err(error) = account.save(path) {
            return (Some(salt), Err(Trouble::here(error)));
        }
    }
    if !account.is_due(now) {
        return (Some(salt), Ok(()));
    }

    // One that was sent before is sent again: another domain controller may have taken it.
    let next = match account.next.clone().map_or_else(random_password, Ok) {
        Ok(next) => next,
        Err(error) => return (Some(salt), Err(Trouble::here(error))),
    };
    account.next = Some(next.clone());
    if let Err(error) = account.save(path) {
        return (Some(salt), Err(Trouble::here(error)));
    }
    let changed = domain.change(account, &next).await;
    match domain.log_on(account, &next).await {
        Ok(salt) => {
            account.adopt(next, now);
            info!("changed the password of the computer account");
            let saved = account.save(path).map_err(Trouble::here);
            (Some(salt), saved)
        }
        Err(trouble) => (Some(salt), Err(changed.err().unwrap_or(trouble))),
    }
}

/// Only one of the running service and a join may change the file. None if the other one does.
fn lock(path: &Path, wait: bool) -> Result<Option<File>> {
    let file = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(path.with_extension("lock"))?;
    if wait {
        file.lock()?;
    } else if file.try_lock().is_err() {
        return Ok(None);
    }
    Ok(Some(file))
}

/// Takes the account over from the administrator: `from` has its names and the one-time password. The running service
/// finds it at `path` soon. Returns whether the Mac's name is the account's already.
pub async fn join(from: &Path, path: &Path, kdc: Option<&str>) -> Result<bool> {
    join_with(from, path, &mut Controllers::new(kdc)?, now()).await
}

async fn join_with(from: &Path, path: &Path, domain: &mut impl Domain, now: u64) -> Result<bool> {
    let mut account = Account::load(from)?;
    account.realm.make_ascii_uppercase();
    let _lock = lock(path, true)?;
    // It isn't the service's before it works. If the last try was interrupted, the domain may have the next password.
    let joining = path.with_extension("joining");
    match Account::load(&joining) {
        Ok(last) if (&last.account, &last.realm, &last.password) == (&account.account, &account.realm, &account.password) => {
            account.next = last.next;
        }
        _ => {}
    }
    account.save(&joining)?;
    keep(&mut account, &joining, domain, now).await.1.map_err(|trouble| anyhow!("{trouble}"))?;
    account.has_name = domain.has_name(&account).with_subscriber(NoSubscriber::default()).await.is_ok();
    account.save(path)?;
    fs::remove_file(&joining)?;
    Ok(account.has_name)
}

/// Refusals in a row until the name counts as another account's: the domain may have a bad moment.
const REFUSALS: u32 = 2;

/// Keeps the account, and tells the service what clients can log on with.
pub struct Keeper {
    path: PathBuf,
    /// None as long as the Mac hasn't joined.
    account: Option<Account>,
    keytab: Option<KerberosServerConfig>,
    names: Vec<String>,
    kdc: Option<String>,
    /// Of the account's keys, once the domain has said it.
    salt: Option<String>,
    /// When there is something to do for the password.
    again: u64,
    refusals: u32,
    trouble: Option<String>,
    /// One for all configurations, or a ticket could be used again after a change.
    seen: SeenTickets,
}

impl Keeper {
    /// `names` are what clients connect to besides the account's own.
    pub fn open(path: PathBuf, keytab: Option<KerberosServerConfig>, mut names: Vec<String>, kdc: Option<String>) -> Result<Self> {
        let account = if path.exists() { Some(Account::load(&path)?) } else { None };
        ensure!(account.is_some() || keytab.is_some(), "neither a keytab nor a computer account");
        // Clients go on using it after the change to the account.
        names.extend(keytab.iter().map(|keytab| keytab.kerberos_config.client_computer_name.clone()));
        let (salt, trouble, seen) = (None, None, Arc::default());
        Ok(Self { path, account, keytab, names, kdc, salt, again: 0, refusals: 0, trouble, seen })
    }

    /// All that clients can use, the account's own first.
    pub fn names(&self) -> Vec<String> {
        let own = self.account.as_ref().map(|account| account.name.clone());
        crate::with_short(own.into_iter().chain(self.names.iter().cloned()).collect())
    }

    /// The account, if clients log on with it and not with the keytab.
    fn in_use(&self) -> Option<&Account> {
        self.account.as_ref().filter(|account| account.has_name || self.keytab.is_none())
    }

    /// For the check of the setup.
    pub fn state(&self) -> Option<Computer> {
        let account = self.account.as_ref()?;
        Some(Computer {
            account: account.account.clone(),
            name: account.name.clone(),
            realm: account.realm.clone(),
            in_use: self.in_use().is_some(),
            days: account.changed.map(|changed| now().saturating_sub(changed) / DAY),
            trouble: self.trouble.clone(),
        })
    }

    /// Before the domain has answered, only mstsc can log on with the account: it needs no more than the password.
    pub fn config(&self) -> Result<KerberosServerConfig> {
        let account = match (self.in_use(), &self.keytab) {
            (Some(account), _) => account,
            (None, Some(keytab)) => return Ok(keytab.clone()),
            (None, None) => return Err(anyhow!("no computer account")),
        };
        let mut keys = Vec::new();
        if let Some(salt) = &self.salt {
            let previous = account.previous.as_ref().map(|previous| &previous.password);
            for password in std::iter::once(&account.password).chain(previous) {
                let key = CipherSuite::Aes256CtsHmacSha196
                    .cipher()
                    .generate_key_from_password(password.as_bytes(), salt.as_bytes())
                    .map_err(|error| anyhow!("the account's key: {error}"))?;
                keys.push(Zeroizing::new(key));
            }
        }
        let mut properties = properties(account, &account.password, Arc::clone(&self.seen))?;
        let names = std::iter::once(&account.name).chain(&self.names).cloned().collect();
        for name in crate::with_short(names) {
            ensure!(is_host(&name), "--names: \"{name}\" is not a host name");
            if keys.is_empty() {
                // The name is served all the same, with the key of the ticket that is requested for each client.
                properties.add_service_key(&[SERVICE, &name], random_password()?.as_bytes()[..32].to_vec().into())?;
            }
            for key in &keys {
                properties.add_service_key(&[SERVICE, &name], key.to_vec().into())?;
            }
        }
        let kdc = self.kdc.as_deref().map(kdc_url).transpose()?;
        Ok(KerberosServerConfig {
            kerberos_config: KerberosConfig::new(KdcResolution::KdcUrl(kdc), account.name.clone()),
            server_properties: properties,
        })
    }

    /// Doesn't end.
    pub async fn run(mut self, configs: watch::Sender<KerberosServerConfig>, states: watch::Sender<Option<Computer>>) {
        let mut domain = match Controllers::new(self.kdc.as_deref()) {
            Ok(domain) => domain,
            // The first configuration had it too.
            Err(error) => return warn!("{error:#}"),
        };
        loop {
            self.look(&mut domain, now()).await;
            match self.config() {
                Ok(config) => drop(configs.send(config)),
                Err(error) => warn!("computer account: {error:#}"),
            }
            let _ = states.send(self.state());
            tokio::time::sleep(LOOK).await;
        }
    }

    async fn look(&mut self, domain: &mut impl Domain, now: u64) {
        // The next time, if there is a join right now.
        let lock = lock(&self.path, false).unwrap_or_else(|error| {
            warn!("computer account: {error:#}");
            None
        });
        if lock.is_none() {
            return;
        }
        if let Err(error) = self.read() {
            warn!("computer account: {error:#}");
        }
        let Some(account) = &mut self.account else { return };
        if now >= self.again {
            let (salt, end) = keep(account, &self.path, domain, now).await;
            self.salt = salt.or(self.salt.take());
            self.again = again(account, end.as_ref().err(), now);
            self.trouble = end.err().map(|trouble| trouble.to_string());
            if let Some(trouble) = &self.trouble {
                warn!("computer account: {trouble}");
            }
        }
        if self.keytab.is_none() || self.salt.is_none() {
            return;
        }
        // The library calls it an error if the name is another account's.
        let has_name = match domain.has_name(account).with_subscriber(NoSubscriber::default()).await {
            Ok(()) => true,
            Err(Trouble::Refused(_)) if self.refusals + 1 >= REFUSALS => false,
            Err(Trouble::Refused(_)) => {
                self.refusals += 1;
                return;
            }
            // Nobody can log on now with either of them.
            Err(_) => return,
        };
        self.refusals = 0;
        if has_name != account.has_name {
            info!(name = account.name, has_name, "the domain gave the name away: clients log on with the other key");
            account.has_name = has_name;
            if let Err(error) = account.save(&self.path) {
                warn!("computer account: {error:#}");
            }
        }
    }

    /// The Mac may have joined since, or joined again.
    fn read(&mut self) -> Result<()> {
        let account = if self.path.exists() { Some(Account::load(&self.path)?) } else { None };
        let password = |account: &Option<Account>| account.as_ref().map(|account| account.password.clone());
        if password(&account) != password(&self.account) {
            (self.salt, self.again, self.refusals) = (None, 0, 0);
        }
        self.account = account;
        Ok(())
    }
}

/// When there is something to do next.
fn again(account: &Account, trouble: Option<&Trouble>, now: u64) -> u64 {
    match trouble {
        Some(Trouble::Refused(_)) => now + HOUR,
        Some(_) => now + 10 * 60,
        None => {
            let due = account.changed.unwrap_or(now) + PASSWORD_AGE;
            account.previous.as_ref().map_or(due, |previous| due.min(previous.until))
        }
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

#[cfg(test)]
#[path = "computer_tests.rs"]
mod tests;
