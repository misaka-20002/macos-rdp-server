//! The client's drives, as an agent uses them. Paths start with a backslash, which is the drive itself, and have more of
//! them between the names. Lists travel as JSON in the bytes of a message.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Drive {
    pub id: u32,
    pub name: String,
}

/// Something in a folder.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
}

/// What the client has to do in a drive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Work {
    /// The answer has a list of [`Entry`].
    List { folder: String },
    /// The answer has the bytes.
    Read { file: String, position: u64, length: u32 },
    /// The bytes come with this.
    Write { file: String, position: u64 },
    /// `new` if there must not be one yet.
    CreateFile { file: String, new: bool },
    CreateFolder { folder: String },
    Remove { path: String, is_dir: bool },
    /// What is at `to` goes, if there is something and `replace` is set.
    Rename { from: String, to: String, replace: bool },
    Resize { file: String, size: u64 },
}

/// Why it wasn't done.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Refusal {
    Denied,
    Exists,
    Missing,
    NotAFolder,
    NotEmpty,
    NotPossible,
    Failed,
}
