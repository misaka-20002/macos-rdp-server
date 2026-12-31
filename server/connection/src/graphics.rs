//! The client's side of the picture, through the RDP graphics pipeline (MS-RDPEGFX). Each page and each desktop gets a
//! surface of its own after a reset of the graphics, so that nothing of the last one can stay on the client's screen.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ironrdp_dvc::{encode_dvc_messages, DvcEncode, DvcMessage};
use ironrdp_egfx::pdu::{Avc420Region, CapabilitiesAdvertisePdu, CapabilitySet};
use ironrdp_egfx::server::{GraphicsPipelineHandler, GraphicsPipelineServer, MixedTilePayload, QoeMetrics};
use ironrdp_graphics::zgfx::{compress_and_wrap_egfx, CompressionMode, Compressor, Decompressor};
use ironrdp_pdu::geometry::ExclusiveRectangle;
use ironrdp_pdu::{Encode, EncodeResult, WriteCursor};
use ironrdp_server::{
    EgfxServerMessage, GfxContext, GfxDvcBridge, GfxServerFactory, GfxServerHandle, ServerEvent, ServerEventSender,
};
use ironrdp_svc::ChannelFlags;
use link::Area;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::hub::FromClient;
use crate::monitor_layout::Layout;
use crate::monitors;
use crate::page::{self, Words};
use crate::pointer::Pointer;
use crate::stage::Client;
use crate::udp::Way;
use crate::ToHub;

/// What a client says as its queue depth if it won't confirm more pictures.
const NO_MORE_CONFIRMATIONS: u32 = 0xFFFF_FFFF;
/// After so many pictures that took it no time at all, it may be showing nothing.
const NOT_SHOWN: u32 = 24;

/// Makes the graphics channel of each connection.
pub struct Factory {
    pub events: ToHub,
    /// What the client asked for.
    pub window: Arc<Mutex<Layout>>,
    pub to_client: Arc<Mutex<Option<UnboundedSender<ServerEvent>>>>,
    pub pointer: Arc<watch::Sender<Pointer>>,
    pub way: Arc<Way>,
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        *self.to_client.lock().unwrap_or_else(PoisonError::into_inner) = Some(sender);
    }
}

impl GfxServerFactory for Factory {
    fn build_gfx_handler(&self, _ctx: GfxContext) -> Box<dyn GraphicsPipelineHandler> {
        Box::new(Handler { events: self.events.clone(), way: Arc::clone(&self.way), graphics: None, not_shown: Some(0) })
    }

    fn build_server_with_handle(&self, _ctx: GfxContext) -> Option<(GfxDvcBridge, GfxServerHandle)> {
        let graphics = Arc::new(Mutex::new(None));
        let handler = Handler { events: self.events.clone(), way: Arc::clone(&self.way), graphics: Some(Arc::clone(&graphics)), not_shown: Some(0) };
        let server = Arc::new(Mutex::new(GraphicsPipelineServer::new(Box::new(handler))));
        *graphics.lock().unwrap_or_else(PoisonError::into_inner) = Some(Graphics {
            // Weak, because the handler is a part of the server.
            server: Arc::downgrade(&server),
            to_client: Arc::clone(&self.to_client),
            window: Arc::clone(&self.window),
            pointer: Arc::clone(&self.pointer),
            way: Arc::clone(&self.way),
            screen: monitors::one((1, 1)),
            surfaces: Vec::new(),
            on_page: false,
            started: Instant::now(),
            sharp: 0,
        });
        Some((GfxDvcBridge::new(Arc::clone(&server)), server))
    }
}

struct Handler {
    events: ToHub,
    way: Arc<Way>,
    /// Until the client is ready.
    graphics: Option<Arc<Mutex<Option<Graphics>>>>,
    /// How many pictures took the client no time, until one does.
    not_shown: Option<u32>,
}

impl GraphicsPipelineHandler for Handler {
    fn capabilities_advertise(&mut self, _pdu: &CapabilitiesAdvertisePdu) {}

    /// Runs inside the server's lock, so the rest happens elsewhere.
    fn on_ready(&mut self, negotiated: &CapabilitySet) {
        info!(?negotiated, "the client's graphics are ready");
        let graphics = self.graphics.as_ref().and_then(|g| g.lock().unwrap_or_else(PoisonError::into_inner).clone());
        if let Some(graphics) = graphics {
            self.events.send(FromClient::Ready(graphics));
        }
    }

    fn on_frame_ack(&mut self, frame_id: u32, queue_depth: u32, _total_frames_decoded: u32) {
        let silent = queue_depth == NO_MORE_CONFIRMATIONS;
        let arrived = self.way.seen(frame_id, silent);
        self.events.send(FromClient::Seen { number: frame_id, silent, arrived });
    }

