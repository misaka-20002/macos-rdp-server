//! Logging in to the Mac with a Kerberos ticket instead of the Mac account's password: a virtual smart card
//! ([`piv`]) that is paired with the account, and that is in its reader only while that person logs in.
//!
//! macOS lets nothing but a password or a smart card open a desktop or unlock one. The reader is the driver in
//! `ifd-handler`, which macOS asks at the login window and the lock screen too. It gets the card from the socket
//! [`SOCKET`], which only root can create.
//!
//! **An experiment.** So far there is only `macrdp --login-card-trial <account>`, run as root, which keeps the
//! account's card in the reader until it is stopped, and shows the PIN.

mod piv;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{bail, ensure, Context as _, Result};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use zeroize::Zeroizing;

use piv::{Card, Secrets};

/// `macrdp --login-card-trial <account>`.
pub const TRIAL_ARG: &str = "--login-card-trial";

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

/// Serves the reader to the driver, which runs as root.
async fn serve_all(listener: UnixListener, reader: Reader) {
    loop {
        match listener.accept().await {
            Ok((driver, _)) if crate::local_socket::peer_allowed(&driver, true) => {
                let reader = Arc::clone(&reader);
                tokio::spawn(async move { serve(driver, &reader).await });
            }
            Ok(_) => {}
            Err(_) => tokio::time::sleep(std::time::Duration::from_secs(1)).await,
        }
    }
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

/// Runs the trial with the arguments after [`TRIAL_ARG`].
pub fn trial(mut arguments: impl Iterator<Item = String>) -> Result<()> {
    let account = arguments.next().context("which Mac account?")?;
    // SAFETY: geteuid has no preconditions.
    ensure!(unsafe { libc::geteuid() } == 0, "run this with sudo");
    let Some((uid, _)) = crate::local_socket::account(&account)? else { bail!("there is no account {account}") };
    ensure!(uid >= 500, "{account} is an account of the system");
    let pin = random_pin()?;
    let card = Card::new(secrets(Path::new(CARDS), uid)?, &format!("Remote Desktop {account}"), &pin)?;
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        let listener = crate::local_socket::bind_private(&PathBuf::from(SOCKET)).context(SOCKET)?;
        println!("The card of {account} is in the reader. Its PIN is {} until Ctrl-C takes it out.", &*pin);
        let reader = Reader::new(Mutex::new(Some(card)));
        tokio::select! {
            () = serve_all(listener, Arc::clone(&reader)) => {}
            end = tokio::signal::ctrl_c() => end?,
        }
        let _ = std::fs::remove_file(SOCKET);
        println!("The card is out.");
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
