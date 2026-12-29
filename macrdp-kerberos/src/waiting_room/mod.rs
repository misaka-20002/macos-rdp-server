//! A small Remote Desktop session of the front door itself, for a client that can't have a desktop yet: it shows a
//! page with a message and buttons, and tells the front door which one was chosen.
//!
//! A session can't move to another server. When the desktop is ready, the front door closes the connection, and the
//! client connects again by itself, as it does after a network failure. mstsc takes about 10 seconds for that. With
//! [`Room::redirect`], it is told to connect again, as by a Remote Desktop Connection Broker.

use std::num::{NonZeroU16, NonZeroUsize};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ironrdp_pdu::rdp::server_error_info::{ErrorInfo, ProtocolIndependentCode};
use ironrdp_pdu::rdp::server_redirection::ServerRedirectionPdu;
use ironrdp_server::{
    BitmapUpdate, ConnectionHandler, ConnectionInfo, DesktopSize, DisplayContext, DisplayUpdate,
    ErrorInfoDisconnectHandle, KeyboardEvent, MouseButton, MouseEvent, PixelFormat, RdpServer, RdpServerDisplay,
    RdpServerDisplayUpdates, RdpServerInputHandler, ServerAutoReconnect, ServerRedirectionHandle, ServerResult,
    TransportTls,
};
use tokio::io::DuplexStream;
use tokio::sync::{mpsc, watch, Notify};
use tokio_rustls::TlsAcceptor;
use tracing::debug;

mod text;

/// The same in the two languages of the app.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    pub zh: String,
    pub en: String,
}

pub fn l(zh: impl Into<String>, en: impl Into<String>) -> Text {
    Text { zh: zh.into(), en: en.into() }
}

/// What the client shows. Return chooses the first button, Esc the last one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Page {
    pub title: Text,
    pub message: Text,
    pub buttons: Vec<Text>,
}

/// What the display and the input handler know about the client and the page.
struct Shared {
    /// The client's keyboard layout, which decides the language.
    keyboard: AtomicU32,
    size: Mutex<(usize, usize)>,
    page: watch::Receiver<Page>,
    /// The client has a session.
    there: Arc<Notify>,
    /// The client can be redirected.
    follows: Arc<AtomicBool>,
}

pub struct Room {
    page: watch::Sender<Page>,
    chosen: mpsc::UnboundedReceiver<usize>,
    disconnect: Option<ErrorInfoDisconnectHandle>,
    redirect: Option<ServerRedirectionHandle>,
    there: Arc<Notify>,
    follows: Arc<AtomicBool>,
}

/// Where a redirected client goes: without an address, it connects to the same server again. It then sends back the
/// load-balancing information, which nothing reads.
fn back_here() -> ServerRedirectionPdu {
    ServerRedirectionPdu {
        // 127.0.0.1, port 3389
        load_balance_info: Some(b"Cookie: msts=16777343.15629.0000\r\n".to_vec()),
        ..ServerRedirectionPdu::default()
    }
}

impl Room {
    /// A room without a client: what it shows, and what chooses a button.
    #[cfg(test)]
    pub fn for_test() -> (Self, watch::Receiver<Page>, mpsc::UnboundedSender<usize>) {
        let (page, shown) = watch::channel(Page::default());
        let (choose, chosen) = mpsc::unbounded_channel();
        let room =
            Self { page, chosen, disconnect: None, redirect: None, there: Arc::default(), follows: Arc::default() };
        (room, shown, choose)
    }

    pub fn show(&mut self, page: Page) {
        while self.chosen.try_recv().is_ok() {}
        self.page.send_if_modified(|shown| {
            let new = *shown != page;
            *shown = page;
            new
        });
    }

    /// The button that is chosen next. Pending for ever once the client is gone. Cancel safe.
    pub async fn chosen(&mut self) -> usize {
        match self.chosen.recv().await {
            Some(button) => button,
            None => std::future::pending().await,
        }
    }

    /// Ends the session for good: the client doesn't connect again by itself.
    pub fn close(&self) {
        self.end(ProtocolIndependentCode::RpcInitiatedDisconnect);
    }

    /// Tells the client to connect again now. False if it doesn't follow that.
    pub fn redirect(&self) -> bool {
        self.follows.load(Ordering::Relaxed)
            && self.redirect.as_ref().is_some_and(|handle| handle.redirect(back_here()).is_ok())
    }

    /// The same as [`Self::close`], as soon as the client is there: a session can't end before. It says that this person may not log on
    /// remotely.
    pub async fn refuse(&self) {
        self.there.notified().await;
        self.end(ProtocolIndependentCode::ServerInsufficientPrivileges);
    }

    fn end(&self, reason: ProtocolIndependentCode) {
        if let Some(handle) = &self.disconnect {
            let _ = handle.disconnect(ErrorInfo::ProtocolIndependentCode(reason));
        }
    }
}

