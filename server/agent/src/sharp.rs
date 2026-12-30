//! Which parts of a monitor the client shows blurred, and the same parts without loss.
//!
//! H.264 has only a quarter of the colors, so colored text is blurred. A picture therefore changes only the tiles of the
//! screen that are new, and a tile that stays the same for a moment is sent once more in ClearCodec, which every client
//! knows and which loses nothing. Later pictures leave it alone until it changes. Photos and videos stay as they are.

use std::collections::VecDeque;
use std::time::Duration;

use ironrdp_graphics::clearcodec::ClearCodecEncoder;
use link::Area;
use tokio::time::Instant;

/// Tiles are a little larger where the screen doesn't divide evenly. More than 1024 pixels: the client would keep smaller
/// ones, and this doesn't use that.
const TILE: (usize, usize) = (64, 32);
/// How long a tile has to stay the same.
const QUIET: Duration = Duration::from_millis(200);
/// A picture with more areas than this changes all of them.
const MOST_AREAS: usize = 200;
/// How many tiles are encoded as one.
const TOGETHER: usize = 8;
/// How many parts are on the way before the client has the first of them.
const AHEAD: usize = 3;
/// How large a part is before the connection service compresses it, to a fifth or so.
const LARGEST: usize = 64 * 1024;
/// As for [`crate::flow`].
const LOST: Duration = Duration::from_secs(2);

/// A captured picture: all of the brightness, then blue and red for every four pixels.
#[derive(Clone, Copy)]
pub struct Planes<'a> {
    pub light: &'a [u8],
    pub light_row: usize,
    pub color: &'a [u8],
    pub color_row: usize,
}

/// A picture without loss: blue, green, red and one more for each pixel.
#[derive(Clone, Copy)]
pub struct Pixels<'a> {
    pub bytes: &'a [u8],
    pub row: usize,
}

/// One bit of a screen's state for each tile.
pub type Tiles = Vec<bool>;

/// Tiles without loss, in ClearCodec (MS-RDPEGFX 2.2.4.1) one after the other, with how long each is.
pub struct Part {
    pub areas: Vec<(Area, u32)>,
    pub bytes: Vec<u8>,
}

pub struct Sharp {
    size: (usize, usize),
    columns: usize,
    rows: usize,
    changed: Vec<Option<Instant>>,
    /// The client shows them from H.264, and they may be text.
    blurred: Tiles,
    /// What changes with the pictures that are being encoded, by their time stamps.
    encoding: VecDeque<(i64, Tiles)>,
    on_the_way: usize,
    sent: Instant,
    works: bool,
}

/// Where the pieces of `length` start, and the last one ends. Colors of two pixels are together, so it is even.
fn edge(piece: usize, pieces: usize, length: usize) -> usize {
    if piece == pieces { length } else { piece * length / pieces & !1 }
}

impl Sharp {
    /// The width and the height have to be even.
    pub fn new((width, height): (u16, u16)) -> Self {
        let size = (usize::from(width), usize::from(height));
        let (columns, rows) = ((size.0 / TILE.0).max(1), (size.1 / TILE.1).max(1));
        Self {
            size,
            columns,
            rows,
            changed: vec![None; columns * rows],
            blurred: vec![true; columns * rows],
            encoding: VecDeque::new(),
            on_the_way: 0,
            sent: Instant::now(),
            works: true,
        }
    }

    /// There are no pictures without loss, so every picture changes everything.
    pub fn give_up(&mut self) {
        self.works = false;
        self.blurred.fill(true);
    }

    fn area(&self, row: usize, columns: std::ops::Range<usize>) -> Area {
        let (left, right) = (edge(columns.start, self.columns, self.size.0), edge(columns.end, self.columns, self.size.0));
        let (top, bottom) = (edge(row, self.rows, self.size.1), edge(row + 1, self.rows, self.size.1));
        // The size of the screen came as 16 bits.
        Area { left: left as u16, top: top as u16, width: (right - left) as u16, height: (bottom - top) as u16 }
    }

