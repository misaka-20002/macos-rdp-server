//! `--progressive`: the picture for clients that take the graphics pipeline but can't decode H.264, such as Windows App
//! on some phones. A Windows host sends them RemoteFX Progressive, and so does this; without it they get plain bitmaps.
//!
//! The screen is cut into tiles of 64 x 64 pixels, and only the ones that changed are sent. A large change goes out
//! coarse first and sharp once the screen is quiet, a small one (typing) sharp at once. Both are complete tiles: the
//! smaller "upgrade" passes of the codec aren't used. No more than [`MAX_IN_FLIGHT`] frames wait for the client, and
//! what changes meanwhile is sent once, as it looks then.
//!
//! A thread per connection encodes and sends ([`Progressive`]). `crate::h264` hands it the captured frames.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context as _, Result};
use ironrdp_dvc::DvcMessage;
use ironrdp_egfx::pdu::PixelFormat;
use ironrdp_graphics::progressive::{encode_first_pass, rgba_to_ycbcr, COEFFICIENTS_PER_COMPONENT};
use ironrdp_pdu::codecs::rfx::progressive::{
    encode_progressive_stream, ComponentCodecQuant, ProgressiveBlock, ProgressiveContextPdu, ProgressiveFrameBeginPdu,
    ProgressiveFrameEndPdu, ProgressiveRegion, ProgressiveSyncPdu, ProgressiveTile, TileSimple,
    FLAG_DWT_REDUCE_EXTRAPOLATE,
};
use ironrdp_pdu::codecs::rfx::RfxRectangle;
use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
use ironrdp_server::GfxServerHandle;
use tracing::{debug, info, warn};

const TILE: usize = 64;
/// Up to this many changed tiles are sent sharp at once.
const FEW: usize = 12;
/// The most tiles in one frame: all of a 1080p screen, coarse.
const COARSE_BATCH: usize = 512;
const SHARP_BATCH: usize = 96;
/// How long nothing has to change before the coarse tiles are sent again.
const QUIET: Duration = Duration::from_millis(150);
/// How many frames the client may have left to acknowledge.
const MAX_IN_FLIGHT: u32 = 2;
/// After this long without an acknowledgement the next frame goes out anyway.
const ACK_TIMEOUT: Duration = Duration::from_secs(1);
/// How often to look for an acknowledgement.
const POLL: Duration = Duration::from_millis(4);
/// The shortest time between two frames.
const FRAME_TIME: Duration = Duration::from_millis(33);
/// Room for the worst case of one component; ordinary ones take a tenth of it.
const COMPONENT_BYTES: usize = COEFFICIENTS_PER_COMPONENT * 4;

/// 6 keeps a step of one brightness level, and each step above it halves the precision.
const SHARP: ComponentCodecQuant = quant(6, 6, 6, 6, 6, 6, 6);
const COARSE: ComponentCodecQuant = quant(6, 6, 7, 7, 8, 8, 9);

const fn quant(ll3: u8, l3: u8, hh3: u8, l2: u8, hh2: u8, l1: u8, hh1: u8) -> ComponentCodecQuant {
    ComponentCodecQuant { ll3, hl3: l3, lh3: l3, hh3, hl2: l2, lh2: l2, hh2, hl1: l1, lh1: l1, hh1 }
}

const FRACTION: u8 = 5;

