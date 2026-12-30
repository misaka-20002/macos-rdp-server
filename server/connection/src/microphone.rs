//! The client's microphone (MS-RDPEAI). The desktop that the client sees gets the sound, and only while an app there
//! listens: its channel is open just as long, as with a Windows host.

use ironrdp_rdpsnd::pdu::AudioFormat;
use ironrdp_server::{AudinSampleSink, AudinServer};
use link::{Recorder, ToAgent};
use tracing::info;

use crate::channel::{Client, Open};
use crate::devices::{Agent, Event};
use crate::hub::FromClient;
use crate::ToHub;

#[derive(Default)]
pub struct Microphone {
    client: Option<(Client, ToHub)>,
    open: Option<Open>,
}

impl Microphone {
    pub fn opens(&mut self, client: Client, events: ToHub, desktop: Option<&Agent>) {
        self.client = Some((client, events));
        if let Some(desktop) = desktop {
            self.desktop_comes(desktop);
        }
    }

    pub fn desktop_comes(&self, desktop: &Agent) {
        if self.client.is_some() {
            let _ = desktop.send((ToAgent::Watch(Recorder::Microphone), Vec::new()));
        }
    }

    pub fn is_on(&self) -> bool {
        self.open.is_some()
    }

    pub fn is_used(&mut self, used: bool) {
        if used == self.is_on() {
            return;
        }
        info!(used, "an app on the Mac uses the microphone");
        self.open = self.client.as_ref().filter(|_| used).map(|(client, events)| {
            Open::new(client, AudinServer::new(Some(Box::new(Sound { events: events.clone(), stereo: false }))))
        });
    }
}

struct Sound {
    events: ToHub,
    stereo: bool,
}

impl AudinSampleSink for Sound {
    /// The channel only takes 16 bits at 44.1 kHz.
    fn on_format(&mut self, format: &AudioFormat) {
        info!(channels = format.n_channels, "the client's microphone is on");
        self.stereo = format.n_channels == 2;
    }

    fn on_data(&mut self, sound: &[u8]) {
        self.events.send(FromClient::Device(Event::Microphone { stereo: self.stereo, sound: sound.to_vec() }));
    }
}