/// Serves the client at the other end of `stream`, which has logged on. The future ends with the session.
pub fn open(
    tls: TlsAcceptor,
    public_key: Vec<u8>,
    stream: DuplexStream,
) -> (Room, impl std::future::Future<Output = ServerResult<()>>) {
    let (page_tx, page) = watch::channel(Page::default());
    let (chosen_tx, chosen) = mpsc::unbounded_channel();
    let there = Arc::new(Notify::new());
    let follows = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(Shared {
        there: Arc::clone(&there),
        follows: Arc::clone(&follows),
        keyboard: AtomicU32::new(0),
        size: Mutex::new((1024, 768)),
        page,
    });
    // Clients connect again after a lost connection only with a cookie. No server checks it: they have to log on.
    let mut random_bits = [0; 16];
    let cookie = getrandom::getrandom(&mut random_bits)
        .is_ok()
        .then(|| ServerAutoReconnect { logon_id: std::process::id(), random_bits });
    let mut server = RdpServer::builder()
        .with_addr(([127, 0, 0, 1], 0))
        .with_hybrid(tls, public_key)
        .with_input_handler(Input { shared: Arc::clone(&shared), chosen: chosen_tx, held: None })
        .with_display_handler(Display(Arc::clone(&shared)))
        .with_bitmap_codecs(crate::bitmap_codecs())
        .with_connection_handler(Some(Box::new(Language(shared))))
        .with_honor_client_desktop_size(Some(DesktopSize { width: 4096, height: 2304 }))
        .with_auto_reconnect_cookie(cookie)
        .build();
    server.set_credentials(None);
    let room = Room {
        page: page_tx,
        chosen,
        disconnect: Some(server.error_info_disconnect_handle()),
        redirect: Some(server.server_redirection_handle()),
        there,
        follows,
    };
    (room, async move { server.run_connection_with(stream, TransportTls::Authenticated).await })
}

struct Language(Arc<Shared>);

impl ConnectionHandler for Language {
    fn on_connection_info(&mut self, info: &ConnectionInfo) {
        self.0.keyboard.store(info.keyboard_layout, Ordering::Relaxed);
        self.0.follows.store(info.supports_redirection, Ordering::Relaxed);
        self.0.there.notify_one();
    }
}

impl Shared {
    fn read<'a>(&self, text: &'a Text) -> &'a str {
        /// The primary language of every Chinese layout.
        const CHINESE: u32 = 0x04;
        match self.keyboard.load(Ordering::Relaxed) & 0x3FF {
            CHINESE => &text.zh,
            _ => &text.en,
        }
    }

    fn size(&self) -> (usize, usize) {
        *self.size.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    fn contains(&self, x: usize, y: usize) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }
}

/// Where things are on a screen of `width` and `height`.
struct Layout {
    scale: usize,
    card: Rect,
    buttons: Vec<Rect>,
}

impl Layout {
    fn new((width, height): (usize, usize), buttons: usize) -> Self {
        let scale = if width >= 2560 && height >= 1400 { 2 } else { 1 };
        let (w, h) = ((560 * scale).min(width), (280 * scale).min(height));
        let card = Rect { x: (width - w) / 2, y: (height - h) / 2, w, h };
        // The first one is on the right, as the default button of a Mac dialog.
        let (bw, bh, gap) = (150 * scale, 34 * scale, 12 * scale);
        let buttons = (0..buttons)
            .map(|i| Rect {
                x: (card.x + w).saturating_sub(32 * scale + (i + 1) * bw + i * gap),
                y: (card.y + h).saturating_sub(28 * scale + bh),
                w: bw,
                h: bh,
            })
            .collect();
        Self { scale, card, buttons }
    }
}

/// Pixels of 4 bytes: blue, green, red, unused.
struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize, color: [u8; 3]) -> Self {
        let [r, g, b] = color;
        Self { width, height, pixels: [b, g, r, 255].repeat(width * height) }
    }

    fn fill(&mut self, rect: Rect, color: [u8; 3]) {
        let [r, g, b] = color;
        let (from, to) = (rect.x.min(self.width), (rect.x + rect.w).min(self.width));
        for y in rect.y..(rect.y + rect.h).min(self.height) {
            let row = y * self.width * 4;
            for pixel in self.pixels[row + from * 4..row + to * 4].chunks_exact_mut(4) {
                pixel.copy_from_slice(&[b, g, r, 255]);
            }
        }
    }

    fn update(self, x: usize, y: usize) -> Option<DisplayUpdate> {
        Some(DisplayUpdate::Bitmap(BitmapUpdate {
            x: x.try_into().ok()?,
            y: y.try_into().ok()?,
            width: NonZeroU16::new(self.width.try_into().ok()?)?,
            height: NonZeroU16::new(self.height.try_into().ok()?)?,
            format: PixelFormat::BgrX32,
            stride: NonZeroUsize::new(self.width * 4)?,
            data: self.pixels.into(),
        }))
    }
}