    /// The tiles that differ. All of them without a picture `before`.
    pub fn compare(&self, before: Option<Planes>, now: Planes) -> Tiles {
        let mut differ = vec![false; self.changed.len()];
        let Some(before) = before.filter(|_| self.works) else {
            differ.fill(true);
            return differ;
        };
        let light = (before.light, before.light_row, now.light, now.light_row);
        let color = (before.color, before.color_row, now.color, now.color_row);
        for row in 0..self.rows {
            let (top, bottom) = (edge(row, self.rows, self.size.1), edge(row + 1, self.rows, self.size.1));
            let tiles = &mut differ[row * self.columns..][..self.columns];
            for ((before, before_row, now, now_row), lines) in [(light, top..bottom), (color, top / 2..bottom / 2)] {
                for line in lines {
                    // Both planes have as many bytes in a line as the screen has pixels.
                    let old = before.get(line * before_row..).and_then(|rest| rest.get(..self.size.0));
                    let new = now.get(line * now_row..).and_then(|rest| rest.get(..self.size.0));
                    let (Some(old), Some(new)) = (old, new) else {
                        tiles.fill(true);
                        break;
                    };
                    if old == new {
                        continue;
                    }
                    for (column, tile) in tiles.iter_mut().enumerate().filter(|(_, tile)| !**tile) {
                        let from = edge(column, self.columns, self.size.0);
                        let to = edge(column + 1, self.columns, self.size.0);
                        *tile = old[from..to] != new[from..to];
                    }
                    if tiles.iter().all(|tile| *tile) {
                        break;
                    }
                }
            }
        }
        differ
    }

    /// Whether a picture in which these tiles are new would change anything for the client.
    pub fn is_news(&self, new: &Tiles) -> bool {
        new.contains(&true) || self.blurred.contains(&true)
    }

    /// The picture with this time stamp is encoded next.
    pub fn encodes(&mut self, stamp: i64, new: Tiles) {
        let now = Instant::now();
        for (changed, _) in self.changed.iter_mut().zip(&new).filter(|(_, new)| **new) {
            *changed = Some(now);
        }
        self.encoding.push_back((stamp, new));
    }

    /// What this picture changes for the client. It has to be sent before anything else happens here.
    pub fn encoded(&mut self, stamp: i64) -> Vec<Area> {
        // The encoder can leave pictures out.
        while let Some((_, new)) = self.encoding.pop_front_if(|(at, _)| *at <= stamp) {
            self.blurred.iter_mut().zip(new).for_each(|(blurred, new)| *blurred |= new);
        }
        // The client needs every picture for those that follow, and can't take one that changes nothing.
        if !self.blurred.contains(&true) {
            self.blurred[0] = true;
        }
        let mut areas: Vec<Area> = Vec::new();
        for row in 0..self.rows {
            for columns in runs(&self.blurred[row * self.columns..][..self.columns], self.columns) {
                let area = self.area(row, columns);
                let above = areas.iter_mut().rev().take(self.columns).find(|above| {
                    (above.left, above.width, above.top + above.height) == (area.left, area.width, area.top)
                });
                match above {
                    Some(above) => above.height += area.height,
                    None => areas.push(area),
                }
            }
        }
        if areas.len() > MOST_AREAS {
            self.blurred.fill(true);
            areas = vec![Area { left: 0, top: 0, width: self.size.0 as u16, height: self.size.1 as u16 }];
        }
        areas
    }

    pub fn is_blurred(&self) -> bool {
        self.works && self.blurred.contains(&true)
    }

    /// The client can take one more part.
    pub fn may_send(&mut self) -> bool {
        if self.on_the_way > 0 && self.sent.elapsed() > LOST {
            self.on_the_way = 0;
        }
        self.on_the_way < AHEAD
    }

    /// The client has one more part.
    pub fn seen(&mut self) {
        self.on_the_way = self.on_the_way.saturating_sub(1);
    }

