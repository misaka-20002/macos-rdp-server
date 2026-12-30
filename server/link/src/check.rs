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
}

/// What the connection service knows about itself and its domain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Domain {
    pub port: u16,
    /// The names that clients can use.
    pub names: Vec<String>,
    pub realm: Option<String>,
    pub answer: Answer,
}

/// What came of asking a domain controller for a ticket with the keytab, as a logon does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Answer {
    /// Its clock is `ahead` seconds ahead of this Mac's, or 0 if that is close enough.
    Works { ahead: i64 },
    /// None can be reached.
    Silent,
    Refused(String),
}
