//! A page of this service: a card with a message and a button.

#[path = "../../../macrdp-kerberos/src/waiting_room/text.rs"]
mod text;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

impl Rect {
    pub fn contains(&self, x: u16, y: u16) -> bool {
        let (x, y) = (usize::from(x), usize::from(y));
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }
}

/// Pixels of 4 bytes: blue, green, red, unused.
pub struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize, [r, g, b]: [u8; 3]) -> Self {
        Self { width, height, pixels: [b, g, r, 255].repeat(width * height) }
    }

    fn fill(&mut self, rect: Rect, [r, g, b]: [u8; 3]) {
        let (from, to) = (rect.x.min(self.width), (rect.x + rect.w).min(self.width));
        for y in rect.y..(rect.y + rect.h).min(self.height) {
            let row = y * self.width * 4;
            for pixel in self.pixels[row + from * 4..row + to * 4].chunks_exact_mut(4) {
                pixel.copy_from_slice(&[b, g, r, 255]);
            }
        }
    }
}

const CARD: [u8; 3] = [250, 250, 252];
const INK: [u8; 3] = [28, 28, 30];
const BUTTON: [u8; 3] = [0, 103, 192];

/// Where the card and its button are on a screen of this size.
pub fn layout((width, height): (u16, u16)) -> (Rect, Rect) {
    let (width, height) = (usize::from(width), usize::from(height));
    let s = scale(width, height);
    let (w, h) = ((560 * s).min(width), (280 * s).min(height));
    let card = Rect { x: (width - w) / 2, y: (height - h) / 2, w, h };
    let (bw, bh) = ((290 * s).min(w), (34 * s).min(h));
    let button = Rect {
        x: (card.x + w).saturating_sub(32 * s + bw).max(card.x),
        y: (card.y + h).saturating_sub(28 * s + bh).max(card.y),
        w: bw,
        h: bh,
    };
    (card, button)
}

fn scale(width: usize, height: usize) -> usize {
    if width >= 2560 && height >= 1400 { 2 } else { 1 }
}

/// The pixels of the card.
pub fn draw(size: (u16, u16), message: &str) -> Vec<u8> {
    let (card, button) = layout(size);
    let s = scale(size.0.into(), size.1.into());
    let mut canvas = Canvas::new(card.w, card.h, CARD);
    let (left, points) = (32 * s, s as f64);
    let width = card.w.saturating_sub(2 * left);
    let title = Rect { x: left, y: 28 * s, w: width, h: 40 * s };
    text::draw(&mut canvas, title, "连接服务 · Connection service", 20.0 * points, true, INK, false);
    let below = Rect { x: left, y: 76 * s, w: width, h: 120 * s };
    let hint = "这一页来自连接服务，不是桌面。在桌面上按 Ctrl+Alt+End 回到这里。\n\
                This page comes from the service, not from a desktop. Ctrl+Alt+End on the desktop leads back here.";
    let message = if message.is_empty() { hint.to_owned() } else { format!("{message}\n{hint}") };
    text::draw(&mut canvas, below, &message, 13.0 * points, false, INK, false);
    let button = Rect { x: button.x - card.x, y: button.y - card.y, ..button };
    canvas.fill(button, BUTTON);
    text::draw(&mut canvas, button, "打开桌面 (Enter) · Open Desktop", 14.0 * points, false, CARD, true);
    canvas.pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_fits_on_every_screen() {
        for size in [(200, 200), (640, 480), (1920, 1080), (3840, 2160), (4096, 2304)] {
            let (card, button) = layout(size);
            assert!(card.x + card.w <= size.0.into() && card.y + card.h <= size.1.into(), "{size:?}");
            assert!(button.x >= card.x && button.x + button.w <= card.x + card.w, "{size:?}");
            assert_eq!(draw(size, "").len(), card.w * card.h * 4);
        }
    }

    /// With PAGE_PICTURE=<file.ppm>, the page is written there to look at.
    #[test]
    fn a_click_counts_where_the_button_is_drawn() {
        for size in [(1024, 768), (1920, 1080), (2880, 1920), (3840, 2160)] {
            let (card, button) = layout(size);
            let pixels = draw(size, "");
            let blue = |x: usize, y: usize| {
                let at = (y * card.w + x) * 4;
                pixels[at..at + 3] == [BUTTON[2], BUTTON[1], BUTTON[0]]
            };
            let (mut left, mut top, mut right, mut bottom) = (usize::MAX, usize::MAX, 0, 0);
            for (x, y) in (0..card.h).flat_map(|y| (0..card.w).map(move |x| (x, y))).filter(|(x, y)| blue(*x, *y)) {
                (left, top) = (left.min(x), top.min(y));
                (right, bottom) = (right.max(x + 1), bottom.max(y + 1));
            }
            let drawn = Rect { x: card.x + left, y: card.y + top, w: right - left, h: bottom - top };
            assert_eq!(drawn, button, "{size:?}");
            if let (Some(file), 2880) = (std::env::var_os("PAGE_PICTURE"), size.0) {
                let mut picture = format!("P6 {} {} 255\n", size.0, size.1).into_bytes();
                for (y, x) in (0..usize::from(size.1)).flat_map(|y| (0..usize::from(size.0)).map(move |x| (y, x))) {
                    let inside = x >= card.x && x < card.x + card.w && y >= card.y && y < card.y + card.h;
                    let at = if inside { ((y - card.y) * card.w + x - card.x) * 4 } else { usize::MAX };
                    picture.extend(if inside { [pixels[at + 2], pixels[at + 1], pixels[at]] } else { [0; 3] });
                }
                std::fs::write(file, picture).unwrap();
            }
        }
    }
}
