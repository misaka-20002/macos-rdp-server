//! Logons without a domain: with the name of a Mac account and a password that is only for this service.
//!
//! NTLM proves that the client knows a password without sending it, so the service needs the password's NT hash. That
//! hash is enough to log on here, and is all that is kept. It says nothing about the Mac's password as long as the two
//! differ.

use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{ensure, Context as _, Result};
use ironrdp_server::{Credentials, PendingSession, ServerResult};
use link::read_private_file;
use md4::{Digest as _, Md4};
use secrecy::ExposeSecret as _;
use sspi::{UsernameParts, NTLM_HASH_PREFIX};
use tokio::time::{Duration, Instant};
use tracing::warn;
use zeroize::Zeroizing;

/// Of a new password, in characters. Nobody types it often: clients can keep it.
const SHORTEST: usize = 12;

/// The NT hashes by Mac account, in hexadecimal digits.
type Hashes = BTreeMap<String, String>;

fn nt_hash(password: &str) -> String {
    let units: Zeroizing<Vec<u8>> = Zeroizing::new(password.encode_utf16().flat_map(u16::to_le_bytes).collect());
    Md4::digest(units.as_slice()).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn load(path: &Path) -> Result<Hashes> {
    if !path.exists() {
        return Ok(Hashes::new());
    }
    serde_json::from_slice(&read_private_file(path, "remote passwords")?).with_context(|| path.display().to_string())
}

/// Longer than any password. More of it isn't read.
const LONGEST: u64 = 4096;

/// `connection password`: gives an account the password that `from` has, or takes its password away. Returns who has one
/// now.
pub fn change(path: &Path, account: &str, from: Option<impl Read>) -> Result<Vec<String>> {
    let mut hashes = load(path)?;
    hashes.retain(|name, _| !name.eq_ignore_ascii_case(account));
    if let Some(from) = from {
        // With room for all of it, so that no copy stays behind.
        let mut bytes = Zeroizing::new(Vec::with_capacity(LONGEST as usize + 1));
        from.take(LONGEST + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= LONGEST, "the remote password is too long");
        let password = std::str::from_utf8(&bytes)?.trim_end_matches(['\r', '\n']);
        ensure!(password.chars().count() >= SHORTEST, "the remote password needs {SHORTEST} characters or more");
        hashes.insert(account.to_owned(), nt_hash(password));
    }
    crate::computer::write_private(path, &serde_json::to_vec(&hashes)?)?;
    Ok(hashes.into_keys().collect())
}

pub struct Local {
    path: PathBuf,
    guesses: Mutex<Guesses>,
}

impl Local {
    pub fn new(path: PathBuf) -> Self {
        Self { path, guesses: Mutex::default() }
    }

    /// Read anew for each client, so that a changed password counts at once.
    fn hashes(&self) -> Hashes {
        load(&self.path).inspect_err(|error| warn!("no remote passwords: {error:#}")).unwrap_or_default()
    }

    /// Who has a password.
    pub fn accounts(&self) -> Vec<String> {
        self.hashes().into_keys().collect()
    }

    /// What clients can log on with.
    pub fn credentials(&self) -> Vec<Credentials> {
        let one = |(username, hash)| Credentials { username, password: format!("{NTLM_HASH_PREFIX}{hash}"), domain: None };
        self.hashes().into_iter().map(one).collect()
    }

    fn guesses(&self) -> MutexGuard<'_, Guesses> {
        self.guesses.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// None if the client's address has to wait.
    pub fn begin(self: &Arc<Self>, peer: SocketAddr) -> Option<Logon> {
        let ip = peer.ip();
        self.guesses().begin(ip, Instant::now()).then(|| Logon { local: Arc::clone(self), ip })
    }
}

/// A client that logs on. Until this is dropped, it counts for its address.
pub struct Logon {
    local: Arc<Local>,
    ip: IpAddr,
}

impl Drop for Logon {
    fn drop(&mut self) {
        self.local.guesses().end(self.ip);
    }
}

impl Logon {
    /// The Mac account that the client has logged on as.
    pub fn done(self, end: &ServerResult<PendingSession>) -> Option<String> {
        let who = end.as_ref().ok().and_then(|pending| {
            let identity = pending.captured_identity()?;
            let account = match identity.username.parts() {
                UsernameParts::UserPrincipalName(parts) => parts.account_name(),
                UsernameParts::DownLevelLogonName(parts) => parts.account_name(),
            };
            owner(self.local.hashes(), account, identity.password.expose_secret())
        });
        // A client that left before it had answered didn't guess: mstsc does that to ask about the certificate.
        let guessed = who.is_none() && end.as_ref().err().is_none_or(is_refused);
        if guessed {
            self.local.guesses().wrong(self.ip, Instant::now());
        }
        who
    }
}

/// The account with this name and password. The name that comes at the end of the logon is only what the client says: it
/// may have proved the password of another account. So the password that comes with it has to be right for it as well.
fn owner(hashes: Hashes, account: &str, password: &str) -> Option<String> {
    let given = nt_hash(password);
    hashes.into_iter().find(|(name, hash)| name.eq_ignore_ascii_case(account) && *hash == given).map(|(name, _)| name)
}

/// Whether the logon itself failed, and not the connection.
fn is_refused(error: &ironrdp_server::ServerError) -> bool {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(error) = source {
        if error.is::<sspi::Error>() {
            return true;
        }
        source = error.source();
    }
    false
}

/// How many wrong passwords an address may send before it has to wait.
const FREE: u32 = 5;
const FIRST_WAIT: Duration = Duration::from_secs(30);
/// Short enough for people who share an address with someone who guesses.
const LONGEST_WAIT: Duration = Duration::from_secs(15 * 60);
/// After this long without a wrong password it counts from the start.
const REMEMBERED: Duration = Duration::from_secs(60 * 60);
/// So that it can't fill the memory.
const MOST_ADDRESSES: usize = 10_000;

/// Slows down whoever tries many passwords. It goes by address and not by account, or anyone could lock a person out.
/// A right password doesn't clear it: people who have one could guess those of the others in between.
#[derive(Default)]
struct Guesses {
    /// How many, and when the last one was.
    wrong: HashMap<IpAddr, (u32, Instant)>,
    /// How many clients are logging on right now. Any of them may have a wrong password.
    open: HashMap<IpAddr, u32>,
}

/// Whoever has one IPv6 address usually has all that begin with the same 64 bits.
fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from_bits(ip.to_bits() & !u128::from(u64::MAX))),
        ip => ip,
    }
}