    /// Only for the log: an mstsc that connects again from the same window can take all pictures and stay black.
    fn on_qoe_metrics(&mut self, metrics: QoeMetrics) {
        let Some(not_shown) = &mut self.not_shown else { return };
        if metrics.time_diff_dr > 0 {
            info!(pictures_before = *not_shown, "the client shows the pictures");
            self.not_shown = None;
            return;
        }
        *not_shown += 1;
        if *not_shown == NOT_SHOWN {
            warn!("the client may show nothing: no picture took it any time");
        }
    }

    /// An H.264 picture that is left out breaks all that follow; [`link::IN_FLIGHT`] limits them before they are made.
    fn max_frames_in_flight(&self) -> u32 {
        u32::MAX
    }
}

#[derive(Clone, Copy)]
struct Surface {
    id: u16,
    size: (u16, u16),
}

#[derive(Clone)]
pub struct Graphics {
    server: std::sync::Weak<Mutex<GraphicsPipelineServer>>,
    to_client: Arc<Mutex<Option<UnboundedSender<ServerEvent>>>>,
    window: Arc<Mutex<Layout>>,
    pointer: Arc<watch::Sender<Pointer>>,
    way: Arc<Way>,
    screen: Layout,
    /// One for each monitor that shows something, with its size. mstsc doesn't show one that is larger than a monitor.
    surfaces: Vec<Option<Surface>>,
    /// What they were made for.
    on_page: bool,
    started: Instant,
    /// How many ClearCodec bitmaps the client got. It counts them too, for the whole connection, and takes no other.
    sharp: u8,
}

/// Already as the client expects it.
struct Packed(Vec<u8>);

impl Encode for Packed {
    fn encode(&self, to: &mut WriteCursor<'_>) -> EncodeResult<()> {
        to.write_slice(&self.0);
        Ok(())
    }
    fn name(&self) -> &'static str {
        "packed graphics messages"
    }
    fn size(&self) -> usize {
        self.0.len()
    }
}

impl DvcEncode for Packed {}

/// These messages as a single compressed one. It refers to nothing before it, so the client may forget that.
fn pack(messages: &[DvcMessage]) -> Option<DvcMessage> {
    let mut all = Vec::new();
    for message in messages {
        let mut bytes = vec![0; message.size()];
        message.encode(&mut WriteCursor::new(&mut bytes)).ok()?;
        Decompressor::new().decompress(&bytes, &mut all).ok()?;
    }
    let packed = compress_and_wrap_egfx(&all, &mut Compressor::new(), CompressionMode::Auto).ok()?;
    Some(Box::new(Packed(packed)))
}

fn rectangle(area: &Area) -> ExclusiveRectangle {
    let (right, bottom) = (area.left.saturating_add(area.width), area.top.saturating_add(area.height));
    ExclusiveRectangle { left: area.left, top: area.top, right, bottom }
}

