//! Opens the desktop of someone whom the front door has logged on, as Windows does after a Kerberos logon: their
//! virtual smart card ([`crate::login_card`]) goes into the reader, and the server at the lock screen or the login
//! window types its PIN. The PIN is new each time, and the card is in the reader only for that.
//!
//! If any of it fails, the client is where it would be without a card, and the person types their password.

use std::rc::Weak;
use std::time::Duration;

use tokio::time::{sleep, timeout, Instant};
use tracing::{info, warn};

use crate::console::Screen;
use crate::takeover::{Pin, Reply, Request};
use crate::turns::{Mac, Person, Turn};

const POLL: Duration = Duration::from_millis(250);
/// How long the client may take to get to the desktop.
const CLIENT_TIME: Duration = Duration::from_secs(20);
/// A desktop that is open for this long isn't about to be locked after an earlier session.
const OPEN_TIME: Duration = Duration::from_secs(5);
/// How long macOS may take to find the card.
const READ_TIME: Duration = Duration::from_secs(15);
/// From then until the field asks for the PIN instead of the password.
const FIELD_TIME: Duration = Duration::from_millis(1500);
/// How long macOS may take to use the card after the PIN was typed.
const PIN_TIME: Duration = Duration::from_secs(5);
/// How long the card stays after that, for the keychain.
const KEYCHAIN_TIME: Duration = Duration::from_secs(5);

/// A card in the reader. Dropping it takes the card out.
pub trait Card {
    /// A new one each time. What the last one opened is closed.
    fn pin(&self) -> Pin;
    /// Whether macOS has read who it belongs to.
    fn was_read(&self) -> bool;
    /// Whether macOS gave it the right PIN.
    fn was_opened(&self) -> bool;
    /// How many wrong PINs macOS gave it.
    fn refusals(&self) -> u8;
}

async fn within(limit: Duration, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + limit;
    while !done() {
        if Instant::now() >= end {
            return false;
        }
        sleep(POLL).await;
    }
    true
}

/// Opens the desktop of `person`, whose client was passed on for `turn`, or is about to be (`ahead`). `client` ends with
/// that client's connection.
pub async fn open(mac: &impl Mac, turn: &Turn, person: &Person, ahead: bool, client: Weak<()>) {
    let account = &person.account;
    let server = match turn {
        Turn::Own => mac.destination(account),
        Turn::LoginWindow => Ok(mac.login_window()),
        _ => return,
    };
    let Ok(server) = server else { return };
    if !mac.has_card(person) {
        return;
    }
    // Only a desktop minds whether the client is there.
    let ahead = ahead && *turn == Turn::Own;
    let state = if ahead { Request::Ping } else { Request::Locked };
    let left = || client.strong_count() == 0;
    let started = Instant::now();
    let mut open_since = None;
    loop {
        if left() || started.elapsed() > CLIENT_TIME {
            return;
        }
        match timeout(Duration::from_secs(3), mac.request(&server, &state)).await {
            Ok(Ok(Reply::Locked | Reply::Ready { in_use: false })) => break,
            Ok(Ok(Reply::Open | Reply::Ready { .. })) if open_since.get_or_insert_with(Instant::now).elapsed() > OPEN_TIME => return,
            Ok(Ok(Reply::Open | Reply::Ready { .. })) => {}
            _ => open_since = None,
        }
        sleep(POLL).await;
    }
    let card = match mac.card(person).await {
        Ok(card) => card,
        Err(error) => {
            warn!(account, error = format!("{error:#}"), "can't put the login card in");
            return;
        }
    };
    if !within(READ_TIME, || card.was_read() || left()).await {
        warn!(account, "macOS doesn't find the login card; is the reader installed (docs/login-card.md)?");
        return;
    }
    // The first PIN can get lost while the field changes. More tries would only be wrong passwords.
    for _ in 0..2 {
        sleep(FIELD_TIME).await;
        if left() {
            return;
        }
        let before = card.refusals();
        let request = Request::Unlock { pin: card.pin(), ahead };
        // Without an answer, the PIN was wrong: the server needn't wait any longer for the desktop to open.
        let answer = tokio::select! {
            answer = timeout(Duration::from_secs(20), mac.request(&server, &request)) => Some(answer),
            true = within(Duration::from_secs(20), || card.refusals() > before) => None,
        };
        if within(PIN_TIME, || card.was_opened() || card.refusals() > before).await && card.was_opened() {
            if *turn == Turn::LoginWindow {
                within(READ_TIME, || matches!(mac.screen(), Some(Screen::Person { .. }))).await;
            }
            info!(account, "the desktop was opened with the login card");
            sleep(KEYCHAIN_TIME).await;
            return;
        }
        info!(account, refused = card.refusals() > before, ?answer, "the PIN of the login card wasn't taken");
    }
    warn!(account, "the login card didn't open the desktop; the password does");
}
