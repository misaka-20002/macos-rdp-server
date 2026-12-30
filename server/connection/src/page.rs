//! The pages of this service: a card with a message and buttons. The manager says which one ([`Page`]); the words are here,
//! in the two languages of the app.

use link::control::{Choice, Page, Slow, Trouble};

#[path = "../../../macrdp-kerberos/src/waiting_room/text.rs"]
mod text;

pub struct Text {
    zh: String,
    en: String,
}

/// Where an administrator sees the reason.
const ADMIN: (&str, &str) = (
    "如果一直这样，请管理员在这台 Mac 上打开“macOS RDP Setup”查看检查结果。",
    "If it stays like this, an administrator can look at the check in macOS RDP Setup on this Mac.",
);

fn l(zh: impl Into<String>, en: impl Into<String>) -> Text {
    Text { zh: zh.into(), en: en.into() }
}

impl Text {
    /// As the client's keyboard layout suggests.
    fn read(&self, layout: u32) -> &str {
        /// The primary language of every Chinese layout.
        const CHINESE: u32 = 0x04;
        if layout & 0x3FF == CHINESE { &self.zh } else { &self.en }
    }
}

/// What a page says. Return chooses the first button, unless that one ends the connection, and Esc the last one.
pub struct Words {
    title: Text,
    message: Text,
    pub buttons: Vec<(Text, Choice)>,
}