impl Graphics {
    pub fn window(&self) -> Layout {
        self.window.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn now(&self) -> u32 {
        // It may wrap: it is a time of day for the client.
        (self.started.elapsed().as_millis() % 86_400_000) as u32
    }

    /// Runs `change`, and sends what it leads to.
    fn with<T>(&self, change: impl FnOnce(&mut GraphicsPipelineServer) -> Option<T>) -> Option<T> {
        self.with_messages(change, |messages| messages)
    }

    fn with_messages<T>(
        &self,
        change: impl FnOnce(&mut GraphicsPipelineServer) -> Option<T>,
        messages: impl FnOnce(Vec<DvcMessage>) -> Vec<DvcMessage>,
    ) -> Option<T> {
        let server = self.server.upgrade()?;
        let mut server = server.lock().unwrap_or_else(PoisonError::into_inner);
        let result = change(&mut server);
        let channel = server.channel_id()?;
        let messages = messages(server.drain_output());
        if !messages.is_empty() {
            match encode_dvc_messages(channel, messages, ChannelFlags::SHOW_PROTOCOL) {
                Ok(messages) => {
                    // Still locked, so that the order stays.
                    let sender = self.to_client.lock().unwrap_or_else(PoisonError::into_inner);
                    sender.as_ref()?.send(ServerEvent::Egfx(EgfxServerMessage::SendMessages { messages })).ok()?;
                }
                Err(error) => warn!(%error, "can't encode graphics messages"),
            }
        }
        result
    }

    /// A new, empty screen.
    fn start(&mut self, screen: &Layout) {
        self.surfaces = vec![None; screen.monitors().len()];
        self.screen = screen.clone();
        let (width, height) = screen.desktop();
        self.with(|server| {
            // Some clients (FreeRDP) refuse a screen without monitors.
            server.resize_with_monitors(width, height, screen.client_monitors().to_vec());
            Some(())
        });
    }

    /// The surface of this monitor, for pictures of this size. It gets one with the first of them.
    fn surface(&mut self, monitor: usize, size: (u16, u16)) -> Option<Surface> {
        if let Some(surface) = *self.surfaces.get(monitor)? {
            return (surface.size == size).then_some(surface);
        }
        let at = *self.screen.monitors().get(monitor)?;
        let id = self.with(|server| {
            let id = server.create_surface(size.0, size.1)?;
            server.map_surface_to_output(id, at.x.into(), at.y.into());
            Some(id)
        })?;
        let surface = Surface { id, size };
        self.surfaces[monitor] = Some(surface);
        Some(surface)
    }

    /// Pixels as [`page::draw`] makes them, somewhere on the main monitor.
    fn put(&mut self, at: page::Rect, pixels: &[u8]) -> bool {
        let main = self.screen.primary();
        let size = self.screen.monitors()[main];
        let (Some(Surface { id: surface, .. }), now) = (self.surface(main, (size.width, size.height)), self.now()) else { return false };
        let small = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
        let region = ExclusiveRectangle {
            left: small(at.x),
            top: small(at.y),
            right: small(at.x + at.w),
            bottom: small(at.y + at.h),
        };
        self.with(|server| {
            server
                .try_send_uncompressed_region(surface, pixels, region, now)
                .inspect_err(|error| warn!(?error, "can't send a part of the page"))
                .ok()
        })
        .inspect(|number| self.way.sent(*number))
        .is_some()
    }
}

impl Client for Graphics {
    fn page(&mut self, screen: &Layout, words: &Words, keyboard: u32) {
        // From one page to the next, only the card changes.
        if !self.on_page || self.screen != *screen || self.surfaces.iter().all(Option::is_none) {
            self.start(screen);
            self.on_page = true;
        }
        let main = screen.monitors()[screen.primary()];
        let size = (main.width, main.height);
        let (card, _) = page::layout(size, words.buttons.len());
        if !self.put(card, &page::draw(size, words, keyboard)) {
            warn!(?size, "the page wasn't sent");
        }
    }

    fn desktop(&mut self, screen: &Layout) {
        self.start(screen);
        self.on_page = false;
    }

    fn round_trip(&self) -> Option<Duration> {
        self.way.round_trip()
    }

    fn has_arrived(&self, number: u32) -> bool {
        self.way.has_arrived(number)
    }

    fn is_blank(&mut self) -> bool {
        let blank = self.way.changes_back();
        if blank {
            self.surfaces.clear();
        }
        blank
    }

    fn pointer(&mut self, pointer: Pointer) {
        self.pointer.send_replace(pointer);
    }

    fn picture(&mut self, monitor: usize, (width, height): (u16, u16), areas: &[Area], h264: &[u8]) -> Option<u32> {
        let (surface, now) = (self.surface(monitor, (width, height))?.id, self.now());
        let mut regions: Vec<_> = areas
            .iter()
            .map(rectangle)
            .filter(|area| area.left < area.right && area.right <= width && area.top < area.bottom && area.bottom <= height)
            .map(|area| Avc420Region::new(area.left, area.top, area.right, area.bottom, 22, 100))
            .collect();
        if regions.len() != areas.len() || regions.is_empty() {
            regions = vec![Avc420Region::full_frame(width, height, 22)];
        }
        self.with(|server| {
            server
                .try_send_avc420_frame(surface, h264, &regions, now)
                .inspect_err(|error| warn!(?error, "can't send a picture"))
                .ok()
        })
        .inspect(|number| self.way.sent(*number))
    }

    fn sharp(&mut self, monitor: usize, size: (u16, u16), areas: &[(Area, u32)], bytes: &[u8]) -> Option<u32> {
        let (surface, now) = (self.surface(monitor, size)?.id, self.now());
        let (mut tiles, mut rest, mut next) = (Vec::new(), bytes, self.sharp);
        for (area, length) in areas {
            let (tile, after) = rest.split_at_checked(*length as usize)?;
            // The first byte would say that the client keeps something, or shows what it has kept.
            let [0, _, content @ ..] = tile else { return None };
            let bitmap_data = [&[0, next], content].concat();
            tiles.push(MixedTilePayload::ClearCodec { destination: rectangle(area), bitmap_data });
            next = next.wrapping_add(1);
            rest = after;
        }
        let packed = |messages: Vec<DvcMessage>| pack(&messages).map_or(messages, |packed| vec![packed]);
        let number = self.with_messages(|server| server.send_mixed_frame(surface, tiles, now), packed)?;
        self.sharp = next;
        self.way.sent(number);
        Some(number)
    }
}
