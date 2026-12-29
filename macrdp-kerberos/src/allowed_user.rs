//! Who may log on, as Active Directory names them.

use anyhow::{bail, Result};

/// An Active Directory user principal, `user@REALM`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedUser {
    user: String,
    pub realm: String,
}

impl AllowedUser {
    pub fn parse(principal: &str) -> Result<Self> {
        match principal.split_once('@') {
            Some((user, realm))
                if !user.is_empty()
                    && !realm.is_empty()
                    && !realm.contains('@')
                    && !principal.contains(['/', '\\'])
                    && !principal.contains(char::is_whitespace) =>
            {
                Ok(Self {
                    user: user.to_owned(),
                    realm: realm.to_owned(),
                })
            }
            _ => bail!("{principal:?} is not of the form user@REALM"),
        }
    }

    /// Active Directory account and realm names are not case-sensitive.
    pub fn matches(&self, components: &[String], realm: &str) -> bool {
        matches!(components, [user] if user.eq_ignore_ascii_case(&self.user)) && realm.eq_ignore_ascii_case(&self.realm)
    }
}

impl AllowedUser {
    /// Whether both name the same account.
    pub fn is(&self, other: &Self) -> bool {
        self.matches(std::slice::from_ref(&other.user), &other.realm)
    }
}

impl std::fmt::Display for AllowedUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.user, self.realm)
    }
}
