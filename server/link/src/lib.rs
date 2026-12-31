//! What the parts of the server say to each other, over private Unix sockets: here the connection service and the session
//! agents, in [`control`] the manager and both of them. Nothing here is about RDP: an agent doesn't know what kind of
//! client looks at its desktop.
//!
//! A message is two lengths, a JSON value, and bytes that belong to it, such as an encoded picture.

pub mod check;
pub mod clipboard;
pub mod control;
pub mod drive;
pub mod printer;
mod private_file;

pub use private_file::read_private_file;

use std::io;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// Both sides have to have the same.
pub const VERSION: u32 = 17;

/// Bits per second of the compressed sound, which mstsc takes only at certain rates.
pub const SOUND: u32 = 128_000;

/// A check of a Mac with many accounts has a long answer.
const MAX_VALUE: usize = 1024 * 1024;
/// A copied picture of a large screen is not compressed.
pub const MAX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// The client's keyboard, as Windows numbers the layouts. 0 if it isn't known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Keyboard {
    pub layout: u32,
    /// Of a Mac, so its keys need no translation.
    pub mac: bool,
}

/// A finger on the client's touch screen.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Finger {
    pub id: u8,
    /// It may leave the picture.
    pub x: i32,
    pub y: i32,
    pub down: bool,
    /// It lifted, but it meant nothing.
    pub canceled: bool,
}

/// What the mouse pointer looks like.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PointerShape {
    pub width: u16,
    pub height: u16,
    /// The pixel that points.
    pub hot: (u16, u16),
}

/// One of the client's monitors, in pixels. The main one is at (0, 0), so others may have negative positions.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Monitor {
    pub left: i32,
    pub top: i32,
    pub width: u16,
    pub height: u16,
    /// How large Windows draws things on it, in percent, if the client says so.
    pub scale: Option<u16>,
}

/// A part of a monitor, in pixels from its top left corner.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Area {
    pub left: u16,
    pub top: u16,
    pub width: u16,
    pub height: u16,
}

/// What of the client's can see or hear the person there. It is on only while an app on the Mac uses it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Recorder {
    Camera,
    Microphone,
}

/// From the connection service to an agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ToAgent {
    /// Send the desktop from now on, as large as these monitors, if the manager gave the same `permit`. `show` is new
    /// each time. `fingers` is how many the client's touch screen takes, or 0. `bitrate` is for all monitors together.
    Show { show: u32, permit: u32, monitors: Vec<Monitor>, keyboard: Keyboard, fingers: u16, bitrate: u32 },
    /// The network can take this much from now on.
    Bitrate { bitrate: u32 },
    /// Send nothing more. Keys that are still down are let go.
    Hide,
    /// The client has one more of the pictures of this monitor. See [`IN_FLIGHT`].
    Seen { monitor: u8 },
    /// The client has one more [`FromAgent::Sharp`] of this monitor.
    SeenSharp { monitor: u8 },
    /// A key by its PC scan code.
    Key { code: u8, extended: bool, down: bool },
    /// A UTF-16 unit, from a client's on-screen keyboard.
    Unicode { unit: u16, down: bool },
    /// Num Lock and the like, as RDP's TS_SYNC flags.
    Locks { flags: u8 },
    /// Positions are pixels from the top left corner of the rectangle around all monitors.
    Move { x: u16, y: u16 },
    Click { x: u16, y: u16, button: Button, down: bool },
    /// The mouse went this far, and maybe a button changed there.
    Nudge { x: i32, y: i32, button: Option<(Button, bool)> },
    /// All fingers that changed at the same time. Positions are pixels from the corner of the main monitor.
    Fingers(Vec<Finger>),
    /// 120 is one notch. Up and right are positive.
    Wheel { x: i16, y: i16 },
    /// Send the sound too, instead of playing it on the Mac, until [`Self::Hide`]. It can come again to change
    /// `compressed`.
    Sound { compressed: bool },
    /// For as long as the desktop is shown.
    Clipboard(clipboard::Message),
    /// The client may have one of these. Say with [`FromAgent::InUse`] when an app starts or stops using the Mac's, for as
    /// long as the desktop is shown.
    Watch(Recorder),
    /// From the client's microphone: 16 bits at 44.1 kHz.
    Microphone { stereo: bool },
    /// A picture of the client's camera, in H.264 (Annex B).
    Camera { width: u32, height: u32 },
    /// The client's drives, which come with this as a list of [`drive::Drive`]. For as long as the desktop is shown.
    Drives,
    /// The client's printers, which come with this as a list of [`printer::Printer`]. For as long as the desktop is shown.
    Printers,
    /// The answer to a [`FromAgent::Work`] or [`FromAgent::Print`]. What was asked for comes with this.
    Worked { ask: u32, refused: Option<drive::Refusal> },
    /// The client can be asked for its authenticator (MS-RDPEWA), if it has one, for as long as the desktop is shown.
    Authenticator,
    /// The answer to a [`FromAgent::Authenticate`] comes with this, or there won't be one.
    Authenticated { ask: u32, done: bool },
}