const BACKGROUND: [u8; 3] = [32, 42, 58];
const CARD: [u8; 3] = [250, 250, 252];
const INK: [u8; 3] = [28, 28, 30];
const DEFAULT_BUTTON: [u8; 3] = [0, 103, 192];
const OTHER_BUTTON: [u8; 3] = [214, 216, 222];

/// The card with `page` on it.
fn draw(shared: &Shared, page: &Page, layout: &Layout) -> Canvas {
    let (card, s) = (layout.card, layout.scale);
    let mut canvas = Canvas::new(card.w, card.h, CARD);
    let size = s as f64;
    let left = 32 * s;
    let width = card.w.saturating_sub(2 * left);
    let title = Rect { x: left, y: 28 * s, w: width, h: 56 * s };
    text::draw(&mut canvas, title, shared.read(&page.title), 20.0 * size, true, INK, false);
    let message = Rect { x: left, y: 90 * s, w: width, h: 118 * s };
    text::draw(&mut canvas, message, shared.read(&page.message), 14.0 * size, false, INK, false);
    for (i, (button, at)) in page.buttons.iter().zip(&layout.buttons).enumerate() {
        let at = Rect { x: at.x.saturating_sub(card.x), y: at.y.saturating_sub(card.y), ..*at };
        let (color, ink) = if i == 0 { (DEFAULT_BUTTON, CARD) } else { (OTHER_BUTTON, INK) };
        canvas.fill(at, color);
        text::draw(&mut canvas, at, shared.read(button), 14.0 * size, false, ink, true);
    }
    canvas
}

struct Display(Arc<Shared>);

#[async_trait::async_trait]
impl RdpServerDisplay for Display {
    async fn size(&mut self) -> DesktopSize {
        let (width, height) = self.0.size();
        DesktopSize {
            width: width.try_into().unwrap_or(u16::MAX),
            height: height.try_into().unwrap_or(u16::MAX),
        }
    }

    async fn request_initial_size(&mut self, client_size: DesktopSize) -> DesktopSize {
        *self.0.size.lock().unwrap_or_else(PoisonError::into_inner) =
            (client_size.width.into(), client_size.height.into());
        client_size
    }

    async fn updates(&mut self, _ctx: DisplayContext) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        let page = self.0.page.clone();
        Ok(Box::new(Updates { shared: Arc::clone(&self.0), page, next: Next::Background }))
    }

    /// The page keeps its size.
    async fn offers_display_control(&mut self) -> bool {
        false
    }
}

enum Next {
    Background,
    Pointer,
    Card,
    Change,
}

struct Updates {
    shared: Arc<Shared>,
    page: watch::Receiver<Page>,
    next: Next,
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    // Cancel safe: it waits only for `changed`, which is, before it changes anything.
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        match self.next {
            Next::Background => {
                self.next = Next::Pointer;
                let (width, height) = self.shared.size();
                return Ok(Canvas::new(width, height, BACKGROUND).update(0, 0));
            }
            Next::Pointer => {
                self.next = Next::Card;
                return Ok(Some(DisplayUpdate::DefaultPointer));
            }
            Next::Card => self.next = Next::Change,
            Next::Change => {
                if self.page.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }
        let page = self.page.borrow_and_update().clone();
        let layout = Layout::new(self.shared.size(), page.buttons.len());
        Ok(draw(&self.shared, &page, &layout).update(layout.card.x, layout.card.y))
    }
}

struct Input {
    shared: Arc<Shared>,
    chosen: mpsc::UnboundedSender<usize>,
    /// The key that is down. It repeats, and must not choose on the next page too.
    held: Option<u8>,
}

impl Input {
    fn choose(&self, button: impl FnOnce(usize) -> Option<usize>) {
        let count = self.shared.page.borrow().buttons.len();
        if let Some(button) = button(count).filter(|button| *button < count) {
            debug!(button, "waiting room: chosen");
            let _ = self.chosen.send(button);
        }
    }
}

impl RdpServerInputHandler for Input {
    fn keyboard(&mut self, event: KeyboardEvent) {
        const ESCAPE: u8 = 0x01;
        const RETURN: u8 = 0x1C;
        match event {
            KeyboardEvent::Pressed { code, .. } if self.held.replace(code) == Some(code) => {}
            KeyboardEvent::Released { .. } => self.held = None,
            KeyboardEvent::Pressed { code: RETURN, .. } => self.choose(|_| Some(0)),
            KeyboardEvent::Pressed { code: ESCAPE, extended: false } => self.choose(|count| count.checked_sub(1)),
            _ => {}
        }
    }

