//! Logging in to the Mac with a Kerberos ticket instead of the Mac account's password: a virtual smart card
//! ([`piv`]) that is paired with the account, and that is in its reader only while that person logs in.
//!
//! macOS lets nothing but a password or a smart card open a desktop or unlock one. The reader is the driver in
//! `ifd-handler`, which macOS asks at the login window and the lock screen too. It gets the card from the socket
//! [`SOCKET`], which only root can create.
//!
//! `macrdp --login-card pair <account>`, run once as root, gives an account its card. From then on the front door puts
//! the card in ([`insert`]) and has its PIN typed ([`crate::unlock`]). `macrdp --login-card-trial <account>` keeps the
//! card in the reader until it is stopped, and shows the PIN.

mod piv;

use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{bail, ensure, Context as _, Result};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::{JoinHandle, JoinSet};
use zeroize::Zeroizing;

use piv::{Card, Secrets};

/// `macrdp --login-card-trial <account>`.
pub const TRIAL_ARG: &str = "--login-card-trial";

/// `macrdp --login-card pair|unpair <account>`.
pub const MANAGE_ARG: &str = "--login-card";

/// Must match `ifd-handler/src/lib.rs`.
const SOCKET: &str = "/var/run/macrdp-login-card.sock";
/// Only root can read it. It has the keys of each account's card.
const CARDS: &str = "/Library/Application Support/macOS RDP Server/login-cards";

/// The requests of the reader's driver (`ifd-handler/src/lib.rs`).
const POWER_ON: u8 = 1;
const POWER_OFF: u8 = 2;
const TRANSMIT: u8 = 3;
const PRESENCE: u8 = 4;
/// Longer than any command.
const MAX_LENGTH: u32 = 8192;

/// The card in the reader, if any.
type Reader = Arc<Mutex<Option<Card>>>;

/// Answers one connection of the driver until it ends.
async fn serve(mut driver: UnixStream, reader: &Reader) -> std::io::Result<()> {
    loop {
        let request = driver.read_u8().await?;
        let mut command = Zeroizing::new(Vec::new());
        let mut max = 0;
        if request == TRANSMIT {
            let length = driver.read_u32().await?;
            if length > MAX_LENGTH {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            command.resize(length as usize, 0);
            driver.read_exact(&mut command).await?;
            max = driver.read_u32().await? as usize;
        }
        let mut answer = Vec::new();
        {
            let mut reader = reader.lock().unwrap_or_else(PoisonError::into_inner);
            match (request, reader.as_mut()) {
                (POWER_ON, Some(card)) => {
                    card.reset();
                    answer.extend([0, piv::ATR.len() as u8]);
                    answer.extend(piv::ATR);
                }
                (POWER_OFF, card) => {
                    card.into_iter().for_each(Card::reset);
                    answer.push(0);
                }
                (PRESENCE, card) => answer.push(card.is_some().into()),
                (TRANSMIT, Some(card)) => match card.command(&command) {
                    response if response.len() <= max => {
                        answer.push(0);
                        answer.extend((response.len() as u32).to_be_bytes());
                        answer.extend(response);
                    }
                    _ => answer.push(1),
                },
                (POWER_ON | TRANSMIT, None) => answer.push(1),
                _ => return Err(std::io::ErrorKind::InvalidData.into()),
            }
        }
        driver.write_all(&answer).await?;
    }
}

/// Serves the reader to the driver, which runs as root. Ends the driver's connections with itself: while the driver has
/// one, it doesn't look for a client's card.
async fn serve_all(listener: UnixListener, reader: Reader) {
    let mut drivers = JoinSet::new();
    loop {
        while drivers.try_join_next().is_some() {}
        match listener.accept().await {
            Ok((driver, _)) if crate::local_socket::peer_allowed(&driver, true) => {
                let reader = Arc::clone(&reader);
                drivers.spawn(async move { serve(driver, &reader).await });
            }
            Ok(_) => {}
            Err(_) => tokio::time::sleep(std::time::Duration::from_secs(1)).await,
        }
    }
}

/// A card in the reader. Dropping it takes the card out.
pub struct InReader {
    reader: Reader,
    pin: Zeroizing<String>,
    serving: JoinHandle<()>,
    turn: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl crate::unlock::Card for InReader {
    fn pin(&self) -> crate::takeover::Pin {
        crate::takeover::Pin(self.pin.to_string())
    }

    fn was_read(&self) -> bool {
        self.reader.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|card| card.was_read)
    }

    fn was_opened(&self) -> bool {
        self.reader.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|card| card.was_opened)
    }

    fn refusals(&self) -> u8 {
        self.reader.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or(0, |card| card.refusals())
    }
}

impl Drop for InReader {
    fn drop(&mut self) {
        self.reader.lock().unwrap_or_else(PoisonError::into_inner).take();
        self.serving.abort();
        let _ = std::fs::remove_file(SOCKET);
        // macOS has to see an empty reader before the next card, or it would take that for this one.
        let turn = self.turn.take();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            drop(turn);
        });
    }
}

