//! The sound of the desktop, for the client (MS-RDPEA). It is only good at once: what the client can't take is lost, and
//! never played late.
//!
//! As from Windows, the client's own setting says whether it may be compressed. Compressed sound takes a tenth of the
//! network, and comes about 50 ms later.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use ironrdp_rdpsnd::pdu::{AudioFormat, QualityMode, WaveFormat};
use ironrdp_rdpsnd::server::{NegotiatedFormat, RdpsndError, RdpsndServerHandler};
use ironrdp_server::{AudioWave, ServerEvent, ServerEventSender, SoundServerFactory};
use link::ToAgent;
use tokio::sync::mpsc::{Sender, UnboundedSender};
use tokio::time::Instant;
use tracing::info;

use crate::devices::{Agent, Event};
use crate::hub::FromClient;
use crate::ToHub;

/// When the pictures get less than this many bits a second, the sound has to take less too.
const SLOW: u32 = 10_000_000;
/// It stays compressed for so long after that, because every change can be heard.
const STAYS: Duration = Duration::from_secs(60);
/// The client hasn't got the last half second of it yet. It confirms every part, of about 20 ms, as soon as it is there.
const LATE: usize = 25;

/// Whether the sound is compressed: "audioqualitymode" in the settings of mstsc, or what both sides can do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Compress {
    Never,
    /// What mstsc asks for if nobody has changed it.
    WhenSlow,
    Always,
}

impl Compress {
    fn new(quality: Option<QualityMode>, common: &[NegotiatedFormat]) -> Self {
        let has = |pcm| common.iter().any(|common| (common.format().format == WaveFormat::PCM) == pcm);
        match quality {
            _ if !has(false) => Self::Never,
            _ if !has(true) => Self::Always,
            Some(QualityMode::Dynamic) => Self::WhenSlow,
            Some(QualityMode::Medium) => Self::Always,
            Some(QualityMode::High) | None => Self::Never,
        }
    }
}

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
        let format = |format, n_avg_bytes_per_sec| AudioFormat {
            format,
            n_channels: 2,
            n_samples_per_sec: 44_100,
            n_avg_bytes_per_sec,
            n_block_align: 4,
            bits_per_sample: 16,
            data: None,
        };
        Box::new(Channel {
            formats: [format(WaveFormat::PCM, 44_100 * 4), format(WaveFormat::AAC_MS, link::SOUND / 8)],
            quality: None,
            compress: Compress::Never,
            late: false,
            events: self.events.clone(),
            to_client: self.to_client.clone(),
        })
    }

    fn set_audio_sender(&mut self, audio_sender: Sender<AudioWave>) {
        self.to_client = Some(audio_sender);
    }
}

struct Channel {
    formats: [AudioFormat; 2],
    quality: Option<QualityMode>,
    compress: Compress,
    late: bool,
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

    fn quality_mode(&mut self, quality: QualityMode) {
        self.quality = Some(quality);
    }

    fn choose_format<'a>(&mut self, common: &'a [NegotiatedFormat]) -> Option<&'a NegotiatedFormat> {
        self.compress = Compress::new(self.quality, common);
        common.first()
    }

    fn start(&mut self, _format: &NegotiatedFormat) -> Result<(), Box<dyn RdpsndError>> {
        if let Some(to_client) = &self.to_client {
            info!(quality = ?self.quality, compress = ?self.compress, "the client takes the sound");
            self.events.send(FromClient::Device(Event::HasSound(to_client.clone(), self.compress)));
        }
        Ok(())
    }

    fn stop(&mut self) {}

    fn unconfirmed_waves_changed(&mut self, unconfirmed: usize) {
        let late = unconfirmed >= LATE;
        if late != self.late {
            self.late = late;
            self.events.send(FromClient::Device(Event::SoundIsLate(late)));
        }
    }
}

/// A minimized mstsc plays what it gets in the meantime later. It says so for a moment also when it is only busy.
const MINIMIZED: Duration = Duration::from_secs(1);

pub struct Sound {
    client: Option<(Sender<AudioWave>, Compress)>,
    started: Instant,
    pub minimized: Option<Arc<AtomicBool>>,
    minimized_since: Option<Instant>,
    /// The pictures say so, or the sound itself.
    slow: (bool, bool),
    was_slow: Option<Instant>,
    /// What the desktop was told.
    compressed: bool,
}

