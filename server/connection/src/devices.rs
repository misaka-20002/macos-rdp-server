//! What a client shares with the desktop besides picture and input. It comes and goes with the desktop that the client
//! sees, while the client's channels stay open. Each device is on its own: without its channel, or if the agent can't do
//! it, the others go on.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use ironrdp_server::{AudioWave, RdpdrHandle};
use link::clipboard::Message;
use link::drive::Drive;
use link::printer::Printer;
use link::{FromAgent, Recorder, ToAgent};
use tokio::sync::mpsc::{Sender, UnboundedSender};

use crate::authenticator::Authenticator;
use crate::camera::Camera;
use crate::channel::Client;
use crate::clipboard::Clipboard;
use crate::drives::Drives;
use crate::microphone::Microphone;
use crate::printers::Printers;
use crate::sound::{Compress, Sound};
use crate::ToHub;

/// The way to an agent, with the bytes that belong to a message.
pub type Agent = UnboundedSender<(ToAgent, Vec<u8>)>;

/// From the client's channels.
pub enum Event {
    /// Channels can be opened to it. What they get goes the second way.
    HasChannels(Client, ToHub),
    HasClipboard(Client),
    Clipboard(Message, Vec<u8>),
    HasSound(Sender<AudioWave>, Compress),
    /// The client doesn't get it in time, or does again.
    SoundIsLate(bool),
    /// Is set while the client's window is minimized.
    Minimized(Arc<AtomicBool>),
    HasDrives(RdpdrHandle, Vec<Drive>),
    HasPrinters(RdpdrHandle, Vec<Printer>),
    /// Drives and printers that the client doesn't have any more.
    Removed(Vec<u32>),
    Microphone { stereo: bool, sound: Vec<u8> },
    /// The name of its channel, and the version of the protocol.
    HasCamera(String, u8),
    CameraGoes(String),
    /// `camera` is higher for each time that one is turned on.
    Camera { camera: u32, width: u32, height: u32, picture: Vec<u8> },
    /// Its pictures can't be used.
    CameraFails { camera: u32 },
}

#[derive(Default)]
pub struct Devices {
    /// The agent of the desktop that has them.
    desktop: Option<Agent>,
    clipboard: Clipboard,
    sound: Sound,
    drives: Drives,
    printers: Printers,
    microphone: Microphone,
    camera: Camera,
    authenticator: Authenticator,
}

impl Devices {
    pub fn client(&mut self, event: Event) {
        match event {
            Event::HasChannels(client, events) => {
                self.microphone.opens(client.clone(), events.clone(), self.desktop.as_ref());
                self.camera.opens(client.clone(), events);
                self.authenticator.opens(client, self.desktop.as_ref());
            }
            Event::HasClipboard(client) => self.clipboard.opens(client),
            Event::Clipboard(message, bytes) => self.clipboard.client_says(message, bytes, self.desktop.as_ref()),
            Event::HasSound(client, compress) => self.sound.opens(client, compress, self.desktop.as_ref()),
            Event::SoundIsLate(late) => self.sound.is_late(late),
            Event::Minimized(minimized) => self.sound.minimized = Some(minimized),
            Event::HasDrives(client, drives) => self.drives.opens(client, drives, self.desktop.as_ref()),
            Event::HasPrinters(client, printers) => self.printers.opens(client, printers, self.desktop.as_ref()),
            Event::Removed(devices) => {
                self.drives.removed(&devices, self.desktop.as_ref());
                self.printers.removed(&devices, self.desktop.as_ref());
            }
            Event::Microphone { stereo, sound } => {
                if let Some(desktop) = self.desktop.as_ref().filter(|_| self.microphone.is_on()) {
                    let _ = desktop.send((ToAgent::Microphone { stereo }, sound));
                }
            }
            Event::HasCamera(name, version) => self.camera.comes(name, version, self.desktop.as_ref()),
            Event::CameraGoes(name) => self.camera.goes(&name),
            Event::CameraFails { camera } => self.camera.fails(camera),
            Event::Camera { camera, width, height, picture } => {
                self.camera.sees(camera, (width, height), picture, self.desktop.as_ref());
            }
        }
    }

    /// The client sees a desktop. It may have the devices already.
    pub fn desktop_comes(&mut self, agent: &Agent) {
        if self.desktop.is_none() {
            self.clipboard.desktop_comes(agent);
            self.sound.desktop_comes(agent);
            self.drives.desktop_comes(agent);
            self.printers.desktop_comes(agent);
            self.microphone.desktop_comes(agent);
            self.camera.desktop_comes(agent);
            self.authenticator.desktop_comes(agent);
            self.desktop = Some(agent.clone());
        }
    }

    pub fn desktop_goes(&mut self) {
        if self.desktop.take().is_some() {
            self.clipboard.desktop_goes();
            self.microphone.is_used(false);
            self.camera.is_used(false);
            self.authenticator.desktop_goes();
        }
    }

    /// The pictures may take this many bits a second from now on.
    pub fn network(&mut self, bitrate: u32) {
        self.sound.network(bitrate);
    }

    /// From the desktop that has them.
    pub fn desktop_says(&mut self, message: &FromAgent, bytes: &[u8]) {
        let Some(desktop) = &self.desktop else { return };
        match message {
            FromAgent::Clipboard { message, .. } => self.clipboard.desktop_says(message.clone(), bytes.to_vec()),
            FromAgent::Sound { compressed, .. } => self.sound.plays(bytes, *compressed, desktop),
            FromAgent::Work { ask, drive, work, .. } => {
                self.drives.desktop_asks(*ask, *drive, work.clone(), bytes.to_vec(), desktop);
            }
            FromAgent::UseXps { printer, .. } => self.printers.use_xps(*printer),
            FromAgent::Print { ask, printer, .. } => {
                self.printers.desktop_prints(*ask, *printer, bytes.to_vec(), desktop);
            }
            FromAgent::InUse { recorder: Recorder::Microphone, used, .. } => self.microphone.is_used(*used),
            FromAgent::InUse { recorder: Recorder::Camera, used, .. } => self.camera.is_used(*used),
            FromAgent::Authenticate { ask, .. } => self.authenticator.desktop_asks(*ask, bytes.to_vec(), desktop),
            FromAgent::Authenticated { ask, .. } => self.authenticator.desktop_ends(*ask),
            _ => {}
        }
    }
}
