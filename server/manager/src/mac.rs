//! The Mac that this runs on.

use std::os::unix::fs::{chown, DirBuilderExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context as _, Result};
use link::control::Places;
use manager::check::{is_active, sleeps_after, Account, System};
use manager::turns::{Facts, Person, Screen, LOGIN_WINDOW};
use manager::{Card, Mac};
use tokio::net::UnixStream;
use tracing::{info, warn};

use crate::login_sessions::{has_desktop, is_left_over, Session};
use crate::peer_signature::Provider;
use crate::rights::{self, Accounts as _, Users};
use crate::{console, local_socket, login_card, Args};

/// macOS keeps the user IDs below this for itself.
const FIRST_PERSON: u32 = 500;
/// How long macOS may take to end a login session.
const END_TIME: Duration = Duration::from_secs(20);

struct ThisMac {
    service_uid: u32,
    service: Provider,
    agent: Provider,
    /// The installed app has the same identifier, and its drivers have it at the beginning of theirs.
    app: String,
    agent_job: String,
    users: Option<PathBuf>,
    /// Without a domain.
    local: bool,
}

pub async fn run(args: Args) -> Result<()> {
    // SAFETY: it can't fail.
    ensure!(unsafe { libc::geteuid() } == 0, "the manager runs as root");
    ensure!(args.service_uid != 0, "the connection service must not run as root");
    let places = Places::new(&args.run);
    for (folder, owner) in [(args.run.clone(), 0), (places.service_folder(), args.service_uid)] {
        if let Err(error) = std::fs::DirBuilder::new().mode(0o755).create(&folder) {
            ensure!(error.kind() == std::io::ErrorKind::AlreadyExists, "{}: {error}", folder.display());
        }
        chown(&folder, Some(owner), Some(0))?;
        let info = std::fs::symlink_metadata(&folder)?;
        ensure!(info.is_dir() && info.uid() == owner && info.mode() & 0o022 == 0, "{} is open to others", folder.display());
    }
    let signed = |identifier: &str| {
        Provider::of_this_signer(identifier).context("this program isn't signed with a certificate")
    };
    let mac = ThisMac {
        service_uid: args.service_uid,
        service: signed(&args.service_identifier)?,
        agent: signed(&args.agent_identifier)?,
        app: args.agent_identifier,
        agent_job: args.agent_job,
        users: args.users,
        local: args.local,
    };
    manager::run(mac, &places).await
}

fn launchctl(arguments: &[&str]) -> bool {
    match Command::new("/bin/launchctl").args(arguments).output() {
        Ok(done) => done.status.success(),
        Err(error) => {
            warn!(%error, "can't run launchctl");
            false
        }
    }
}

/// What a command prints, if it works.
fn printed(program: &str, arguments: &[&str]) -> Option<String> {
    let done = Command::new(program).args(arguments).output().ok()?;
    done.status.success().then(|| String::from_utf8_lossy(&done.stdout).into_owned())
}

fn users(path: &Path) -> Result<Users> {
    let text = link::read_private_file(path, "list of users")?;
    Users::parse(std::str::from_utf8(&text)?).with_context(|| path.display().to_string())
}