/// None if the manager is away, so nobody can say anything better.
pub fn words(page: Option<&Page>) -> Words {
    let open = || (l("打开桌面", "Open Desktop"), Choice::Open);
    let cancel = || (l("取消", "Cancel"), Choice::Cancel);
    let close = || (l("关闭", "Close"), Choice::Cancel);
    let words = |title, message, buttons| Words { title, message, buttons };
    let Some(page) = page else {
        return words(
            l("服务正在启动", "The service is starting"),
            l("请稍候。桌面会自动打开。", "Please wait. The desktop opens by itself."),
            vec![close()],
        );
    };
    match page {
        Page::Opening => words(
            l("正在打开您的桌面", "Opening your desktop"),
            l("请稍候，请不要按键。", "Please wait, and don't press any keys."),
            vec![cancel()],
        ),
        Page::Password => words(
            l("这次需要输入 Mac 密码", "This time your Mac password is needed"),
            l(
                "第一次使用，或 Mac 重启之后，macOS 要您的 Mac 账户密码。继续后会显示登录界面，请选择您的账户并输入密码。",
                "At the first login, and after the Mac was restarted, macOS wants the password of your Mac account. Next you \
                 see its login window: choose your account there and enter the password.",
            ),
            vec![(l("继续", "Continue"), Choice::Open), cancel()],
        ),
        Page::InUse { name, declined: false } => words(
            l("另一位用户正在使用这台 Mac", "Another person is using this Mac"),
            l(
                format!("可以请 {name} 让出。对方同意，或者 30 秒内没有回答，就会断开对方的连接。对方的程序会继续运行。"),
                format!(
                    "You can ask {name} for it. They are disconnected if they agree, or don't answer in 30 seconds. Their \
                     programs go on running."
                ),
            ),
            vec![(l("请对方让出", "Ask Them"), Choice::Ask), cancel()],
        ),
        Page::InUse { name, declined: true } => words(
            l("对方选择继续使用", "They keep using this Mac"),
            l(
                format!("{name} 现在还需要这台 Mac。这一页会一直显示，对方离开后会告诉您。"),
                format!("{name} still needs this Mac. This page stays, and tells you when they have left."),
            ),
            vec![(l("再问一次", "Ask Again"), Choice::Ask), cancel()],
        ),
        Page::Asking { name } => words(
            l("正在询问对方", "Asking them"),
            l(
                format!("正在等待 {name} 回答，最多 30 秒。"),
                format!("Waiting for {name} to answer, 30 seconds at most."),
            ),
            vec![cancel()],
        ),
        Page::Busy { name } => words(
            l("请稍候", "Please wait"),
            l(format!("{name} 正在打开自己的桌面。"), format!("{name} is opening their desktop.")),
            vec![cancel()],
        ),
        Page::Switching => words(
            l("请稍候", "Please wait"),
            l("正在锁上前一位用户的桌面。", "Locking the desktop of the last person."),
            vec![cancel()],
        ),
        Page::Available => words(
            l("现在可以用了", "The Mac is free now"),
            l("没有人在使用这台 Mac。", "Nobody is using this Mac."),
            vec![open(), cancel()],
        ),
        Page::NoRight { user } => words(
            l("您不能使用这台 Mac", "You can't use this Mac"),
            l(
                format!("{user} 没有对应的 Mac 账户，或者没有远程登录的权限。管理员可以在这台 Mac 的“macOS RDP Setup”里加上。"),
                format!(
                    "No Mac account belongs to {user}, or it may not log on remotely. An administrator can add it in macOS \
                     RDP Setup on this Mac."
                ),
            ),
            vec![close()],
        ),
        Page::Confirm { prompt, what } => words(
            l("macOS 要管理员确认", "macOS asks for an administrator"),
            l(
                format!("{what}\n\n只有您自己刚刚要做这件事，才选“允许”。"),
                format!("{what}\n\nAllow it only if it is something that you are doing right now."),
            ),
            vec![
                (l("允许", "Allow"), Choice::Allow(*prompt)),
                (l("输入密码", "Use Password"), Choice::Myself(*prompt)),
                (l("不允许", "Don't Allow"), Choice::Deny(*prompt)),
            ],
        ),
        Page::Confirming { prompt } => words(
            l("正在确认", "Confirming"),
            l("请稍候，桌面马上回来。", "Please wait, the desktop comes back in a moment."),
            vec![(l("显示桌面", "Show Desktop"), Choice::Myself(*prompt))],
        ),
        Page::Ends { idle: true } => words(
            l("您还在吗？", "Are you still there?"),
            l(
                "很久没有操作了，2 分钟后会断开连接。按任意键或动一下鼠标就继续。断开后，您的程序会继续运行。",
                "Nothing has happened for a while, so you are disconnected in 2 minutes. Press a key or move the mouse to go on. Your programs keep running after that.",
            ),
            vec![(l("继续", "Go On"), Choice::Cancel)],
        ),
        Page::Ends { idle: false } => words(
            l("连接时间快到了", "Your time is almost up"),
            l(
                "2 分钟后会断开连接。断开后，您的程序会继续运行，也可以马上再连接。",
                "You are disconnected in 2 minutes. Your programs keep running after that, and you can connect again at once.",
            ),
            vec![(l("知道了", "OK"), Choice::Cancel)],
        ),
        Page::Failed(trouble) => {
            let message = match trouble {
                Trouble::CantAsk { name } => l(
                    format!("{name} 正在使用这台 Mac，但是现在无法询问对方。请稍后再试。"),
                    format!("{name} is using this Mac and can't be asked right now. Try again later."),
                ),
                Trouble::WrongAccount => l(
                    "刚才登录的不是您的 Mac 账户，所以没有打开那个桌面。",
                    "That wasn't your Mac account, so its desktop wasn't opened.",
                ),
                Trouble::TooLong(Slow::Screen) => l(
                    "前一位用户的桌面没有在规定时间内让出屏幕。可以再试一次。",
                    "The desktop of the last person didn't leave the screen in time. You can try again.",
                ),
                Trouble::TooLong(Slow::LoginWindow) => l(
                    "macOS 的登录界面没有在规定时间内出现。可以再试一次。",
                    "The Mac's login window didn't come in time. You can try again.",
                ),
                Trouble::TooLong(Slow::Password) => l(
                    "没有在规定时间内登录。重试后，请选择您的 Mac 账户并输入它的密码。",
                    "Nobody logged in in time. Try again, then choose your Mac account and enter its password.",
                ),
                Trouble::TooLong(Slow::Agent) => l(
                    format!("您已登录，但是桌面没有在规定时间内准备好。可以再试一次。{}", ADMIN.0),
                    format!("You are logged in, but the desktop wasn't ready in time. You can try again. {}", ADMIN.1),
                ),
                Trouble::CantLock => l(
                    "前一位用户的桌面没能锁上，所以不能切换。请稍后再试。",
                    "The desktop of the last person can't be locked, so nobody else can have the Mac. Try again later.",
                ),
                Trouble::NoPicture => l(
                    format!("桌面已经打开，但是收不到画面，所以又锁上了。可以再试一次。{}", ADMIN.0),
                    format!("The desktop was opened but sends no picture, so it is locked again. You can try again. {}", ADMIN.1),
                ),
            };
            words(l("无法打开桌面", "The desktop can't be opened"), message, vec![(l("重试", "Try Again"), Choice::Open), close()])
        }
    }
}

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
const DEFAULT_BUTTON: [u8; 3] = [0, 103, 192];
const OTHER_BUTTON: [u8; 3] = [214, 216, 222];