impl Guesses {
    fn wait(wrong: u32) -> Duration {
        match wrong.checked_sub(FREE) {
            None => Duration::ZERO,
            Some(more) => (FIRST_WAIT * 2u32.pow(more.min(10))).min(LONGEST_WAIT),
        }
    }

    /// Whether another client from there may log on now. Beyond the free ones it is one at a time: otherwise many at once
    /// would have to wait only once.
    fn begin(&mut self, ip: IpAddr, now: Instant) -> bool {
        let wrong = self.wrong.get(&network(ip)).filter(|(_, last)| now < *last + REMEMBERED);
        let (wrong, until) = wrong.map_or((0, now), |(wrong, last)| (*wrong, *last + Self::wait(*wrong)));
        let open = self.open.entry(network(ip)).or_default();
        if now < until || (*open > 0 && wrong.saturating_add(*open) >= FREE) {
            // Without this, addresses that have to wait would stay in it.
            if *open == 0 {
                self.open.remove(&network(ip));
            }
            return false;
        }
        *open += 1;
        true
    }

    fn end(&mut self, ip: IpAddr) {
        if let Entry::Occupied(mut open) = self.open.entry(network(ip)) {
            *open.get_mut() -= 1;
            if *open.get() == 0 {
                open.remove();
            }
        }
    }

