//! `--separate-password`: a password for remote logons only, which isn't the
//! Mac account's. If it leaks, it doesn't open the Mac's lock screen, the
//! Keychain or `sudo`, and the Mac account's password isn't stored anywhere.

use std::net::SocketAddr;

use anyhow::{bail, Result};
use ironrdp_server::{ConnectionHandler, ConnectionInfo};

/// Nothing but the lockout slows down guessing, so short ones are refused.
pub const MIN_LENGTH: usize = 12;

pub fn check(password: &str) -> Result<()> {
    if password.chars().count() < MIN_LENGTH {
        bail!("the remote password must have at least {MIN_LENGTH} characters");
    }
    Ok(())
}

/// Logs how logons end, as `kerberos::LogonHook` does. The settings app keeps
/// new sign-in settings only after a complete one.
pub struct LogonHook(pub String);

impl ConnectionHandler for LogonHook {
    fn on_connection_info(&mut self, _info: &ConnectionInfo) {
        tracing::info!(client = self.0, "Password logon complete");
    }

    fn on_authenticated_from(
        &mut self,
        peer: Option<SocketAddr>,
        success: bool,
        _reason: Option<&str>,
    ) {
        if !success {
            let client = peer.map_or_else(|| "?".to_owned(), |peer| peer.ip().to_string());
            tracing::warn!(client, "Password logon refused");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_passwords_are_refused() {
        assert!(check("elevenchars").is_err());
        assert!(check("twelve chars").is_ok());
        assert!(
            check("密码密码密码密码").is_err(),
            "characters count, not bytes"
        );
    }
}
