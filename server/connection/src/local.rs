//! Logons without a domain: with the name of a Mac account and a password that is only for this service.
//!
//! NTLM proves that the client knows a password without sending it, so the service needs the password's NT hash. That
//! hash is enough to log on here, and is all that is kept. It says nothing about the Mac's password as long as the two
//! differ.

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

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

/// `connection password`: gives an account the password in the file `from`, or takes its password away. Returns who has
/// one now.
pub fn change(path: &Path, account: &str, from: Option<&Path>) -> Result<Vec<String>> {
    let mut hashes = load(path)?;
    hashes.retain(|name, _| !name.eq_ignore_ascii_case(account));
    if let Some(from) = from {
        let bytes = read_private_file(from, "new password")?;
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

    pub fn may_try(&self, peer: SocketAddr) -> bool {
        self.guesses.lock().unwrap_or_else(PoisonError::into_inner).may_try(peer.ip(), Instant::now())
    }

    /// The Mac account that a client has logged on as.
    pub fn logged_on(&self, peer: SocketAddr, end: &ServerResult<PendingSession>) -> Option<String> {
        let who = end.as_ref().ok().and_then(|pending| {
            let identity = pending.captured_identity()?;
            let account = match identity.username.parts() {
                UsernameParts::UserPrincipalName(parts) => parts.account_name(),
                UsernameParts::DownLevelLogonName(parts) => parts.account_name(),
            };
            owner(self.hashes(), account, identity.password.expose_secret())
        });
        // A client that left before it had answered didn't guess: mstsc does that to ask about the certificate.
        let guessed = who.is_none() && end.as_ref().err().is_none_or(is_refused);
        if guessed {
            self.guesses.lock().unwrap_or_else(PoisonError::into_inner).wrong(peer.ip(), Instant::now());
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
struct Guesses(HashMap<IpAddr, (u32, Instant)>);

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

    fn may_try(&self, ip: IpAddr, now: Instant) -> bool {
        self.0.get(&network(ip)).is_none_or(|(wrong, last)| now >= *last + Self::wait(*wrong))
    }

    fn wrong(&mut self, ip: IpAddr, now: Instant) {
        if self.0.len() >= MOST_ADDRESSES {
            self.0.retain(|_, (_, last)| now < *last + REMEMBERED);
        }
        if self.0.len() >= MOST_ADDRESSES {
            self.0.clear();
        }
        let (wrong, last) = self.0.entry(network(ip)).or_insert((0, now));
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
        use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
        let folder = std::env::temp_dir().join(format!("remote-passwords-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (path, from) = (folder.join("passwords"), folder.join("from"));
        let write = |text: &str| {
            let _ = std::fs::remove_file(&from);
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&from).unwrap();
            std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
        };
        write("long enough 1\n");
        assert_eq!(change(&path, "ann", Some(&from)).unwrap(), ["ann"]);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(change(&path, "bob", Some(&from)).unwrap(), ["ann", "bob"]);
        write("too short");
        assert!(change(&path, "ann", Some(&from)).is_err());
        assert_eq!(load(&path).unwrap()["ann"], nt_hash("long enough 1"));
        assert_eq!(change(&path, "Ann", None).unwrap(), ["bob"]);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn an_address_that_guesses_waits_longer_each_time() {
        let (mut guesses, start) = (Guesses::default(), Instant::now());
        let (guesser, other) = ("192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap());
        for _ in 0..FREE {
            assert!(guesses.may_try(guesser, start));
            guesses.wrong(guesser, start);
        }
        assert!(!guesses.may_try(guesser, start) && guesses.may_try(other, start));
        assert!(guesses.may_try(guesser, start + FIRST_WAIT));
        guesses.wrong(guesser, start);
        assert!(!guesses.may_try(guesser, start + FIRST_WAIT));
        for _ in 0..100 {
            guesses.wrong(guesser, start);
        }
        assert!(guesses.may_try(guesser, start + LONGEST_WAIT));
        guesses.wrong(guesser, start + REMEMBERED);
        assert!(guesses.may_try(guesser, start + REMEMBERED));

        let (one, same, far) = ("2001:db8::1", "2001:db8::ffff:1", "2001:db8:1::1");
        assert_eq!(network(one.parse().unwrap()), network(same.parse().unwrap()));
        assert_ne!(network(one.parse().unwrap()), network(far.parse().unwrap()));
        assert_eq!(network("::ffff:192.0.2.1".parse().unwrap()), guesser);
    }
}