/// Puts the account's card into the reader, with a new PIN. Waits for another one to go out.
pub async fn insert(account: &str, uid: u32) -> Result<InReader> {
    static TURN: LazyLock<Arc<tokio::sync::Mutex<()>>> = LazyLock::new(Arc::default);
    let turn = tokio::time::timeout(Duration::from_secs(40), Arc::clone(&TURN).lock_owned())
        .await
        .context("another card is in the reader")?;
    let pin = random_pin()?;
    let card = Card::new(secrets(Path::new(CARDS), uid)?, &name(account), &pin)?;
    let listener = crate::local_socket::bind_private(Path::new(SOCKET)).context(SOCKET)?;
    let reader = Reader::new(Mutex::new(Some(card)));
    let serving = tokio::spawn(serve_all(listener, Arc::clone(&reader)));
    Ok(InReader { reader, pin, serving, turn: Some(turn) })
}

/// Whether the account was given a card.
pub fn exists(uid: u32) -> bool {
    Path::new(CARDS).join(uid.to_string()).exists()
}

/// Whether the account has a login keychain, which the first login with a password makes. If the first login is with a
/// card, macOS stops before the desktop and asks for that password.
pub fn had_password(account: &str) -> bool {
    match crate::local_socket::account(account) {
        Ok(Some((_, home))) => has_keychain(&home),
        _ => true,
    }
}

fn has_keychain(home: &Path) -> bool {
    let keychain = home.join("Library/Keychains/login.keychain-db");
    // If it can't be seen, it isn't known to be missing.
    !matches!(keychain.symlink_metadata(), Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

/// What macOS shows for the card.
fn name(account: &str) -> String {
    format!("Remote Desktop {account}")
}

/// The keys of the account's card, which are made the first time.
fn secrets(folder: &Path, uid: u32) -> Result<Secrets> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};

    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    let path = folder.join(uid.to_string());
    let bytes = match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
        Ok(mut file) => {
            let written = Secrets::generate().and_then(|bytes| Ok(file.write_all(&bytes).map(|()| bytes)?));
            written.inspect_err(|_| drop(std::fs::remove_file(&path)))?
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            crate::read_private_file(&path, "login card")?
        }
        Err(error) => return Err(error.into()),
    };
    Secrets::from_bytes(&bytes)
}

fn random_pin() -> Result<Zeroizing<String>> {
    let mut random = [0; 8];
    getrandom::getrandom(&mut random).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(Zeroizing::new(format!("{:08}", u64::from_le_bytes(random) % 100_000_000)))
}

/// The user ID of `account`, for a command that only root may run.
fn uid_for_command(account: &str) -> Result<u32> {
    // SAFETY: geteuid has no preconditions.
    ensure!(unsafe { libc::geteuid() } == 0, "run this with sudo");
    let Some((uid, _)) = crate::local_socket::account(account)? else { bail!("there is no account {account}") };
    ensure!(uid >= 500, "{account} is an account of the system");
    Ok(uid)
}

fn block_on<T>(work: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(work)
}

/// Runs the trial with the arguments after [`TRIAL_ARG`].
pub fn trial(mut arguments: impl Iterator<Item = String>) -> Result<()> {
    let account = arguments.next().context("which Mac account?")?;
    let uid = uid_for_command(&account)?;
    block_on(async {
        let card = insert(&account, uid).await?;
        println!("The card of {account} is in the reader. Its PIN is {} until Ctrl-C takes it out.", &*card.pin);
        tokio::signal::ctrl_c().await?;
        drop(card);
        println!("The card is out.");
        Ok(())
    })
}

/// Runs `pair` or `unpair` with the arguments after [`MANAGE_ARG`].
pub fn manage(mut arguments: impl Iterator<Item = String>) -> Result<()> {
    let (action, account) = (arguments.next(), arguments.next());
    let (Some(action @ ("pair" | "unpair")), Some(account)) = (action.as_deref(), account) else {
        bail!("{MANAGE_ARG} pair|unpair <Mac account>");
    };
    let uid = uid_for_command(&account)?;
    if action == "pair" { block_on(pair(&account, uid)) } else { unpair(&account, uid) }
}

/// Every smart card that isn't paired makes macOS offer that, in each desktop. Nobody else is to be asked about these.
const OFFER: [&str; 2] = ["/Library/Preferences/com.apple.security.smartcard", "UserPairing"];

