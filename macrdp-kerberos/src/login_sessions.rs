//! The login sessions of the people who share the Mac ([`crate::turns`]): ending one whose account is gone, and
//! starting the server in one that runs none.

use std::process::Command;

use anyhow::{ensure, Result};
use tracing::{info, warn};

/// Someone who is logged in, on the Mac's screen or behind it.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub uid: u32,
    /// The Mac account's short name at the login.
    pub account: String,
}

/// Whether the account of the session is gone. macOS gives its user ID to the next new account, and a login to that one
/// would then end up in this session. `account` finds a user ID by name.
pub fn is_left_over(session: &Session, account: impl Fn(&str) -> std::io::Result<Option<u32>>) -> bool {
    /// macOS numbers the accounts on the Mac itself from 501. Those of a directory server have large numbers, and can't
    /// be found while that server is out of reach.
    const LOCAL: std::ops::Range<u32> = 500..100_000;
    match account(&session.account) {
        Ok(Some(uid)) => uid != session.uid,
        Ok(None) => LOCAL.contains(&session.uid),
        // Nobody knows.
        Err(_) => false,
    }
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

/// Ends every program in the session. It is gone some seconds later.
pub async fn end(uid: u32) -> Result<()> {
    let done = tokio::task::spawn_blocking(move || launchctl(&["bootout", &format!("gui/{uid}")])).await?;
    info!(uid, done, "asked launchd to end a login session");
    Ok(())
}

/// Starts the server there as the login does (front-door.sh), for a session that began before that was set up, or whose
/// server has quit.
pub async fn start_server(uid: u32) -> Result<()> {
    let Some(app) = app_id() else { return Ok(()) };
    let started = tokio::task::spawn_blocking(move || {
        let session = format!("gui/{uid}");
        // An account's own login item comes first there.
        launchctl(&["kickstart", &format!("{session}/{app}.login")])
            || launchctl(&["bootstrap", &session, &format!("/Library/LaunchAgents/{app}.server.plist")])
            || launchctl(&["kickstart", &format!("{session}/{app}.server")])
    })
    .await?;
    ensure!(started, "launchd doesn't start the server of user {uid}");
    info!(uid, "started the server in a login session that had none");
    Ok(())
}

/// Whether the desktop of a user has started. macOS says that someone is logged in some time before that. True if it
/// can't be known.
#[cfg(target_os = "macos")]
pub fn has_desktop(uid: u32) -> bool {
    /// From sys/proc_info.h: the processes of an effective user ID.
    const PROC_UID_ONLY: u32 = 4;
    let mut pids = vec![0 as libc::pid_t; 4096];
    // It returns 0 for an error and for no processes alike.
    // SAFETY: writes at most the given number of bytes, and `errno` belongs to this thread.
    let bytes = unsafe {
        *libc::__error() = 0;
        libc::proc_listpids(PROC_UID_ONLY, uid, pids.as_mut_ptr().cast(), std::mem::size_of_val(&pids[..]) as i32)
    };
    let bytes = match usize::try_from(bytes) {
        Ok(bytes @ 1..) => bytes,
        _ => return std::io::Error::last_os_error().raw_os_error() != Some(0),
    };
    pids.truncate(bytes / size_of::<libc::pid_t>());
    pids.iter().any(|pid| {
        let mut name = [0u8; 64];
        // SAFETY: as above.
        let length = unsafe { libc::proc_name(*pid, name.as_mut_ptr().cast(), name.len() as u32) };
        // A person can quit the Finder, and the Dock starts again by itself.
        matches!(name.get(..length.max(0) as usize), Some(b"Dock" | b"Finder"))
    })
}

#[cfg(not(target_os = "macos"))]
pub fn has_desktop(_uid: u32) -> bool {
    true
}

/// The identifier of this app, which the names of its launchd jobs start with.
#[cfg(target_os = "macos")]
fn app_id() -> Option<String> {
    use core_foundation::bundle::CFBundle;
    use core_foundation::string::CFString;

    let info = CFBundle::main_bundle().info_dictionary();
    let id = info.find(CFString::from_static_string("CFBundleIdentifier"))?.downcast::<CFString>()?;
    Some(id.to_string())
}

#[cfg(not(target_os = "macos"))]
fn app_id() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_left_over_once_its_account_is_gone() {
        let session = Session { uid: 502, account: "carol".to_owned() };
        assert!(!is_left_over(&session, |_| Ok(Some(502))));
        assert!(is_left_over(&session, |_| Ok(None)));
        assert!(is_left_over(&session, |_| Ok(Some(503))));
        assert!(!is_left_over(&session, |_| Err(std::io::ErrorKind::TimedOut.into())));
        let network = Session { uid: 1_234_567_890, account: "carol".to_owned() };
        assert!(!is_left_over(&network, |_| Ok(None)));
    }
}