    /// Blurred tiles that didn't change for a while.
    pub fn quiet(&self) -> Option<Tiles> {
        let mut quiet: Tiles = self
            .blurred
            .iter()
            .zip(&self.changed)
            .map(|(blurred, changed)| *blurred && changed.is_some_and(|changed| changed.elapsed() >= QUIET))
            .collect();
        for (_, new) in &self.encoding {
            quiet.iter_mut().zip(new).for_each(|(quiet, new)| *quiet &= !new);
        }
        quiet.contains(&true).then_some(quiet)
    }

    /// The next part of these tiles, which are taken out of `tiles`, from a picture that was taken after `since`. None if
    /// nothing in them is worth it. It has to be sent before anything else happens here.
    pub fn part(&mut self, tiles: &mut Tiles, since: Instant, pixels: Pixels, bitrate: u32) -> Option<Part> {
        // The time of two pictures at most, as it comes out of the compression.
        let enough = (bitrate as usize / 8 / 60 * 2 * 5).min(LARGEST);
        // A new one each time: it must not refer to what another part had.
        let mut encoder = ClearCodecEncoder::new();
        let mut colors = Colors::default();
        let mut part = Part { areas: Vec::new(), bytes: Vec::new() };
        'rows: for row in 0..self.rows {
            let first = row * self.columns;
            if !tiles[first..][..self.columns].contains(&true) {
                continue;
            }
            let texts: Tiles = (0..self.columns)
                .map(|column| {
                    // It may be newer on the client.
                    let changed = self.changed[first + column].is_some_and(|changed| changed >= since);
                    if !std::mem::take(&mut tiles[first + column]) || changed {
                        return false;
                    }
                    self.blurred[first + column] = false;
                    colors.is_text(pixels, self.area(row, column..column + 1))
                })
                .collect();
            let mut runs = runs(&texts, TOGETHER);
            while let Some(columns) = runs.next() {
                let area = self.area(row, columns);
                let Some(cut) = cut(pixels, area) else { continue };
                let encoded = encoder.encode(&cut, area.width, area.height);
                part.areas.push((area, encoded.len() as u32));
                part.bytes.extend(encoded);
                if part.bytes.len() >= enough {
                    // The rest of the row is for the next part.
                    for column in runs.flatten() {
                        tiles[first + column] = true;
                        self.blurred[first + column] = true;
                    }
                    break 'rows;
                }
            }
        }
        if part.areas.is_empty() {
            return None;
        }
        self.on_the_way += 1;
        self.sent = Instant::now();
        Some(part)
    }
}

/// Tiles next to each other, `most` at a time.
fn runs(tiles: &[bool], most: usize) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let start = at + tiles[at..].iter().position(|tile| *tile)?;
        at = start + tiles[start..].iter().take(most).take_while(|tile| **tile).count();
        Some(start..at)
    })
}

/// The lines of an area, or None if the picture is too small.
fn lines<'a>(pixels: Pixels<'a>, area: Area) -> impl Iterator<Item = Option<&'a [u8]>> {
    let (top, height) = (usize::from(area.top), usize::from(area.height));
    let (from, length) = (usize::from(area.left) * 4, usize::from(area.width) * 4);
    (top..top + height).map(move |line| pixels.bytes.get(line * pixels.row + from..)?.get(..length))
}

fn cut(pixels: Pixels, area: Area) -> Option<Vec<u8>> {
    let mut cut = Vec::with_capacity(usize::from(area.width) * usize::from(area.height) * 4);
    for line in lines(pixels, area) {
        cut.extend_from_slice(line?);
    }
    Some(cut)
}

/// Counts them. The free places have a number that is no color.
#[derive(Default)]
struct Colors(Vec<u32>);

