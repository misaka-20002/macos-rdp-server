//! What a check of the whole setup finds, for the person who looks after the Mac.

use serde::{Deserialize, Serialize};

/// In the two languages of the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Text {
    pub zh: String,
    pub en: String,
}

pub fn l(zh: impl Into<String>, en: impl Into<String>) -> Text {
    Text { zh: zh.into(), en: en.into() }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Good,
    /// It works, but someone should know.
    Note,
    /// Somebody can't connect because of it.
    Bad,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub level: Level,
    pub what: Text,
    /// What it means, or what to do.
    pub more: Option<Text>,
    /// What `service.sh` puts it right with, or nothing.
    pub fix: Vec<String>,
    /// The Mac account that this says can connect, if it is one.
    #[serde(default)]
    pub person: Option<String>,
}

/// What the connection service knows about itself and its domain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Domain {
    pub port: u16,
    /// The names that clients can use.
    pub names: Vec<String>,
    pub realm: Option<String>,
    pub answer: Answer,
    /// None without a domain.
    pub computer: Option<Computer>,
    /// The Mac accounts that have a password for remote logons, if people log on with that and not with a domain.
    pub local: Option<Vec<String>>,
    #[serde(default)]
    pub certificate: Option<Certificate>,
}

/// The certificate that clients see.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Certificate {
    /// By the administrator. If not, this Mac signed it itself.
    pub chosen: bool,
    pub names: Vec<String>,
    pub issuer: String,
    /// In seconds since 1970.
    pub until: u64,
    pub sha1: String,
    pub sha256: String,
    /// Why the chosen one isn't used.
    pub trouble: Option<String>,
}

/// The Mac's computer account in the domain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Computer {
    /// Without the $.
    pub account: String,
    pub name: String,
    pub realm: String,
    /// The name is its in the domain. If not, clients can't log on.
    pub has_name: bool,
    /// Since its password was changed.
    pub days: Option<u64>,
    /// What went wrong when its password was last looked after.
    pub trouble: Option<String>,
}

/// What came of asking a domain controller for a ticket with the Mac's key, as a logon does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Answer {
    /// Its clock is `ahead` seconds ahead of this Mac's, or 0 if that is close enough.
    Works { ahead: i64 },
    /// None can be reached.
    Silent,
    Refused(String),
}