    fn wrong(&mut self, ip: IpAddr, now: Instant) {
        if self.wrong.len() >= MOST_ADDRESSES {
            self.wrong.retain(|_, (_, last)| now < *last + REMEMBERED);
        }
        if self.wrong.len() >= MOST_ADDRESSES {
            self.wrong.clear();
        }
        let (wrong, last) = self.wrong.entry(network(ip)).or_insert((0, now));
        *wrong = if now < *last + REMEMBERED { wrong.saturating_add(1) } else { 1 };
        *last = now;
        let wait = Self::wait(*wrong).as_secs();
        if wait > 0 {
            warn!(%ip, wrong = *wrong, wait, "wrong passwords: the address has to wait");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hash_is_the_one_of_windows() {
        // oracle: MS-NLMP 4.2.2.1.2, NTOWFv1 of "Password".
        assert_eq!(nt_hash("Password"), "a4f49c406510bdcab6824ee7c30fd852");
    }

    #[test]
    fn nobody_logs_on_as_someone_else_with_their_own_password() {
        let hashes = Hashes::from([("ann".into(), nt_hash("ann's password")), ("bob".into(), nt_hash("bob's password"))]);
        assert_eq!(owner(hashes.clone(), "Ann", "ann's password").as_deref(), Some("ann"));
        assert_eq!(owner(hashes.clone(), "ann", "bob's password"), None);
        assert_eq!(owner(hashes.clone(), "eve", "bob's password"), None);
        // The hash alone isn't the password.
        let hash = format!("{NTLM_HASH_PREFIX}{}", hashes["ann"]);
        assert_eq!(owner(hashes, "ann", &hash), None);
    }

    #[test]
    fn passwords_are_set_changed_and_taken_away() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = std::env::temp_dir().join(format!("remote-passwords-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("passwords");
        let change = |account: &str, password: Option<&str>| change(&path, account, password.map(str::as_bytes));
        assert_eq!(change("ann", Some("long enough 1\n")).unwrap(), ["ann"]);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(change("bob", Some("long enough 1")).unwrap(), ["ann", "bob"]);
        assert!(change("ann", Some("too short")).is_err());
        assert!(change("ann", Some(&"too long".repeat(1000))).is_err());
        assert_eq!(load(&path).unwrap()["ann"], nt_hash("long enough 1"));
        assert_eq!(change("Ann", None).unwrap(), ["bob"]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn an_address_that_guesses_waits_longer_each_time() {
        let (mut guesses, start) = (Guesses::default(), Instant::now());
        let (guesser, other) = ("192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap());
        // One after the other, as `may_try` leaves none open.
        let may_try = |guesses: &mut Guesses, ip, now| guesses.begin(ip, now) && { guesses.end(ip); true };
        for _ in 0..FREE {
            assert!(may_try(&mut guesses, guesser, start));
            guesses.wrong(guesser, start);
        }
        assert!(!may_try(&mut guesses, guesser, start) && may_try(&mut guesses, other, start));
        assert!(may_try(&mut guesses, guesser, start + FIRST_WAIT));
        guesses.wrong(guesser, start);
        assert!(!may_try(&mut guesses, guesser, start + FIRST_WAIT));
        for _ in 0..100 {
            guesses.wrong(guesser, start);
        }
        assert!(may_try(&mut guesses, guesser, start + LONGEST_WAIT));
        guesses.wrong(guesser, start + REMEMBERED);
        assert!(may_try(&mut guesses, guesser, start + REMEMBERED));
        assert!(guesses.open.is_empty());

        let (one, same, far) = ("2001:db8::1", "2001:db8::ffff:1", "2001:db8:1::1");
        assert_eq!(network(one.parse().unwrap()), network(same.parse().unwrap()));
        assert_ne!(network(one.parse().unwrap()), network(far.parse().unwrap()));
        assert_eq!(network("::ffff:192.0.2.1".parse().unwrap()), guesser);
    }

    #[test]
    fn many_at_once_get_no_more_tries_than_one_after_the_other() {
        let (mut guesses, start) = (Guesses::default(), Instant::now());
        let ip = "192.0.2.1".parse().unwrap();
        let at_once = |guesses: &mut Guesses, now| (0..32).filter(|_| guesses.begin(ip, now)).count();
        assert_eq!(at_once(&mut guesses, start), FREE as usize);
        for _ in 0..FREE {
            guesses.wrong(ip, start);
            guesses.end(ip);
        }
        assert_eq!(at_once(&mut guesses, start), 0);
        assert_eq!(at_once(&mut guesses, start + FIRST_WAIT), 1);
        guesses.end(ip);
        assert!(guesses.open.is_empty());
    }
}