impl Colors {
    /// Text has few colors, and pixels next to each other are often the same. In a photo both are rare. Even text that was
    /// made larger or smaller has fewer than half as many colors as pixels.
    fn is_text(&mut self, pixels: Pixels, area: Area) -> bool {
        const FREE: u32 = u32::MAX;
        let all = usize::from(area.width) * usize::from(area.height);
        let (most_colors, most_changes) = (all / 2, all / 4 * 3);
        let places = (most_colors * 2 + 2).next_power_of_two();
        self.0.clear();
        self.0.resize(places, FREE);
        let (mut colors, mut changes) = (0, 0);
        for line in lines(pixels, area) {
            let Some(line) = line else { return false };
            let mut last = FREE;
            for pixel in line.chunks_exact(4) {
                let color = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]);
                if color == last {
                    continue;
                }
                last = color;
                changes += 1;
                let mut place = (color.wrapping_mul(0x9E37_79B1) >> 8) as usize & (places - 1);
                while self.0[place] != color {
                    if self.0[place] == FREE {
                        self.0[place] = color;
                        colors += 1;
                        break;
                    }
                    place = (place + 1) & (places - 1);
                }
                if colors > most_colors || changes > most_changes {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use ironrdp_graphics::clearcodec::ClearCodecDecoder;
    use tokio::time::advance;

    use super::*;

    const SIZE: (u16, u16) = (330, 100);
    const ALL: Area = Area { left: 0, top: 0, width: SIZE.0, height: SIZE.1 };

    /// A screen of five by three tiles with a photo in the last column.
    struct Screen(Vec<u8>);

    impl Screen {
        fn new() -> Self {
            let mut screen = Self(vec![255; 330 * 100 * 4]);
            for y in 0..100 {
                for x in 0..330 {
                    let noise = ((y * 330 + x) as u32).wrapping_mul(0x9E37_79B1).to_le_bytes();
                    let color = if x >= 264 { [noise[1], noise[2], noise[3]] } else { [if x / 3 % 4 == 0 { 40 } else { 250 }; 3] };
                    screen.0[(y * 330 + x) * 4..][..3].copy_from_slice(&color);
                }
            }
            screen
        }
        fn pixels(&self) -> Pixels<'_> {
            Pixels { bytes: &self.0, row: 330 * 4 }
        }
    }

    fn planes(bytes: &[u8]) -> Planes<'_> {
        let (light, color) = bytes.split_at(330 * 100);
        Planes { light, light_row: 330, color, color_row: 330 }
    }

    /// What the client shows after a part, decoded with one decoder as the client does.
    fn show(client: &mut [u8], decoder: &mut ClearCodecDecoder, part: &Part) {
        let mut rest = part.bytes.as_slice();
        for (area, length) in &part.areas {
            let (one, after) = rest.split_at(*length as usize);
            rest = after;
            let pixels = decoder.decode(one, area.width, area.height).unwrap();
            for (line, pixels) in pixels.chunks(usize::from(area.width) * 4).enumerate() {
                let at = ((usize::from(area.top) + line) * 330 + usize::from(area.left)) * 4;
                client[at..at + pixels.len()].copy_from_slice(pixels);
            }
        }
        assert!(rest.is_empty());
    }

    #[test]
    fn a_picture_changes_only_the_tiles_that_are_new() {
        let mut sharp = Sharp::new(SIZE);
        let before = vec![9; 330 * 150];
        let mut now = before.clone();
        assert!(sharp.compare(None, planes(&now)).iter().all(|tile| *tile));
        assert!(!sharp.compare(Some(planes(&before)), planes(&now)).contains(&true));
        // One pixel in the first tile, and one color in the last.
        now[0] = 1;
        now[330 * 150 - 1] = 1;
        let new = sharp.compare(Some(planes(&before)), planes(&now));
        assert_eq!((0..15).filter(|tile| new[*tile]).collect::<Vec<_>>(), [0, 14]);
        sharp.blurred.fill(false);
        sharp.encodes(5, new);
        let (first, last) = (Area { left: 0, top: 0, width: 66, height: 32 }, Area { left: 264, top: 66, width: 66, height: 34 });
        assert_eq!(sharp.encoded(4), [first], "a picture has to change something");
        assert_eq!(sharp.encoded(5), [first, last]);
    }

