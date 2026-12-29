//! The client's microphone (MS-RDPEAI). The desktop that the client sees gets the sound; while the client sees a page,
//! nobody does.

use ironrdp_rdpsnd::pdu::AudioFormat;
use ironrdp_server::{AudinSampleSink, AudinServer, AudinServerFactory};
use tracing::info;

use crate::devices::Event;
use crate::hub::FromClient;
use crate::ToHub;

/// Makes the microphone's channel of a connection.
pub struct Factory(pub ToHub);

impl AudinServerFactory for Factory {
    fn build_processor(&self) -> AudinServer {
        AudinServer::new(Some(Box::new(Microphone { events: self.0.clone(), stereo: false })))
    }
}

struct Microphone {
    events: ToHub,
    stereo: bool,
}

impl AudinSampleSink for Microphone {
    /// The channel only takes 16 bits at 44.1 kHz.
    fn on_format(&mut self, format: &AudioFormat) {
        info!(channels = format.n_channels, "the client shares a microphone");
        self.stereo = format.n_channels == 2;
    }

    fn on_data(&mut self, sound: &[u8]) {
        self.events.send(FromClient::Device(Event::Microphone { stereo: self.stereo, sound: sound.to_vec() }));
    }
}