    fn mouse(&mut self, event: MouseEvent) {
        if let MouseEvent::Button { x, y, button: MouseButton::Left, pressed: true } = event {
            let size = self.shared.size();
            self.choose(|count| {
                let at = |button: &Rect| button.contains(x.into(), y.into());
                Layout::new(size, count).buttons.iter().position(at)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared(buttons: usize) -> (watch::Sender<Page>, Arc<Shared>) {
        let (tx, page) = watch::channel(Page { buttons: vec![l("是", "Yes"); buttons], ..Page::default() });
        (tx, Arc::new(Shared { keyboard: AtomicU32::new(0x0804), size: Mutex::new((1024, 768)), page, there: Arc::default(), follows: Arc::default() }))
    }

    #[test]
    fn keys_and_clicks_choose_a_button() {
        let (_tx, shared) = shared(2);
        let (chosen_tx, mut chosen) = mpsc::unbounded_channel();
        let mut input = Input { shared: Arc::clone(&shared), chosen: chosen_tx, held: None };
        input.keyboard(KeyboardEvent::Pressed { code: 0x1C, extended: false });
        input.keyboard(KeyboardEvent::Pressed { code: 0x1C, extended: false });
        input.keyboard(KeyboardEvent::Released { code: 0x1C, extended: false });
        input.keyboard(KeyboardEvent::Pressed { code: 0x01, extended: false });
        let click = |x: usize, y: usize| MouseEvent::Button {
            x: x as u16,
            y: y as u16,
            button: MouseButton::Left,
            pressed: true,
        };
        for button in Layout::new((1024, 768), 2).buttons {
            input.mouse(click(button.x + 1, button.y + 1));
        }
        input.mouse(click(5, 5));
        drop(input);
        let mut all = Vec::new();
        while let Ok(button) = chosen.try_recv() {
            all.push(button);
        }
        assert_eq!(all, [0, 1, 0, 1]);
    }

    /// The client must send back what it got, and the server that it connects to must accept that.
    #[test]
    fn a_redirection_names_no_server_and_a_routing_token_that_is_valid() {
        let redirection = back_here();
        assert_eq!((&redirection.target_net_address, &redirection.target_fqdn), (&None, &None));
        let mut request = vec![3, 0, 0, 0, 0, 0xE0, 0, 0, 0, 0, 0];
        request.extend(redirection.load_balance_info.unwrap());
        request.extend([1, 0, 8, 0, 3, 0, 0, 0]);
        request[3] = request.len() as u8;
        request[4] = request[3] - 5;
        let request: ironrdp_pdu::x224::X224<ironrdp_pdu::nego::ConnectionRequest> =
            ironrdp_core::decode(&request).unwrap();
        assert!(request.0.protocol.contains(ironrdp_pdu::nego::SecurityProtocol::HYBRID));
    }

    #[test]
    fn a_page_without_buttons_has_nothing_to_choose() {
        let (_tx, shared) = shared(0);
        let (chosen_tx, mut chosen) = mpsc::unbounded_channel();
        let mut input = Input { shared, chosen: chosen_tx, held: None };
        input.keyboard(KeyboardEvent::Pressed { code: 0x1C, extended: false });
        input.keyboard(KeyboardEvent::Pressed { code: 0x01, extended: false });
        assert!(chosen.try_recv().is_err());
    }

    #[test]
    fn everything_fits_on_any_screen() {
        for size in [(200, 200), (640, 480), (1024, 768), (1920, 1080), (4096, 2304), (2304, 4096)] {
            let (_tx, shared) = shared(2);
            let layout = Layout::new(size, 2);
            assert!(layout.card.x + layout.card.w <= size.0 && layout.card.y + layout.card.h <= size.1, "{size:?}");
            let page = shared.page.borrow().clone();
            let card = draw(&shared, &page, &layout);
            assert_eq!(card.pixels.len(), layout.card.w * layout.card.h * 4);
        }
    }

    #[test]
    fn the_client_s_keyboard_decides_the_language() {
        let (_tx, shared) = shared(1);
        let text = l("是", "Yes");
        assert_eq!(shared.read(&text), "是");
        shared.keyboard.store(0x0409, Ordering::Relaxed);
        assert_eq!(shared.read(&text), "Yes");
    }

    #[tokio::test]
    async fn a_new_page_is_drawn_and_an_equal_one_is_not() {
        let (tx, shared) = shared(1);
        let mut updates = Updates { page: shared.page.clone(), shared, next: Next::Background };
        for _ in 0..3 {
            updates.next_update().await.unwrap().unwrap();
        }
        let idle = tokio::time::timeout(std::time::Duration::from_millis(50), updates.next_update()).await;
        assert!(idle.is_err());
        tx.send_modify(|page| page.title = l("一", "one"));
        assert!(matches!(updates.next_update().await.unwrap(), Some(DisplayUpdate::Bitmap(_))));
    }
}