/// Ends a login session whose account is gone, if it has the user ID of a person who comes: macOS would open it to them.
fn end_left_over(uid: u32) -> Result<()> {
    let find = |name: &str| Ok(local_socket::account(name)?.map(|(uid, _)| uid));
    let left = |session: &Session| session.uid == uid && is_left_over(session, find);
    if !console::sessions().iter().any(left) {
        return Ok(());
    }
    warn!(uid, "the account of this login session is gone: ending the session");
    launchctl(&["bootout", &format!("gui/{uid}")]);
    let end = Instant::now() + END_TIME;
    while console::sessions().iter().any(left) {
        ensure!(Instant::now() < end, "the login session of an earlier account with the user ID {uid} doesn't end");
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

impl ThisMac {
    /// The accounts of people, with the domain accounts that open them.
    fn accounts(&self) -> Result<Vec<Account>> {
        let named = self.users.as_deref().map(users).transpose()?.unwrap_or_default();
        let linked = rights::ThisMac.linked()?;
        let mut accounts = Vec::new();
        for line in rights::dscl(&["-list", "/Users", "UniqueID"])?.lines() {
            let Some((account, uid)) = line.split_once(char::is_whitespace) else { continue };
            let Ok(uid) = uid.trim().parse::<i64>() else { continue };
            let Some(uid) = u32::try_from(uid).ok().filter(|uid| *uid >= FIRST_PERSON) else { continue };
            // The list counts more than the links of Platform SSO, as in `rights::account_of`.
            let links = linked.0.iter().filter(|(user, whose)| {
                !named.names(whose) && !named.0.iter().any(|(other, _)| other.is(user))
            });
            let users = named.0.iter().chain(links).filter(|(_, whose)| whose == account);
            accounts.push(Account {
                uid,
                account: account.to_owned(),
                users: users.map(|(user, _)| user.to_string()).collect(),
                may_log_on: rights::ThisMac.may_log_on(account).unwrap_or(false),
                has_card: login_card::exists(uid),
                logged_in: has_desktop(uid),
            });
        }
        Ok(accounts)
    }
}

impl Facts for ThisMac {
    fn has_card(&self, uid: u32) -> bool {
        login_card::exists(uid) && has_desktop(uid)
    }

    fn has_desktop(&self, uid: u32) -> bool {
        has_desktop(uid)
    }
}

#[async_trait::async_trait(?Send)]
impl Mac for ThisMac {
    fn screen(&self) -> Option<Screen> {
        Some(match console::screen()? {
            console::Screen::LoginWindow => Screen::LoginWindow,
            console::Screen::Person { uid, account, name } => Screen::Person(Person { uid, account, name }),
        })
    }

    fn person(&self, name: &[String], realm: &str) -> Result<Person> {
        let named = self.users.as_deref().map(users).transpose()?.unwrap_or_default();
        let account = match name {
            // The connection service has checked the password of this account.
            [account] if self.local => {
                ensure!(realm.is_empty(), "there is no domain");
                ensure!(rights::ThisMac.may_log_on(account)?, "{account} may not log on remotely");
                account.clone()
            }
            _ => rights::account_of(name, realm, &named, &rights::ThisMac)?,
        };
        let (uid, _) = local_socket::account(&account)?.with_context(|| format!("there is no account {account}"))?;
        if uid < FIRST_PERSON {
            bail!("{account} is an account of the system");
        }
        end_left_over(uid)?;
        let name = if self.local { account.clone() } else { format!("{}@{realm}", name.join("/")) };
        Ok(Person { uid, account, name })
    }

    fn is_service(&self, peer: &UnixStream) -> bool {
        peer.peer_cred().is_ok_and(|peer| peer.uid() == self.service_uid) && self.service.is_peer(peer)
    }

    fn agent(&self, peer: &UnixStream) -> Option<u32> {
        let uid = peer.peer_cred().ok()?.uid();
        ((uid == LOGIN_WINDOW || uid >= FIRST_PERSON) && self.agent.is_peer(peer)).then_some(uid)
    }

    async fn insert_card(&self, person: &Person) -> Result<Box<dyn Card + Send>> {
        Ok(Box::new(login_card::insert(&person.account, person.uid).await?))
    }

    fn may_check(&self, peer: &UnixStream) -> bool {
        peer.peer_cred().is_ok_and(|peer| rights::is_administrator(peer.uid()))
    }

    fn look(&self) -> (Result<Vec<Account>>, System) {
        let drivers = printed("/usr/bin/systemextensionsctl", &["list"]);
        let driver = |name: &str| drivers.as_deref().map(|list| is_active(list, &format!("{}.{name}", self.app)));
        let system = System {
            local: self.local,
            file_vault: printed("/usr/bin/fdesetup", &["status"]).map(|text| text.contains("FileVault is On")),
            sleeps_after: printed("/usr/bin/pmset", &["-g", "custom"]).and_then(|text| sleeps_after(&text)),
            card_reader: Path::new("/usr/local/libexec/SmartCardServices/drivers/ifd-macrdp.bundle").exists(),
            microphone: driver("microphone"),
            camera: driver("camera"),
        };
        (self.accounts(), system)
    }

    fn start_agent(&self, uid: u32) {
        let session = format!("gui/{uid}");
        let job = format!("{session}/{}", self.agent_job);
        let started = launchctl(&["kickstart", &job])
            || launchctl(&["bootstrap", &session, &format!("/Library/LaunchAgents/{}.plist", self.agent_job)]);
        info!(uid, started, "asked launchd for an agent");
    }

    fn end_session(&self, uid: u32) {
        let done = launchctl(&["bootout", &format!("gui/{uid}")]);
        info!(uid, done, "asked launchd to end a login that didn't get to its desktop");
    }
}