/// Where the card and its buttons are on a screen of this size.
pub fn layout((width, height): (u16, u16), buttons: usize) -> (Rect, Vec<Rect>) {
    let (width, height) = (usize::from(width), usize::from(height));
    let s = scale(width, height);
    let (w, h) = ((560 * s).min(width), (280 * s).min(height));
    let card = Rect { x: (width - w) / 2, y: (height - h) / 2, w, h };
    // The first one is on the right, as the default button of a Mac dialog.
    let (bw, bh, gap) = (150 * s, 34 * s, 12 * s);
    let buttons = (0..buttons).map(|i| Rect {
        x: (card.x + w).saturating_sub(32 * s + (i + 1) * bw + i * gap),
        y: (card.y + h).saturating_sub(28 * s + bh),
        w: bw,
        h: bh,
    });
    (card, buttons.collect())
}

fn scale(width: usize, height: usize) -> usize {
    if width >= 2560 && height >= 1400 { 2 } else { 1 }
}

/// The button at this place of a screen of this size.
pub fn button_at(size: (u16, u16), words: &Words, (x, y): (u16, u16)) -> Option<Choice> {
    let at = layout(size, words.buttons.len()).1.iter().position(|button| button.contains(x, y))?;
    Some(words.buttons[at].1)
}

/// The pixels of the card.
pub fn draw(size: (u16, u16), words: &Words, keyboard: u32) -> Vec<u8> {
    let (card, buttons) = layout(size, words.buttons.len());
    let s = scale(size.0.into(), size.1.into());
    let mut canvas = Canvas::new(card.w, card.h, CARD);
    let (left, points) = (32 * s, s as f64);
    let width = card.w.saturating_sub(2 * left);
    let title = Rect { x: left, y: 28 * s, w: width, h: 56 * s };
    text::draw(&mut canvas, title, words.title.read(keyboard), 20.0 * points, true, INK, false);
    let below = Rect { x: left, y: 90 * s, w: width, h: 118 * s };
    text::draw(&mut canvas, below, words.message.read(keyboard), 14.0 * points, false, INK, false);
    for (i, ((label, _), at)) in words.buttons.iter().zip(buttons).enumerate() {
        let at = Rect { x: at.x.saturating_sub(card.x), y: at.y.saturating_sub(card.y), ..at };
        let (color, ink) = if i == 0 && words.buttons.len() > 1 { (DEFAULT_BUTTON, CARD) } else { (OTHER_BUTTON, INK) };
        canvas.fill(at, color);
        text::draw(&mut canvas, at, label.read(keyboard), 14.0 * points, false, ink, true);
    }
    canvas.pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages() -> Vec<Option<Page>> {
        let name = || "someone@EXAMPLE.COM".to_owned();
        let trouble = [
            Trouble::CantAsk { name: name() },
            Trouble::WrongAccount,
            Trouble::TooLong(Slow::Screen),
            Trouble::TooLong(Slow::LoginWindow),
            Trouble::TooLong(Slow::Password),
            Trouble::TooLong(Slow::Agent),
            Trouble::CantLock,
            Trouble::NoPicture,
        ];
        let mut pages = vec![
            Page::Opening,
            Page::Password,
            Page::InUse { name: name(), declined: false },
            Page::InUse { name: name(), declined: true },
            Page::Asking { name: name() },
            Page::Busy { name: name() },
            Page::Switching,
            Page::Available,
            Page::NoRight { user: name() },
            Page::Confirm { prompt: 1, what: "“Installer” is trying to install new software. Enter your password to allow this.".into() },
            Page::Confirming { prompt: 1 },
            Page::Ends { idle: true },
            Page::Ends { idle: false },
        ];
        pages.extend(trouble.map(Page::Failed));
        pages.into_iter().map(Some).chain([None]).collect()
    }

    /// With PAGE_PICTURES=<folder>, the pages are written there to look at.
    #[test]
    fn every_page_can_be_left_and_fits_on_every_screen() {
        for (number, page) in pages().into_iter().enumerate() {
            let words = words(page.as_ref());
            let leaves = [Choice::Cancel, Choice::Deny(1), Choice::Myself(1)];
            assert!(leaves.contains(&words.buttons.last().unwrap().1), "{page:?}");
            for size in [(200, 200), (640, 480), (1920, 1080), (3840, 2160), (4096, 2304)] {
                let (card, _) = layout(size, words.buttons.len());
                assert!(card.x + card.w <= size.0.into() && card.y + card.h <= size.1.into(), "{size:?}");
                assert_eq!(draw(size, &words, 0).len(), card.w * card.h * 4);
            }
            let Some(folder) = std::env::var_os("PAGE_PICTURES") else { continue };
            for keyboard in [0x804, 0x409] {
                let (card, _) = layout((1920, 1080), words.buttons.len());
                let mut picture = format!("P6 {} {} 255\n", card.w, card.h).into_bytes();
                for pixel in draw((1920, 1080), &words, keyboard).chunks_exact(4) {
                    picture.extend([pixel[2], pixel[1], pixel[0]]);
                }
                std::fs::write(std::path::Path::new(&folder).join(format!("{number:02}-{keyboard:x}.ppm")), picture).unwrap();
            }
        }
    }

    #[test]
    fn a_click_counts_where_the_button_is_drawn() {
        let words = words(Some(&Page::Available));
        for size in [(1024, 768), (1920, 1080), (2880, 1920), (3840, 2160)] {
            let (card, buttons) = layout(size, 2);
            let pixels = draw(size, &words, 0);
            for (button, [r, g, b]) in buttons.iter().zip([DEFAULT_BUTTON, OTHER_BUTTON]) {
                let drawn = |x: usize, y: usize| {
                    let at = ((y - card.y) * card.w + x - card.x) * 4;
                    pixels[at..at + 3] == [b, g, r]
                };
                let (right, bottom) = (button.x + button.w - 1, button.y + button.h - 1);
                assert!(drawn(button.x, button.y) && drawn(right, bottom), "{size:?}");
                assert!(!drawn(button.x - 1, button.y) && !drawn(right, bottom + 1), "{size:?}");
            }
            let middle = |i: usize| ((buttons[i].x + buttons[i].w / 2) as u16, (buttons[i].y + buttons[i].h / 2) as u16);
            assert_eq!(button_at(size, &words, middle(0)), Some(Choice::Open));
            assert_eq!(button_at(size, &words, middle(1)), Some(Choice::Cancel));
            assert_eq!(button_at(size, &words, (1, 1)), None);
        }
    }
}
