//! What the manager says to the connection service and the session agents, and they to it: short messages about who
//! uses the Mac. They are written and read like those of the agents, without bytes.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::check::{Domain, Finding};

/// All sides have to have the same.
pub const VERSION: u32 = 4;

/// Where the parts meet: sockets in a folder that only root can write to.
#[derive(Clone, Debug)]
pub struct Places(pub PathBuf);

impl Places {
    pub fn new(folder: &Path) -> Self {
        Self(folder.to_owned())
    }

    /// The manager's, for the connection service.
    pub fn service(&self) -> PathBuf {
        self.0.join("service.sock")
    }

    /// The manager's, for the agents.
    pub fn agents(&self) -> PathBuf {
        self.0.join("agents.sock")
    }

    /// The manager's, for the settings window and `manager check`.
    pub fn settings(&self) -> PathBuf {
        self.0.join("settings.sock")
    }

    /// Belongs to the connection service's account.
    pub fn service_folder(&self) -> PathBuf {
        self.0.join("connection")
    }

    /// The connection service's, for the agents.
    pub fn desktops(&self) -> PathBuf {
        self.service_folder().join("desktops.sock")
    }
}

/// What a client sees instead of a desktop. The connection service has the words for it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Page {
    /// Its desktop comes next.
    Opening,
    /// The Mac's login window comes next, and wants the password of the Mac account.
    Password,
    /// `name` uses the Mac. `declined`: they were asked, and want to go on.
    InUse { name: String, declined: bool },
    /// `name` is asked right now.
    Asking { name: String },
    /// Another person is about to get the Mac.
    Busy { name: String },
    /// The desktop of the last person is being locked.
    Switching,
    /// Nobody uses the Mac any more.
    Available,
    /// This domain account may not log on.
    NoRight { user: String },
    Failed(Trouble),
    /// macOS asks for an administrator's password on the client's desktop, in the prompt with this number. `what` is the
    /// prompt's own text. The desktop stays behind the page.
    Confirm { prompt: u32, what: String },
    /// The login card answers it. The desktop stays behind this page too.
    Confirming { prompt: u32 },
    /// The connection ends in 2 minutes, because nobody does anything or because its time is up. The connection service
    /// shows it by itself.
    Ends { idle: bool },
}

impl Page {
    /// Whether the desktop goes on behind it.
    pub fn is_over_desktop(&self) -> bool {
        matches!(self, Self::Confirm { .. } | Self::Confirming { .. } | Self::Ends { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Trouble {
    /// `name` uses the Mac, and their desktop can't show the question.
    CantAsk { name: String },
    /// Somebody else's account was opened at the login window.
    WrongAccount,
    TooLong(Slow),
    CantLock,
    NoPicture,
}

/// What didn't happen in time.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Slow {
    /// The Mac's screen still belongs to somebody else, or to nobody.
    Screen,
    LoginWindow,
    /// Nobody logged in at the login window.
    Password,
    /// The program that sends the desktop didn't start there.
    Agent,
}

/// The buttons on the pages.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Choice {
    Open,
    /// Ask the person who uses the Mac.
    Ask,
    /// End the connection.
    Cancel,
    /// The login card may answer the prompt with this number.
    Allow(u32),
    /// The person answers it on the desktop.
    Myself(u32),
    Deny(u32),
}

/// Why the service ends a connection.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Reason {
    /// Another person has the Mac now, or the same one at another device.
    TakenOver,
    LoggedOff,
    /// The person at the client wanted it.
    Closed,
    NoRight,
}

/// From the connection service to the manager.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FromService {
    /// The first message.
    Hello { version: u32 },
    /// It ends right after this.
    CantStart { reason: String },
    /// The answer to a [`ToService::Check`].
    Checked { ask: u32, domain: Domain },
    /// Somebody logged on with a Kerberos ticket. `client` is a new number each time.
    Came { client: u32, name: Vec<String>, realm: String },
    Chose { client: u32, choice: Choice },
    /// The agent doesn't send the desktop of this permit.
    NoPicture { client: u32, permit: u32 },
    Left { client: u32 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToService {
    Page { client: u32, page: Page },
    /// Show the desktop of the agent that runs as `uid`. Its agent sends it only for this `permit`. With the same one as
    /// before, it comes back from behind a page.
    Desktop { client: u32, uid: u32, permit: u32 },
    End { client: u32, reason: Reason },
    /// Try what a logon needs of the domain. `ask` is new each time.
    Check { ask: u32 },
}

/// macOS asks for an administrator's password.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    /// New for each one.
    pub number: u32,
    /// What it says, in the language of the Mac.
    pub what: String,
}

/// From an agent to the manager.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FromAgent {
    /// The first message.
    Hello { version: u32 },
    /// Whenever it changes. The login window counts as locked.
    State { locked: bool, on_screen: bool },
    /// No answer in time is a yes.
    Answer { ask: u32, yes: bool },
    /// The answer to a [`ToAgent::Check`]: whether macOS lets it record the screen, and use the keyboard and the mouse.
    Checked { ask: u32, screen: bool, input: bool },
    /// Whenever it changes.
    Prompt(Option<Prompt>),
    /// The prompt with this number didn't take the PIN.
    CantConfirm { prompt: u32 },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToAgent {
    /// The desktop may be sent, for the client that has this permit too. It replaces an earlier one.
    Permit { permit: u32 },
    /// It may not be sent any more.
    Withdraw,
    Lock,
    ShowLoginWindow,
    /// Ask the person at the desktop whether `name` may have the Mac.
    Ask { ask: u32, name: String },
    StopAsking,
    /// Type the PIN of the card in the reader.
    TypePin { pin: Pin },
    /// Type it into the prompt with this number, and nowhere else.
    Confirm { prompt: u32, pin: Pin },
    /// Cancel the prompt with this number.
    Dismiss { prompt: u32 },
    /// Say what macOS allows. `ask` is new each time.
    Check { ask: u32 },
}

/// From the settings window to the manager.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FromSettings {
    /// The first message.
    Hello { version: u32 },
    /// Check the whole setup. It takes a moment.
    Check,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToSettings {
    Checked(Vec<Finding>),
}

/// The PIN of a login card. It isn't in the log.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Pin(pub String);

impl std::fmt::Debug for Pin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("(PIN)")
    }
}

impl Drop for Pin {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}