/// How many pictures of a monitor an agent sends before the client has seen the first of them.
pub const IN_FLIGHT: usize = 3;

/// From an agent to the connection service.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FromAgent {
    /// The first message.
    Hello { version: u32 },
    /// A picture of the monitor with this number in the list, in H.264 (Annex B), comes with this. The first one of each
    /// monitor is a key frame. A monitor that the Mac has no display for gets none. Only the `areas` change for the client.
    Picture { show: u32, monitor: u8, width: u16, height: u16, key: bool, areas: Vec<Area> },
    /// Parts of the monitor without loss come with this, in ClearCodec (MS-RDPEGFX 2.2.4.1) one after the other, each as
    /// long as it says here. The last picture had the same size.
    Sharp { show: u32, monitor: u8, width: u16, height: u16, areas: Vec<(Area, u32)> },
    /// The pointer has this shape now, or is hidden. Its pixels come with this: blue, green, red, alpha, the lowest row
    /// first.
    Pointer { show: u32, shape: Option<PointerShape> },
    /// The desktop can't be shown.
    Failed { show: u32, reason: String },
    /// About 20 ms of sound come with this: 44.1 kHz, two channels, 16 bits. If `compressed`, it is one packet of AAC-LC
    /// without a header, with 1024 samples of each channel. Silence isn't sent.
    Sound { permit: u32, compressed: bool },
    Clipboard { permit: u32, message: clipboard::Message },
    /// For a drive of the client. `ask` is new each time.
    Work { permit: u32, ask: u32, drive: u32, work: drive::Work },
    /// Jobs for this printer come in XPS from now on, and not in what its driver takes.
    UseXps { permit: u32, printer: u32 },
    /// The job comes with this. `ask` is as for a [`FromAgent::Work`].
    Print { permit: u32, ask: u32, printer: u32 },
    /// The answer to a [`ToAgent::Watch`], each time that it changes. At first it isn't used.
    InUse { permit: u32, recorder: Recorder, used: bool },
    /// The request comes with this, as MS-RDPEWA has it. `ask` is new each time.
    Authenticate { permit: u32, ask: u32 },
    /// Nothing more is wanted of that request.
    Authenticated { permit: u32, ask: u32 },
}

pub async fn write<T: Serialize>(to: &mut (impl AsyncWrite + Unpin), value: &T, bytes: &[u8]) -> io::Result<()> {
    let value = serde_json::to_vec(value)?;
    let length = |len: usize| u32::try_from(len).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let mut head = Vec::with_capacity(8 + value.len());
    head.extend(length(value.len())?.to_be_bytes());
    head.extend(length(bytes.len())?.to_be_bytes());
    head.extend(value);
    to.write_all(&head).await?;
    to.write_all(bytes).await
}

/// Not cancel safe.
pub async fn read<T: DeserializeOwned>(from: &mut (impl AsyncRead + Unpin)) -> io::Result<(T, Vec<u8>)> {
    let value = from.read_u32().await? as usize;
    let bytes = from.read_u32().await? as usize;
    if value > MAX_VALUE || bytes > MAX_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "the message is too large"));
    }
    let mut buffer = vec![0; value];
    from.read_exact(&mut buffer).await?;
    let value = serde_json::from_slice(&buffer)?;
    buffer.resize(bytes, 0);
    from.read_exact(&mut buffer).await?;
    Ok((value, buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn messages_arrive_as_they_were_sent() {
        let areas = vec![Area { left: 64, top: 0, width: 64, height: 32 }];
        let picture = FromAgent::Picture { show: 7, monitor: 0, width: 1920, height: 1080, key: true, areas };
        let mut wire = Vec::new();
        write(&mut wire, &picture, &[1, 2, 3]).await.unwrap();
        write(&mut wire, &ToAgent::Hide, &[]).await.unwrap();
        let mut from = wire.as_slice();
        assert_eq!(read::<FromAgent>(&mut from).await.unwrap(), (picture, vec![1, 2, 3]));
        assert_eq!(read::<ToAgent>(&mut from).await.unwrap(), (ToAgent::Hide, vec![]));
        assert_eq!(read::<ToAgent>(&mut from).await.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[tokio::test]
    async fn a_message_that_is_too_large_is_refused_before_it_is_read() {
        let wire = [0xFF; 8];
        assert_eq!(read::<ToAgent>(&mut wire.as_slice()).await.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