async fn pair(account: &str, uid: u32) -> Result<()> {
    use crate::unlock::Card as _;

    let new = !exists(uid);
    let paired = async {
        let card = insert(account, uid).await?;
        for _ in 0..60 {
            if card.was_read() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        ensure!(card.was_read(), "macOS doesn't find the card: install the reader with install-ifd-handler.sh --no-usb");
        tokio::time::sleep(Duration::from_secs(2)).await;
        // On another thread, since this one is the card.
        let list = || std::process::Command::new("/usr/sbin/sc_auth").arg("identities").output();
        let found = tokio::task::spawn_blocking(list).await??;
        let found = String::from_utf8_lossy(&found.stdout);
        let hash = identity(&found, &name(account)).context("macOS doesn't list the card's certificate")?;
        println!("macOS asks for a PIN on the desktop that is on the Mac's screen. It is {}.", &*card.pin);
        let mut command = std::process::Command::new("/usr/sbin/sc_auth");
        command.args(["pair", "-u", account, "-h", hash]);
        let done = tokio::task::spawn_blocking(move || command.status()).await??;
        ensure!(done.success(), "macOS didn't pair the card");
        Ok(())
    };
    let paired = paired.await;
    if paired.is_err() && new {
        let _ = std::fs::remove_file(Path::new(CARDS).join(uid.to_string()));
    }
    paired?;
    let quiet = std::process::Command::new("/usr/bin/defaults").arg("write").args(OFFER).args(["-bool", "false"]).status()?;
    ensure!(quiet.success(), "paired, but macOS will offer to pair cards in every desktop");
    println!("The card opens the desktop of {account} from now on.");
    Ok(())
}

/// The hash of the certificate for logging in, from what `sc_auth identities` prints. The name in brackets is that one.
fn identity<'a>(printed: &'a str, name: &str) -> Option<&'a str> {
    let name = format!("({name})");
    let line = printed.lines().find(|line| line.trim_end().ends_with(&name))?;
    line.split_whitespace().next().filter(|hash| hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn unpair(account: &str, uid: u32) -> Result<()> {
    let done = std::process::Command::new("/usr/sbin/sc_auth").args(["unpair", "-u", account]).status()?;
    ensure!(done.success(), "macOS didn't unpair the card");
    if exists(uid) {
        std::fs::remove_file(Path::new(CARDS).join(uid.to_string()))?;
    }
    if std::fs::read_dir(CARDS).is_ok_and(|mut left| left.next().is_none()) {
        let _ = std::process::Command::new("/usr/bin/defaults").arg("delete").args(OFFER).status();
    }
    println!("Only the password opens the desktop of {account} now.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_login_has_no_keychain_yet() {
        let home = std::env::temp_dir().join(format!("macrdp-home-{}", std::process::id()));
        assert!(!has_keychain(&home));
        std::fs::create_dir_all(home.join("Library/Keychains")).unwrap();
        std::fs::write(home.join("Library/Keychains/login.keychain-db"), "").unwrap();
        assert!(has_keychain(&home));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[tokio::test]
    async fn the_driver_finds_the_card_while_it_is_in_the_reader() {
        let card = Card::new(Secrets::from_bytes(&[7; 80]).unwrap(), "Alice", "123456").unwrap();
        let reader = Reader::default();
        let (mut driver, far) = UnixStream::pair().unwrap();
        let ask = async {
            let mut ask = async |request: &[u8], answer: &[u8]| {
                driver.write_all(request).await.unwrap();
                let mut got = vec![0; answer.len()];
                driver.read_exact(&mut got).await.unwrap();
                assert_eq!(got, answer, "{request:x?}");
            };
            let select = b"\x03\0\0\0\x0A\x00\xA4\x04\x00\x05\xA0\x00\x00\x03\x08";
            ask(&[PRESENCE], &[0]).await;
            ask(&[POWER_ON], &[1]).await;
            ask(&[select.as_slice(), &[0, 0, 1, 2]].concat(), &[1]).await;
            *reader.lock().unwrap() = Some(card);
            ask(&[PRESENCE], &[1]).await;
            ask(&[POWER_ON], &[0, 4, 0x3B, 0x80, 0x01, 0x81]).await;
            // The answer has 19 bytes, and this command takes none yet.
            ask(&[select.as_slice(), &[0, 0, 1, 2]].concat(), &[0, 0, 0, 0, 2, 0x61, 19]).await;
            // The buffer is too small.
            ask(&[select.as_slice(), &[0, 0, 0, 1]].concat(), &[1]).await;
            ask(&[POWER_OFF], &[0]).await;
        };
        tokio::select! {
            end = serve(far, &reader) => panic!("{end:?}"),
            () = ask => {}
        }
    }

    #[test]
    fn the_certificate_for_logging_in_is_found() {
        let (login, keychain) = ("7C".repeat(20), "63".repeat(20));
        let of = |name: &str| format!("{login}\tCertificate For PIV Authentication ({name})\n{keychain}\t{name}\n");
        let printed = format!("Unpaired identities:\n{}", of("Remote Desktop alice"));
        assert_eq!(identity(&printed, "Remote Desktop alice"), Some(login.as_str()));
        assert_eq!(identity(&printed, "Remote Desktop al"), None);
        assert_eq!(identity("", "Remote Desktop alice"), None);
    }

    #[test]
    fn a_card_keeps_its_keys() {
        use std::os::unix::fs::PermissionsExt as _;
        let folder = std::env::temp_dir().join(format!("macrdp-cards-{}", std::process::id()));
        let id = |uid| secrets(&folder, uid).unwrap().to_bytes();
        let first = id(501);
        assert_eq!(id(501), first);
        assert_ne!(id(502), first);
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&folder), mode(&folder.join("501"))), (0o700, 0o600));
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(random_pin().unwrap().len(), 8);
    }
}
