//! The client's side of the picture, through the RDP graphics pipeline (MS-RDPEGFX). Each page and each desktop gets a
//! surface of its own after a reset of the graphics, so that nothing of the last one can stay on the client's screen.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use ironrdp_dvc::encode_dvc_messages;
use ironrdp_egfx::pdu::{Avc420Region, CapabilitiesAdvertisePdu, CapabilitySet};
use ironrdp_egfx::server::{GraphicsPipelineHandler, GraphicsPipelineServer};
use ironrdp_pdu::geometry::ExclusiveRectangle;
use ironrdp_server::{
    EgfxServerMessage, GfxContext, GfxDvcBridge, GfxServerFactory, GfxServerHandle, ServerEvent, ServerEventSender,
};
use ironrdp_svc::ChannelFlags;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

use crate::page;
use crate::stage::Client;
use crate::Event;

/// What a client says as its queue depth if it won't confirm more pictures.
const NO_MORE_CONFIRMATIONS: u32 = 0xFFFF_FFFF;

/// Makes the graphics channel of each connection.
pub struct Factory {
    pub events: UnboundedSender<Event>,
    /// The size that the client asked for.
    pub size: Arc<Mutex<(u16, u16)>>,
    pub to_client: Arc<Mutex<Option<UnboundedSender<ServerEvent>>>>,
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        *self.to_client.lock().unwrap_or_else(PoisonError::into_inner) = Some(sender);
    }
}

impl GfxServerFactory for Factory {
    fn build_gfx_handler(&self, _ctx: GfxContext) -> Box<dyn GraphicsPipelineHandler> {
        Box::new(Handler { events: self.events.clone(), graphics: None })
    }

    fn build_server_with_handle(&self, _ctx: GfxContext) -> Option<(GfxDvcBridge, GfxServerHandle)> {
        let graphics = Arc::new(Mutex::new(None));
        let handler = Handler { events: self.events.clone(), graphics: Some(Arc::clone(&graphics)) };
        let server = Arc::new(Mutex::new(GraphicsPipelineServer::new(Box::new(handler))));
        *graphics.lock().unwrap_or_else(PoisonError::into_inner) = Some(Graphics {
            // Weak, because the handler is a part of the server.
            server: Arc::downgrade(&server),
            to_client: Arc::clone(&self.to_client),
            client_size: Arc::clone(&self.size),
            size: (0, 0),
            surface: None,
            started: Instant::now(),
        });
        Some((GfxDvcBridge::new(Arc::clone(&server)), server))
    }
}

struct Handler {
    events: UnboundedSender<Event>,
    /// Until the client is ready.
    graphics: Option<Arc<Mutex<Option<Graphics>>>>,
}

impl GraphicsPipelineHandler for Handler {
    fn capabilities_advertise(&mut self, _pdu: &CapabilitiesAdvertisePdu) {}

    /// Runs inside the server's lock, so the rest happens elsewhere.
    fn on_ready(&mut self, negotiated: &CapabilitySet) {
        info!(?negotiated, "the client's graphics are ready");
        let graphics = self.graphics.as_ref().and_then(|g| g.lock().unwrap_or_else(PoisonError::into_inner).clone());
        if let Some(graphics) = graphics {
            let _ = self.events.send(Event::Ready(graphics));
        }
    }

    fn on_frame_ack(&mut self, frame_id: u32, queue_depth: u32, _total_frames_decoded: u32) {
        let _ = self.events.send(Event::Seen { number: frame_id, silent: queue_depth == NO_MORE_CONFIRMATIONS });
    }

    /// An H.264 picture that is left out breaks all that follow; [`link::IN_FLIGHT`] limits them before they are made.
    fn max_frames_in_flight(&self) -> u32 {
        u32::MAX
    }
}

#[derive(Clone)]
pub struct Graphics {
    server: std::sync::Weak<Mutex<GraphicsPipelineServer>>,
    to_client: Arc<Mutex<Option<UnboundedSender<ServerEvent>>>>,
    client_size: Arc<Mutex<(u16, u16)>>,
    size: (u16, u16),
    surface: Option<u16>,
    started: Instant,
}

impl Graphics {
    pub fn client_size(&self) -> (u16, u16) {
        *self.client_size.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> u32 {
        // It may wrap: it is a time of day for the client.
        (self.started.elapsed().as_millis() % 86_400_000) as u32
    }

    /// Runs `change`, and sends what it leads to.
    fn with<T>(&self, change: impl FnOnce(&mut GraphicsPipelineServer) -> Option<T>) -> Option<T> {
        let server = self.server.upgrade()?;
        let mut server = server.lock().unwrap_or_else(PoisonError::into_inner);
        let result = change(&mut server);
        let channel = server.channel_id()?;
        let messages = server.drain_output();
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

    /// A new, empty screen of this size.
    fn start(&mut self, (width, height): (u16, u16)) {
        self.size = (width, height);
        self.surface = self.with(|server| {
            server.resize(width, height);
            let id = server.create_surface(width, height)?;
            server.map_surface_to_output(id, 0, 0);
            Some(id)
        });
    }

    /// Pixels as [`page::draw`] makes them, somewhere on the screen.
    fn put(&self, at: page::Rect, pixels: &[u8]) -> bool {
        let (Some(surface), now) = (self.surface, self.now()) else { return false };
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
        .is_some()
    }
}

impl Client for Graphics {
    fn page(&mut self, message: &str) {
        let size = self.client_size();
        let (card, _) = page::layout(size);
        self.start(size);
        let sent = self.put(card, &page::draw(size, message));
        info!(?size, sent, "the client shows a page");
    }

    fn mark(&self, x: u16, y: u16) {
        const SIDE: usize = 12;
        let place = |at: u16, whole: u16| usize::from(at).min(usize::from(whole).saturating_sub(SIDE));
        let at = page::Rect { x: place(x, self.size.0), y: place(y, self.size.1), w: SIDE, h: SIDE };
        self.put(at, &[0, 0, 255, 255].repeat(SIDE * SIDE));
    }

    fn resized(&mut self, size: (u16, u16)) {
        *self.client_size.lock().unwrap_or_else(PoisonError::into_inner) = size;
    }

    fn is_button(&self, x: u16, y: u16) -> bool {
        page::layout(self.client_size()).1.contains(x, y)
    }

    fn desktop(&mut self, width: u16, height: u16) {
        self.start((width, height));
    }

    fn picture(&mut self, h264: &[u8]) -> Option<u32> {
        let ((width, height), surface, now) = (self.size, self.surface?, self.now());
        self.with(|server| {
            server
                .try_send_avc420_frame(surface, h264, &[Avc420Region::full_frame(width, height, 22)], now)
                .inspect_err(|error| warn!(?error, "can't send a picture"))
                .ok()
        })
    }
}