    #[tokio::test(start_paused = true)]
    async fn quiet_text_is_sent_once_without_loss() {
        let (mut sharp, screen) = (Sharp::new(SIZE), Screen::new());
        sharp.encodes(0, vec![true; 15]);
        assert_eq!(sharp.quiet(), None);
        assert_eq!(sharp.encoded(0), [ALL]);
        assert_eq!(sharp.quiet(), None);
        advance(QUIET).await;
        let mut quiet = sharp.quiet().unwrap();
        let since = Instant::now();
        let (mut client, mut decoder) = (vec![0; screen.0.len()], ClearCodecDecoder::new());
        let part = sharp.part(&mut quiet, since, screen.pixels(), u32::MAX).unwrap();
        show(&mut client, &mut decoder, &part);
        for (at, (client, screen)) in client.chunks(4).zip(screen.0.chunks(4)).enumerate() {
            let photo = at % 330 >= 264;
            assert_eq!(client, if photo { &[0; 4] } else { screen }, "pixel {at}");
        }
        assert!(sharp.part(&mut quiet, since, screen.pixels(), u32::MAX).is_none());
        assert!(!sharp.is_blurred() && sharp.quiet().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn what_has_changed_since_is_not_sent() {
        let (mut sharp, screen) = (Sharp::new(SIZE), Screen::new());
        sharp.encodes(0, vec![true; 15]);
        sharp.encoded(0);
        advance(QUIET).await;
        let (mut quiet, since) = (sharp.quiet().unwrap(), Instant::now());
        let mut new = vec![false; 15];
        new[1] = true;
        sharp.encodes(1, new);
        let part = sharp.part(&mut quiet, since, screen.pixels(), u32::MAX).unwrap();
        let sent = |left, top| part.areas.iter().any(|(area, _)| (area.left..area.left + area.width).contains(&left) && area.top == top);
        assert!(sent(0, 0) && !sent(66, 0) && sent(132, 0) && sent(66, 32));
        assert_eq!(sharp.encoded(1), [Area { left: 66, top: 0, width: 66, height: 32 }]);
        // Not while its picture is only on the way to the encoder.
        advance(QUIET).await;
        assert!(sharp.quiet().is_some());
        sharp.encodes(2, vec![false; 15]);
        assert!(sharp.quiet().is_some());
        sharp.encodes(3, vec![true; 15]);
        advance(QUIET).await;
        assert_eq!(sharp.quiet(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_network_gets_small_parts_and_few_at_a_time() {
        let mut sharp = Sharp::new((3840, 2160));
        let screen: Vec<u8> = (0..3840 * 2160).flat_map(|at| if at % 20 < 9 { [0, 0, 200, 255] } else { [255; 4] }).collect();
        let pixels = Pixels { bytes: &screen, row: 3840 * 4 };
        sharp.encodes(0, vec![true; sharp.changed.len()]);
        sharp.encoded(0);
        advance(QUIET).await;
        let (mut quiet, since) = (sharp.quiet().unwrap(), Instant::now());
        let (mut parts, mut area) = (0, 0);
        while let Some(part) = sharp.part(&mut quiet, since, pixels, 1_000_000) {
            assert!(part.bytes.len() < 30_000, "{}", part.bytes.len());
            area += part.areas.iter().map(|(area, _)| usize::from(area.width) * usize::from(area.height)).sum::<usize>();
            parts += 1;
            assert_eq!(sharp.may_send(), parts < AHEAD);
            if parts == AHEAD {
                sharp.seen();
                assert!(sharp.may_send());
                advance(LOST * 2).await;
                assert!(sharp.may_send());
                parts = 0;
            }
        }
        assert_eq!(area, 3840 * 2160);
    }

    #[test]
    fn too_many_areas_are_the_whole_screen() {
        let mut sharp = Sharp::new((3840, 2160));
        let odd: Tiles = (0..sharp.changed.len()).map(|tile| (tile / 60 + tile % 60) % 2 == 0).collect();
        sharp.blurred.fill(false);
        sharp.encodes(0, odd);
        assert_eq!(sharp.encoded(0), [Area { left: 0, top: 0, width: 3840, height: 2160 }]);
        assert!(sharp.blurred.iter().all(|blurred| *blurred));
    }
}
