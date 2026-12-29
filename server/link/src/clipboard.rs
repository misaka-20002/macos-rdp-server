//! The clipboard of the client and that of the desktop, which hold the same. The numbers and names of the formats are
//! those of Windows.

use serde::{Deserialize, Serialize};

/// Goes both ways, except where it says otherwise.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Message {
    /// Something was copied. The bytes are the [`Format`]s of it. The first message of a visit to a desktop.
    Copied,
    /// Files were copied. The bytes are the [`File`]s. From the client this answers [`Self::Ask`], with the `lock` that
    /// keeps them there for as long as they are read.
    Files { lock: Option<u32> },
    /// The client has taken what was copied on the desktop, or not.
    Taken { ok: bool },
    /// Send what was copied, in this format.
    Ask { format: u32 },
    /// The bytes are what was asked for, one answer to each question in the same order.
    Data { ok: bool },
    /// A part of a file, or its size, which `what` says as in MS-RDPECLIP 2.2.5.3.
    AskFile { stream: u32, index: i32, what: u32, position: u64, length: u32, lock: Option<u32> },
    FileData { stream: u32, ok: bool },
    /// The client reads the files that are copied now, and wants to go on when something else is copied.
    Lock { id: u32 },
    Unlock { id: u32 },
    /// The client's files with these locks aren't what is copied any more.
    Expired { locks: Vec<u32> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Format {
    pub id: u32,
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct File {
    pub name: String,
    /// The folder that it is in, with backslashes. None at the top.
    pub folder: Option<String>,
    /// As Windows has them.
    pub attributes: Option<u32>,
    pub written: Option<u64>,
    pub size: Option<u64>,
}
