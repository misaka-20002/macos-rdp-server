//! The client's side of the picture, through the RDP graphics pipeline (MS-RDPEGFX). Each page and each desktop gets a
//! surface of its own after a reset of the graphics, so that nothing of the last one can stay on the client's screen.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use ironrdp_dvc::encode_dvc_messages;
use ironrdp_egfx::pdu::{Avc420Region, CapabilitiesAdvertisePdu, CapabilitySet};
use ironrdp_egfx::server::{GraphicsPipelineHandler, GraphicsPipelineServer};
use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
use ironrdp_pdu::geometry::ExclusiveRectangle;
use ironrdp_server::{
    EgfxServerMessage, GfxContext, GfxDvcBridge, GfxServerFactory, GfxServerHandle, ServerEvent, ServerEventSender,
};
use ironrdp_svc::ChannelFlags;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::hub::FromClient;
use crate::page::{self, Words};
use crate::pointer::Pointer;
use crate::stage::Client;
use crate::ToHub;

/// What a client says as its queue depth if it won't confirm more pictures.
const NO_MORE_CONFIRMATIONS: u32 = 0xFFFF_FFFF;

/// Makes the graphics channel of each connection.
pub struct Factory {
    pub events: ToHub,
    /// The size that the client asked for.
    pub size: Arc<Mutex<(u16, u16)>>,
    pub to_client: Arc<Mutex<Option<UnboundedSender<ServerEvent>>>>,
    pub pointer: Arc<watch::Sender<Pointer>>,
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
            pointer: Arc::clone(&self.pointer),
            size: (0, 0),
            surface: None,
            on_page: false,
            started: Instant::now(),
        });
        Some((GfxDvcBridge::new(Arc::clone(&server)), server))
    }
}

struct Handler {
    events: ToHub,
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
            self.events.send(FromClient::Ready(graphics));
        }
    }

    fn on_frame_ack(&mut self, frame_id: u32, queue_depth: u32, _total_frames_decoded: u32) {
        self.events.send(FromClient::Seen { number: frame_id, silent: queue_depth == NO_MORE_CONFIRMATIONS });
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
    pointer: Arc<watch::Sender<Pointer>>,
    size: (u16, u16),
    surface: Option<u16>,
    /// What the surface was made for.
    on_page: bool,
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
            // Some clients (FreeRDP) refuse a screen without monitors.
            server.resize_with_monitors(width, height, vec![Monitor {
                left: 0,
                top: 0,
                right: i32::from(width) - 1,
                bottom: i32::from(height) - 1,
                flags: MonitorFlags::PRIMARY,
            }]);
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
    fn page(&mut self, size: (u16, u16), words: &Words, keyboard: u32) {
        // From one page to the next, only the card changes.
        if !self.on_page || self.size != size || self.surface.is_none() {
            self.start(size);
            self.on_page = true;
        }
        let (card, _) = page::layout(size, words.buttons.len());
        if !self.put(card, &page::draw(size, words, keyboard)) {
            warn!(?size, "the page wasn't sent");
        }
    }

    fn desktop(&mut self, width: u16, height: u16) {
        self.start((width, height));
        self.on_page = false;
    }

    fn pointer(&mut self, pointer: Pointer) {
        self.pointer.send_replace(pointer);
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
