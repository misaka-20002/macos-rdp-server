//! The sound of the desktop, for the client (MS-RDPEA). It is only good at once: what the client can't take is lost, and
//! never played late.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ironrdp_rdpsnd::pdu::{AudioFormat, WaveFormat};
use ironrdp_rdpsnd::server::{NegotiatedFormat, RdpsndError, RdpsndServerHandler};
use ironrdp_server::{AudioWave, ServerEvent, ServerEventSender, SoundServerFactory};
use link::ToAgent;
use tokio::sync::mpsc::{Sender, UnboundedSender};
use tracing::info;

use crate::devices::{Agent, Event};
use crate::hub::FromClient;
use crate::ToHub;

/// Makes the sound channel of a connection.
pub struct Factory {
    pub events: ToHub,
    pub to_client: Option<Sender<AudioWave>>,
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, _sender: UnboundedSender<ServerEvent>) {}
}

impl SoundServerFactory for Factory {
    fn build_backend(&self) -> Box<dyn RdpsndServerHandler> {
        // As the agent sends it, see `FromAgent::Sound`.
        let format = AudioFormat {
            format: WaveFormat::PCM,
            n_channels: 2,
            n_samples_per_sec: 44_100,
            n_avg_bytes_per_sec: 44_100 * 4,
            n_block_align: 4,
            bits_per_sample: 16,
            data: None,
        };
        Box::new(Channel { formats: [format], events: self.events.clone(), to_client: self.to_client.clone() })
    }

    fn set_audio_sender(&mut self, audio_sender: Sender<AudioWave>) {
        self.to_client = Some(audio_sender);
    }
}

struct Channel {
    formats: [AudioFormat; 1],
    events: ToHub,
    to_client: Option<Sender<AudioWave>>,
}

impl core::fmt::Debug for Channel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Channel")
    }
}

impl RdpsndServerHandler for Channel {
    fn get_formats(&self) -> &[AudioFormat] {
        &self.formats
    }

    fn choose_format<'a>(&mut self, common: &'a [NegotiatedFormat]) -> Option<&'a NegotiatedFormat> {
        common.first()
    }

    fn start(&mut self, _format: &NegotiatedFormat) -> Result<(), Box<dyn RdpsndError>> {
        if let Some(to_client) = &self.to_client {
            info!("the client takes the sound");
            self.events.send(FromClient::Device(Event::HasSound(to_client.clone())));
        }
        Ok(())
    }

    fn stop(&mut self) {}
}

/// A minimized mstsc plays what it gets in the meantime later. It says so for a moment also when it is only busy.
const MINIMIZED: Duration = Duration::from_secs(1);

pub struct Sound {
    client: Option<Sender<AudioWave>>,
    started: Instant,
    pub minimized: Option<Arc<AtomicBool>>,
    minimized_since: Option<Instant>,
}

impl Default for Sound {
    fn default() -> Self {
        Self { client: None, started: Instant::now(), minimized: None, minimized_since: None }
    }
}

impl Sound {
    pub fn opens(&mut self, client: Sender<AudioWave>, desktop: Option<&Agent>) {
        self.client = Some(client);
        if let Some(desktop) = desktop {
            self.desktop_comes(desktop);
        }
    }

    /// Without a client that takes it, the Mac plays it itself.
    pub fn desktop_comes(&mut self, desktop: &Agent) {
        if self.client.is_some() {
            let _ = desktop.send((ToAgent::Sound, Vec::new()));
        }
    }

    pub fn plays(&mut self, sound: &[u8]) {
        if !self.minimized.as_ref().is_some_and(|minimized| minimized.load(Ordering::Relaxed)) {
            self.minimized_since = None;
        } else if self.minimized_since.get_or_insert_with(Instant::now).elapsed() >= MINIMIZED {
            return;
        }
        if let Some(client) = &self.client {
            // The protocol's clock has 32 bits.
            let _ = client.try_send((sound.to_vec(), self.started.elapsed().as_millis() as u32, None));
        }
    }
}