/// `quant` for values with a [`FRACTION`].
fn finer(quant: &ComponentCodecQuant) -> ComponentCodecQuant {
    let ComponentCodecQuant { ll3, hl3, lh3, hh3, hl2, lh2, hh2, hl1, lh1, hh1 } = quant.clone();
    let [ll3, hl3, lh3, hh3, hl2, lh2, hh2, hl1, lh1, hh1] =
        [ll3, hl3, lh3, hh3, hl2, lh2, hh2, hl1, lh1, hh1].map(|band| band + FRACTION);
    ComponentCodecQuant { ll3, hl3, lh3, hh3, hl2, lh2, hh2, hl1, lh1, hh1 }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Shown {
    /// Not as it is now.
    Old,
    Coarse,
    Sharp,
}

/// What the screen shows, and what of it the client has.
struct Picture {
    width: usize,
    height: usize,
    /// The latest frame: BGRA without gaps.
    pixels: Vec<u8>,
    tiles: Vec<Shown>,
    frames: u32,
}

/// One encoded tile.
struct Tile {
    index: usize,
    components: [Vec<u8>; 3],
}

impl Picture {
    fn new(width: u16, height: u16, pixels: Vec<u8>) -> Self {
        let (width, height) = (usize::from(width), usize::from(height));
        let tiles = vec![Shown::Old; width.div_ceil(TILE) * height.div_ceil(TILE)];
        Self { width, height, pixels, tiles, frames: 0 }
    }

    fn columns(&self) -> usize {
        self.width.div_ceil(TILE)
    }

    /// Left, top, width and height in pixels.
    fn area(&self, tile: usize) -> (usize, usize, usize, usize) {
        let (x, y) = (tile % self.columns() * TILE, tile / self.columns() * TILE);
        (x, y, TILE.min(self.width - x), TILE.min(self.height - y))
    }

    /// Takes a new frame of the same size and returns the old one's memory.
    fn update(&mut self, pixels: Vec<u8>) -> Vec<u8> {
        for tile in 0..self.tiles.len() {
            let (x, y, width, height) = self.area(tile);
            let changed = (y..y + height).any(|row| {
                let start = (row * self.width + x) * 4;
                self.pixels[start..start + width * 4] != pixels[start..start + width * 4]
            });
            if changed {
                self.tiles[tile] = Shown::Old;
            }
        }
        std::mem::replace(&mut self.pixels, pixels)
    }

    fn has(&self, shown: Shown) -> bool {
        self.tiles.contains(&shown)
    }

    /// The next frame for the client: what changed, or if `quiet` what it only has coarse.
    fn next(&mut self, quiet: bool) -> Result<Option<Vec<u8>>> {
        let shown = &self.tiles;
        let all = |state| (0..shown.len()).filter(|&tile| shown[tile] == state).collect();
        let mut tiles: Vec<usize> = all(Shown::Old);
        let sharp = tiles.len() <= FEW;
        if tiles.is_empty() && quiet {
            tiles = all(Shown::Coarse);
        }
        if tiles.is_empty() {
            return Ok(None);
        }
        tiles.truncate(if sharp { SHARP_BATCH } else { COARSE_BATCH });
        let frame = self.encode(&tiles, if sharp { &SHARP } else { &COARSE })?;
        for tile in tiles {
            self.tiles[tile] = if sharp { Shown::Sharp } else { Shown::Coarse };
        }
        self.frames = self.frames.wrapping_add(1);
        Ok(Some(frame))
    }

    fn encode(&self, tiles: &[usize], quant: &ComponentCodecQuant) -> Result<Vec<u8>> {
        // Leaves the other half of the Mac to the programs on it.
        let threads = (std::thread::available_parallelism().map_or(1, usize::from) / 2).clamp(1, 6);
        let share = tiles.len().div_ceil(threads).max(8);
        let encoded: Vec<Tile> = std::thread::scope(|scope| {
            let work: Vec<_> = tiles
                .chunks(share)
                .map(|tiles| scope.spawn(move || tiles.iter().map(|&tile| self.tile(tile, quant)).collect()))
                .collect();
            work.into_iter()
                .map(|work| work.join().unwrap_or_else(|_| Err(anyhow!("a tile encoder panicked"))))
                .collect::<Result<Vec<Vec<Tile>>>>()
        })?
        .into_iter()
        .flatten()
        .collect();

        let mut rects: Vec<RfxRectangle> = Vec::new();
        let mut blocks = Vec::with_capacity(encoded.len());
        for tile in &encoded {
            let (x, y, width, height) = self.area(tile.index);
            let rect = RfxRectangle {
                x: u16::try_from(x)?,
                y: u16::try_from(y)?,
                width: u16::try_from(width)?,
                height: u16::try_from(height)?,
            };
            match rects.last_mut() {
                // Next to the one before.
                Some(last) if last.y == rect.y && last.x + last.width == rect.x => last.width += rect.width,
                _ => rects.push(rect),
            }
            let [y_data, cb_data, cr_data] = &tile.components;
            blocks.push(ProgressiveTile::Simple(TileSimple {
                quant_idx_y: 0,
                quant_idx_cb: 0,
                quant_idx_cr: 0,
                x_idx: u16::try_from(x / TILE)?,
                y_idx: u16::try_from(y / TILE)?,
                flags: 0,
                y_data,
                cb_data,
                cr_data,
                tail_data: &[],
            }));
        }
        encode_progressive_stream(&[
            ProgressiveBlock::Sync(ProgressiveSyncPdu),
            ProgressiveBlock::Context(ProgressiveContextPdu { context_id: 0, tile_size: 64, flags: 0 }),
            ProgressiveBlock::FrameBegin(ProgressiveFrameBeginPdu { frame_index: self.frames, region_count: 1 }),
            ProgressiveBlock::Region(ProgressiveRegion {
                tile_size: 64,
                rects,
                quant_vals: vec![quant.clone()],
                quant_prog_vals: Vec::new(),
                flags: FLAG_DWT_REDUCE_EXTRAPOLATE,
                tiles: blocks,
            }),
            ProgressiveBlock::FrameEnd(ProgressiveFrameEndPdu),
        ])
        .map_err(|error| anyhow!("couldn't encode a progressive frame: {error}"))
    }

    fn tile(&self, index: usize, quant: &ComponentCodecQuant) -> Result<Tile> {
        let (x, y, width, height) = self.area(index);
        let mut rgba = [0u8; TILE * TILE * 4];
        for (row, line) in rgba.chunks_exact_mut(TILE * 4).enumerate() {
            // Outside of the screen the edge goes on, which takes the fewest bytes.
            let start = ((y + row.min(height - 1)) * self.width + x) * 4;
            let source = &self.pixels[start..start + width * 4];
            for (column, pixel) in line.chunks_exact_mut(4).enumerate() {
                let at = column.min(width - 1) * 4;
                pixel.copy_from_slice(&[source[at + 2], source[at + 1], source[at], 255]);
            }
        }
        let mut planes = [[0i16; COEFFICIENTS_PER_COMPONENT]; 3];
        let [luma, blue, red] = &mut planes;
        rgba_to_ycbcr(&rgba, luma, blue, red);
        // The transform rounds a lot, so it works on 1/32 levels, and quantization takes them out again.
        for value in planes.as_flattened_mut() {
            *value <<= FRACTION;
        }
        let quant = finer(quant);
        let mut components = [const { Vec::new() }; 3];
        let mut buffer = [0u8; COMPONENT_BYTES];
        for (plane, component) in planes.iter_mut().zip(&mut components) {
            let length = encode_first_pass(plane, &mut buffer, &quant, &ComponentCodecQuant::LOSSLESS, true)
                .map_err(|error| anyhow!("couldn't encode a tile: {error:?}"))?;
            *component = buffer[..length].to_vec();
        }
        Ok(Tile { index, components })
    }
}

/// A frame on its way to the thread.
struct Frame {
    width: u16,
    height: u16,
    pixels: Vec<u8>,
}

#[derive(Default)]
struct Inbox {
    frame: Option<Frame>,
    /// The client gets a new size, and the frame before is of no use.
    restart: bool,
    /// The client lost its surfaces, but the picture is the same.
    renew: bool,
    /// The client gets all of the frame, also what it should have.
    all: bool,
    stop: bool,
    /// Memory to use again.
    spare: Vec<u8>,
}

#[derive(Default)]
struct Shared {
    inbox: Mutex<Inbox>,
    news: Condvar,
}

impl Shared {
    fn inbox(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Sends messages on the graphics channel with this id.
pub type Send = Box<dyn Fn(u32, Vec<DvcMessage>) -> Result<()> + std::marker::Send>;

/// The picture of one connection. Its thread ends when this is dropped, or when sending fails.
pub struct Progressive {
    shared: Arc<Shared>,
}

impl Progressive {
    pub fn start(server: GfxServerHandle, send: Send) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        let thread = Worker { shared: Arc::clone(&shared), server, send, surface: None };
        std::thread::Builder::new()
            .name("progressive".into())
            .spawn(move || {
                if let Err(error) = thread.run() {
                    debug!(%error, "the progressive picture ends");
                }
            })
            .context("couldn't start the thread for the progressive picture")?;
        Ok(Self { shared })
    }

    /// Takes a captured frame (BGRA). The one before is dropped if nobody got to it. With `all` the client gets all of
    /// it again.
    pub fn offer(&self, bgra: &[u8], stride: usize, (width, height): (u16, u16), all: bool) {
        let row = usize::from(width) * 4;
        let rows = usize::from(height);
        if row == 0 || rows == 0 || stride < row || bgra.len() < stride * (rows - 1) + row {
            warn!(width, height, stride, bytes = bgra.len(), "a captured frame has the wrong size");
            return;
        }
        let mut inbox = self.shared.inbox();
        let mut pixels = match inbox.frame.take() {
            Some(frame) => frame.pixels,
            None => std::mem::take(&mut inbox.spare),
        };
        pixels.clear();
        pixels.reserve(row * rows);
        for line in bgra.chunks(stride).take(rows) {
            pixels.extend_from_slice(&line[..row]);
        }
        inbox.frame = Some(Frame { width, height, pixels });
        inbox.all |= all;
        self.shared.news.notify_one();
    }

    /// The client started its graphics anew and shows nothing.
    pub fn show_again(&self) {
        self.shared.inbox().renew = true;
        self.shared.news.notify_one();
    }

    /// The size changes: the next frame starts anew.
    pub fn restart(&self) {
        let mut inbox = self.shared.inbox();
        inbox.frame = None;
        inbox.restart = true;
        self.shared.news.notify_one();
    }
}

impl Drop for Progressive {
    fn drop(&mut self) {
        self.shared.inbox().stop = true;
        self.shared.news.notify_one();
    }
}

struct Worker {
    shared: Arc<Shared>,
    server: GfxServerHandle,
    send: Send,
    surface: Option<u16>,
}

impl Worker {
    fn run(mut self) -> Result<()> {
        let started = Instant::now();
        let mut picture: Option<Picture> = None;
        let mut changed = started;
        let mut sent: Option<Instant> = None;
        loop {
            // How long until there is something to do without a new frame.
            let wait = match &picture {
                Some(picture) if picture.has(Shown::Old) => Some(POLL),
                Some(picture) if picture.has(Shown::Coarse) => Some(QUIET.saturating_sub(changed.elapsed()).max(POLL)),
                _ => None,
            };
            let (frame, all) = {
                let mut inbox = self.shared.inbox();
                if inbox.frame.is_none() && !inbox.restart && !inbox.renew && !inbox.stop {
                    inbox = match wait {
                        Some(wait) => {
                            let waited = self.shared.news.wait_timeout(inbox, wait);
                            waited.unwrap_or_else(PoisonError::into_inner).0
                        }
                        None => self.shared.news.wait(inbox).unwrap_or_else(PoisonError::into_inner),
                    };
                }
                if inbox.stop {
                    return Ok(());
                }
                if std::mem::take(&mut inbox.restart) {
                    picture = None;
                    sent = None;
                }
                if std::mem::take(&mut inbox.renew) {
                    self.surface = None;
                }
                let frame = inbox.frame.take();
                (frame, std::mem::take(&mut inbox.all))
            };
            if let Some(frame) = frame {
                let size = (usize::from(frame.width), usize::from(frame.height));
                match &mut picture {
                    Some(picture) if (picture.width, picture.height) == size => {
                        self.shared.inbox().spare = picture.update(frame.pixels);
                        if picture.has(Shown::Old) {
                            changed = Instant::now();
                        }
                    }
                    _ => {
                        self.set_up(frame.width, frame.height)?;
                        picture = Some(Picture::new(frame.width, frame.height, frame.pixels));
                        changed = Instant::now();
                    }
                }
            }
            let Some(picture) = &mut picture else { continue };
            if self.surface.is_none() {
                self.set_up(u16::try_from(picture.width)?, u16::try_from(picture.height)?)?;
                picture.tiles.fill(Shown::Old);
            } else if all {
                picture.tiles.fill(Shown::Old);
            }
            let since = sent.map_or(Duration::MAX, |sent| sent.elapsed());
            if since < FRAME_TIME || (since < ACK_TIMEOUT && self.busy()) {
                // The wait above is short enough while tiles are left, but new frames would cut it shorter.
                std::thread::sleep(POLL);
                continue;
            }
            if let Some(data) = picture.next(changed.elapsed() >= QUIET)? {
                let time = u32::try_from(started.elapsed().as_millis() % u128::from(u32::MAX))?;
                if self.show(data, time)? {
                    sent = Some(Instant::now());
                } else {
                    // The client started over: set up again, unless the channel closed.
                    self.surface = None;
                    picture.tiles.fill(Shown::Old);
                    std::thread::sleep(FRAME_TIME);
                }
            }
        }
    }

    fn server(&self) -> MutexGuard<'_, ironrdp_egfx::server::GraphicsPipelineServer> {
        self.server.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn busy(&self) -> bool {
        self.server().frames_in_flight() >= MAX_IN_FLIGHT
    }

    fn set_up(&mut self, width: u16, height: u16) -> Result<()> {
        let mut server = self.server();
        if !server.is_ready() {
            return Err(anyhow!("the graphics channel is closed"));
        }
        // Names the monitor, as for H.264: without one some clients show nothing after connecting again.
        let monitor = Monitor {
            left: 0,
            top: 0,
            right: i32::from(width) - 1,
            bottom: i32::from(height) - 1,
            flags: MonitorFlags::PRIMARY,
        };
        server.set_output_dimensions(width, height);
        server.resize_with_monitors(width, height, vec![monitor]);
        let surface = server
            .create_surface_with_format(width, height, PixelFormat::XRgb)
            .context("couldn't create a surface")?;
        if !server.map_surface_to_output(surface, 0, 0) {
            return Err(anyhow!("couldn't show the surface"));
        }
        self.flush(&mut server)?;
        drop(server);
        self.surface = Some(surface);
        info!(surface, width, height, "sending a RemoteFX Progressive picture");
        Ok(())
    }

    /// False if the client no longer has the surface.
    fn show(&self, data: Vec<u8>, time: u32) -> Result<bool> {
        let mut server = self.server();
        let Some(surface) = self.surface.filter(|&surface| server.get_surface(surface).is_some()) else {
            return Ok(false);
        };
        // Everything is in one codec context, which lasts as long as the surface.
        if server.send_remotefx_progressive_frame(surface, 0, data, time).is_none() {
            return Ok(false);
        }
        self.flush(&mut server)?;
        Ok(true)
    }

    /// With the server locked, so that nothing else gets in between.
    fn flush(&self, server: &mut ironrdp_egfx::server::GraphicsPipelineServer) -> Result<()> {
        let channel = server.channel_id().context("the graphics channel has no id")?;
        (self.send)(channel, server.drain_output())
    }
}

#[cfg(test)]
mod tests {
    use ironrdp_core::encode_vec;
    use ironrdp_dvc::DvcProcessor as _;
    use ironrdp_egfx::client::{BitmapUpdate, GraphicsPipelineClient};
    use ironrdp_egfx::pdu::{CapabilitiesAdvertisePdu, CapabilitySet};
    use ironrdp_egfx::server::GraphicsPipelineServer;

    use super::*;

    const CHANNEL: u32 = 5;
    /// How far off the worst pixel of a sharp picture can be. Nearly all are off by 3 at most, and the worst here by 13,
    /// since the client in these tests rounds a lot. In a coarse picture it is 22 or more.
    const CLOSE: u8 = 16;

    /// Something like a desktop: a gradient with sharp dark lines, in BGRA with `gap` bytes after each row.
    fn screen(width: usize, height: usize, gap: usize, shift: usize) -> Vec<u8> {
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let text = (x + shift) % 9 == 0 && y % 16 < 10;
                let value = |part: usize| if text { 20 } else { u8::try_from(100 + part % 120).unwrap() };
                pixels.extend([value(x / 3), value(y / 3), value((x + y) / 5), 255]);
            }
            pixels.extend(std::iter::repeat_n(0xAA, gap));
        }
        pixels
    }

    struct Server;

    impl ironrdp_egfx::server::GraphicsPipelineHandler for Server {
        fn capabilities_advertise(&mut self, _pdu: &CapabilitiesAdvertisePdu) {}
        fn on_ready(&mut self, _negotiated: &CapabilitySet) {}
        fn max_frames_in_flight(&self) -> u32 {
            u32::MAX
        }
    }

    /// What the client shows, in RGBA.
    #[derive(Default)]
    struct Screen {
        width: usize,
        pixels: Vec<u8>,
        frames: usize,
    }

    #[derive(Clone, Default)]
    struct Client(Arc<Mutex<Screen>>);

    impl ironrdp_egfx::client::GraphicsPipelineHandler for Client {
        fn on_reset_graphics(&mut self, width: u32, height: u32) {
            let mut screen = self.0.lock().unwrap();
            screen.width = width as usize;
            screen.pixels = vec![0; (width * height * 4) as usize];
        }

        fn on_bitmap_updated(&mut self, update: &BitmapUpdate) {
            let mut screen = self.0.lock().unwrap();
            let row = usize::from(update.width) * 4;
            for (line, pixels) in update.data.chunks_exact(row).enumerate() {
                let to = &update.destination_rectangle;
                let start = ((usize::from(to.top) + line) * screen.width + usize::from(to.left)) * 4;
                screen.pixels[start..start + row].copy_from_slice(pixels);
            }
        }

        fn on_frame_complete(&mut self, _frame_id: u32) {
            self.0.lock().unwrap().frames += 1;
        }
    }

    /// The largest difference of a colour between the client's screen and a frame.
    fn error(shown: &Screen, bgra: &[u8]) -> u8 {
        if shown.pixels.len() != bgra.len() {
            return u8::MAX; // Not there yet.
        }
        let pairs = shown.pixels.chunks_exact(4).zip(bgra.chunks_exact(4));
        pairs.map(|(a, b)| (0..3).map(|i| a[i].abs_diff(b[2 - i])).max().unwrap()).max().unwrap()
    }

    /// A server and a client that shows what it sends, joined by channels.
    struct Session {
        progressive: Progressive,
        server: GfxServerHandle,
        client: GraphicsPipelineClient,
        screen: Arc<Mutex<Screen>>,
        from_server: std::sync::mpsc::Receiver<Vec<u8>>,
        acknowledge: bool,
    }

    impl Session {
        fn new() -> Self {
            let handler = Client::default();
            let screen = Arc::clone(&handler.0);
            let mut client = GraphicsPipelineClient::new(Box::new(handler), None);
            let mut server = GraphicsPipelineServer::new(Box::new(Server));
            server.start(CHANNEL).unwrap();
            for hello in client.start(CHANNEL).unwrap() {
                for answer in server.process(CHANNEL, &encode_vec(hello.as_ref()).unwrap()).unwrap() {
                    client.process(CHANNEL, &encode_vec(answer.as_ref()).unwrap()).unwrap();
                }
            }
            assert!(server.is_ready());
            let server = Arc::new(Mutex::new(server));
            let (to_client, from_server) = std::sync::mpsc::channel();
            let send = move |channel, messages: Vec<DvcMessage>| {
                assert_eq!(channel, CHANNEL);
                for message in messages {
                    to_client.send(encode_vec(message.as_ref()).unwrap())?;
                }
                Ok(())
            };
            let progressive = Progressive::start(Arc::clone(&server), Box::new(send)).unwrap();
            Self { progressive, server, client, screen, from_server, acknowledge: true }
        }

        /// Shows what comes until nothing does for `quiet`.
        fn run(&mut self, quiet: Duration) {
            while let Ok(message) = self.from_server.recv_timeout(quiet) {
                for answer in self.client.process(CHANNEL, &message).unwrap() {
                    if self.acknowledge {
                        let answer = encode_vec(answer.as_ref()).unwrap();
                        self.server.lock().unwrap().process(CHANNEL, &answer).unwrap();
                    }
                }
            }
        }
    }

    impl Session {
        /// Waits for the sharp picture, which takes a debug build a while.
        fn expect(&mut self, bgra: &[u8]) {
            let started = Instant::now();
            loop {
                self.run(QUIET);
                let screen = self.screen.lock().unwrap();
                let error = error(&screen, bgra);
                if error <= CLOSE {
                    return;
                }
                let frames = screen.frames;
                assert!(started.elapsed() < Duration::from_secs(20), "off by {error} after {frames} frames");
            }
        }
    }

    #[test]
    fn a_client_without_h264_sees_the_screen() {
        // Not a multiple of the tile size, and rows with a gap, as macOS has them.
        let (width, height) = (1000, 700);
        let size = (1000, 700);
        let mut session = Session::new();
        session.progressive.offer(&screen(width, height, 32, 0), width * 4 + 32, size, false);
        session.expect(&screen(width, height, 0, 0));

        // Many frames at once: the last one counts.
        for shift in 1..=5 {
            session.progressive.offer(&screen(width, height, 0, shift), width * 4, size, false);
        }
        session.expect(&screen(width, height, 0, 5));

        // The same again: nothing to send.
        let frames = session.screen.lock().unwrap().frames;
        session.progressive.offer(&screen(width, height, 0, 5), width * 4, size, false);
        session.run(QUIET * 2);
        assert_eq!(session.screen.lock().unwrap().frames, frames);

        // The screen stays the same, but the client lost it.
        session.screen.lock().unwrap().pixels.fill(0);
        session.progressive.show_again();
        session.expect(&screen(width, height, 0, 5));

        // The client's window changed its size.
        session.progressive.restart();
        session.progressive.offer(&screen(640, 480, 0, 2), 640 * 4, (640, 480), false);
        session.expect(&screen(640, 480, 0, 2));
    }

    #[test]
    fn a_slow_client_gets_only_a_few_frames() {
        let mut session = Session::new();
        session.acknowledge = false;
        let most = MAX_IN_FLIGHT as usize;
        let started = Instant::now();
        // A slow machine takes a while for these. After them, more would come within a frame's time or two.
        let mut full: Option<Instant> = None;
        let mut shift = 0;
        while full.is_none_or(|full| full.elapsed() < ACK_TIMEOUT / 4) {
            assert!(started.elapsed() < Duration::from_secs(20), "the first frames never came");
            session.progressive.offer(&screen(320, 200, 0, shift), 320 * 4, (320, 200), false);
            shift += 1;
            session.run(Duration::from_millis(10));
            if session.screen.lock().unwrap().frames >= most {
                full.get_or_insert_with(Instant::now);
            }
        }
        assert_eq!(session.screen.lock().unwrap().frames, most);
    }

    #[test]
    fn a_large_change_is_coarse_first_and_a_small_one_sharp() {
        let mut pixels = screen(640, 480, 0, 0);
        let mut picture = Picture::new(640, 480, pixels.clone());
        let coarse = picture.next(false).unwrap().unwrap();
        assert!(!picture.has(Shown::Old) && !picture.has(Shown::Sharp));
        assert!(picture.next(false).unwrap().is_none());
        let sharp = picture.next(true).unwrap().unwrap();
        assert!(!picture.has(Shown::Coarse));
        assert!(coarse.len() < sharp.len(), "{} {}", coarse.len(), sharp.len());

        pixels[0] ^= 0xFF;
        picture.update(pixels);
        let letter = picture.next(false).unwrap().unwrap();
        assert_eq!(picture.tiles.iter().filter(|&&tile| tile == Shown::Sharp).count(), picture.tiles.len());
        assert!(letter.len() * 20 < sharp.len());
    }

    /// `cargo test --release --bin macrdp progressive_speed -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn progressive_speed() {
        let mut picture = Picture::new(1920, 1080, screen(1920, 1080, 0, 0));
        for (what, quiet) in [("coarse", false), ("sharp batch", true)] {
            let started = Instant::now();
            let bytes = picture.next(quiet).unwrap().unwrap().len();
            println!("{what}: {bytes} bytes in {:?}", started.elapsed());
        }
        let started = Instant::now();
        picture.update(screen(1920, 1080, 0, 0));
        println!("comparing: {:?}", started.elapsed());
    }
}