impl Default for Sound {
    fn default() -> Self {
        Self {
            client: None,
            started: Instant::now(),
            minimized: None,
            minimized_since: None,
            slow: (false, false),
            was_slow: None,
            compressed: false,
        }
    }
}

impl Sound {
    pub fn opens(&mut self, client: Sender<AudioWave>, compress: Compress, desktop: Option<&Agent>) {
        self.client = Some((client, compress));
        if let Some(desktop) = desktop {
            self.desktop_comes(desktop);
        }
    }

    /// Without a client that takes it, the Mac plays it itself.
    pub fn desktop_comes(&mut self, desktop: &Agent) {
        if self.client.is_some() {
            self.compressed = self.compresses();
            let _ = desktop.send((ToAgent::Sound { compressed: self.compressed }, Vec::new()));
        }
    }

    fn compresses(&self) -> bool {
        match self.client {
            Some((_, Compress::Always)) => true,
            Some((_, Compress::WhenSlow)) => {
                self.slow != (false, false) || self.was_slow.is_some_and(|was| was.elapsed() < STAYS)
            }
            _ => false,
        }
    }

    /// The pictures may take this many bits a second from now on.
    pub fn network(&mut self, bitrate: u32) {
        self.slows((bitrate < SLOW, self.slow.1));
    }

    pub fn is_late(&mut self, late: bool) {
        self.slows((self.slow.0, late));
    }

    fn slows(&mut self, slow: (bool, bool)) {
        if (slow, self.slow) != ((false, false), (false, false)) {
            self.was_slow = Some(Instant::now());
        }
        self.slow = slow;
    }

    pub fn plays(&mut self, sound: &[u8], compressed: bool, desktop: &Agent) {
        if self.compresses() != self.compressed {
            self.desktop_comes(desktop);
            info!(compressed = self.compressed, "the sound follows the network");
        }
        if !self.minimized.as_ref().is_some_and(|minimized| minimized.load(Ordering::Relaxed)) {
            self.minimized_since = None;
        } else if self.minimized_since.get_or_insert_with(Instant::now).elapsed() >= MINIMIZED {
            return;
        }
        if let Some((client, _)) = &self.client {
            // How long it is can only be seen from what isn't compressed.
            let ms = compressed.then_some(1024.0 / 44.1);
            // The protocol's clock has 32 bits.
            let _ = client.try_send((sound.to_vec(), self.started.elapsed().as_millis() as u32, ms));
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::{channel, unbounded_channel};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn the_sound_is_compressed_while_the_network_is_slow() {
        for (compress, at_first, slow) in
            [(Compress::Never, false, false), (Compress::WhenSlow, false, true), (Compress::Always, true, true)]
        {
            let ((client, mut waves), (desktop, mut told)) = (channel(50), unbounded_channel());
            let mut sound = Sound::default();
            sound.opens(client, compress, Some(&desktop));
            // What the desktop was told last, once it has played something.
            let mut plays = |sound: &mut Sound, before: bool| {
                sound.plays(&[1; 4], before, &desktop);
                assert_eq!(waves.try_recv().unwrap().2.is_some(), before);
                let mut last = before;
                while let Ok((ToAgent::Sound { compressed }, _)) = told.try_recv() {
                    last = compressed;
                }
                last
            };
            assert_eq!(plays(&mut sound, at_first), at_first, "{compress:?}");
            sound.network(SLOW - 1);
            assert_eq!(plays(&mut sound, at_first), slow, "{compress:?}");
            tokio::time::advance(STAYS * 2).await;
            assert_eq!(plays(&mut sound, slow), slow, "still slow, {compress:?}");
            sound.network(SLOW);
            tokio::time::advance(STAYS / 2).await;
            assert_eq!(plays(&mut sound, slow), slow, "not for long yet, {compress:?}");
            tokio::time::advance(STAYS / 2).await;
            assert_eq!(plays(&mut sound, slow), at_first, "{compress:?}");
            sound.is_late(true);
            assert_eq!(plays(&mut sound, at_first), slow, "{compress:?}");
        }
    }
}
