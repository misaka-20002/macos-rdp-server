//! The client's authenticator as a USB security key (`--security-key`).
//!
//! macOS takes only backed-up passkeys from a passkey provider, and Windows
//! Hello's stay on their computer. A security key's don't have to be backed up,
//! so this shows macOS a FIDO2 key while a client with WebAuthn is connected:
//! CTAPHID and CTAP2 on the Mac's side, `webauthn::Bridge` on the client's. The
//! device itself comes from `virtual_hid`.
//!
//! Only this person's programs and macOS's own may use it, and a channel belongs to
//! the program that asked for it (`senders`). What the key says, every program that
//! has it open hears, as with a real one.
//!
//! The key holds nothing. Each request opens the client's own prompt, and what
//! it can't pass on (PIN, reset, extensions) it doesn't offer.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ironrdp_rdpewa::pdu::{decode_all, encode_to_vec, CborKey, CborValue};
use ironrdp_rdpewa::{
    Attachment, Attestation, RdpewaWebAuthnRequest, UserVerification, WebAuthnPara,
    WebAuthnRequestBody, WebAuthnSubcommand, E_ABORT,
};
use tokio::sync::{mpsc, oneshot};

use crate::virtual_hid::{Description, Device, Service};
use crate::webauthn::{random_id, Bridge, Refusal};

mod senders;
use senders::{Event, Senders};
pub use senders::{Client, Process};

const REPORT: usize = 64;
type Report = [u8; REPORT];

// ---------------------------------------------------------------------------
// CTAPHID: messages in 64-byte reports
// ---------------------------------------------------------------------------

const BROADCAST: u32 = 0xFFFF_FFFF;
const FIRST_DATA: usize = REPORT - 7;
const NEXT_DATA: usize = REPORT - 5;
/// The longest message the reports can carry: 128 continuations.
const MAX_MESSAGE: usize = FIRST_DATA + 128 * NEXT_DATA;
/// A message whose reports stop coming is dropped after this.
const MESSAGE_TIMEOUT: Duration = Duration::from_millis(500);
const KEEPALIVE: Duration = Duration::from_millis(100);

const PING: u8 = 0x01;
const INIT: u8 = 0x06;
const CBOR: u8 = 0x10;
const CANCEL: u8 = 0x11;
const KEEPALIVE_CMD: u8 = 0x3B;
const ERROR: u8 = 0x3F;

const ERR_INVALID_CMD: u8 = 0x01;
const ERR_INVALID_LEN: u8 = 0x03;
const ERR_INVALID_SEQ: u8 = 0x04;
const ERR_CHANNEL_BUSY: u8 = 0x06;
const ERR_INVALID_CHANNEL: u8 = 0x0B;

/// CBOR messages, and no U2F ones.
const CAPABILITIES: u8 = 0x04 | 0x08;
const STATUS_USER_PRESENCE_NEEDED: u8 = 2;

fn reports(channel: u32, command: u8, data: &[u8]) -> Vec<Report> {
    let (first, rest) = data.split_at(data.len().min(FIRST_DATA));
    let mut report = [0; REPORT];
    report[..4].copy_from_slice(&channel.to_be_bytes());
    report[4] = 0x80 | command;
    report[5..7].copy_from_slice(&(data.len() as u16).to_be_bytes());
    report[7..7 + first.len()].copy_from_slice(first);
    let mut out = vec![report];
    for (sequence, data) in (0u8..).zip(rest.chunks(NEXT_DATA)) {
        let mut report = [0; REPORT];
        report[..4].copy_from_slice(&channel.to_be_bytes());
        report[4] = sequence;
        report[5..5 + data.len()].copy_from_slice(data);
        out.push(report);
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
struct Message {
    channel: u32,
    command: u8,
    data: Vec<u8>,
}

struct Partial {
    message: Message,
    length: usize,
    sequence: u8,
    last: Instant,
}

/// Puts messages together from reports.
#[derive(Default)]
struct Assembler {
    partial: Option<Partial>,
}

impl Assembler {
    /// A whole message, or an error to report on a channel.
    fn feed(&mut self, report: &Report, now: Instant) -> Result<Option<Message>, (u32, u8)> {
        let channel = u32::from_be_bytes([report[0], report[1], report[2], report[3]]);
        if self
            .partial
            .as_ref()
            .is_some_and(|p| now.duration_since(p.last) > MESSAGE_TIMEOUT)
        {
            self.partial = None;
        }
        if report[4] & 0x80 == 0 {
            // A continuation nobody waits for is ignored, as the protocol asks.
            let Some(p) = self
                .partial
                .as_mut()
                .filter(|p| p.message.channel == channel)
            else {
                return Ok(None);
            };
            if report[4] != p.sequence {
                self.partial = None;
                return Err((channel, ERR_INVALID_SEQ));
            }
            p.sequence += 1;
            p.last = now;
            let n = (p.length - p.message.data.len()).min(NEXT_DATA);
            p.message.data.extend_from_slice(&report[5..5 + n]);
        } else {
            let command = report[4] & 0x7F;
            if let Some(p) = &self.partial {
                if p.message.channel != channel {
                    return Err((channel, ERR_CHANNEL_BUSY));
                }
                self.partial = None;
                // Only INIT may start over in the middle of a message.
                if command != INIT {
                    return Err((channel, ERR_INVALID_SEQ));
                }
            }
            let length = usize::from(u16::from_be_bytes([report[5], report[6]]));
            if length > MAX_MESSAGE {
                return Err((channel, ERR_INVALID_LEN));
            }
            self.partial = Some(Partial {
                message: Message {
                    channel,
                    command,
                    data: report[7..7 + length.min(FIRST_DATA)].to_vec(),
                },
                length,
                sequence: 0,
                last: now,
            });
        }
        Ok(self
            .partial
            .take_if(|p| p.message.data.len() == p.length)
            .map(|p| p.message))
    }
}

/// A request the client is working on.
struct Operation {
    channel: u32,
    answer: Pin<Box<dyn Future<Output = Vec<u8>> + Send>>,
    cancel: Option<oneshot::Sender<()>>,
}

/// As many channels as programs may have at a time. The oldest one goes first.
const MAX_CHANNELS: usize = 256;

/// Answers the Mac's reports until `incoming` closes.
async fn serve(
    bridge: Bridge,
    mut incoming: mpsc::UnboundedReceiver<Event<Report>>,
    send: impl Fn(&Report),
    refused: impl Fn(&str),
) {
    let reply = |channel, command, data: &[u8]| {
        reports(channel, command, data).iter().for_each(&send);
    };
    let mut assembler = Assembler::default();
    let mut channels = 0u32;
    // Whose each one is.
    let mut owners = BTreeMap::<u32, u64>::new();
    let mut operation: Option<Operation> = None;
    let mut keepalive = tokio::time::interval(KEEPALIVE);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let (sender, report) = tokio::select! {
            event = incoming.recv() => match event {
                Some(Event::Report(sender, report)) => (sender, report),
                Some(Event::Confused) => {
                    refused("nobody can tell whose it is; all programs have to start over");
                    owners.clear();
                    operation = None;
                    assembler = Assembler::default();
                    continue;
                }
                None => return,
            },
            (channel, answer) = async {
                match operation.as_mut() {
                    Some(o) => (o.channel, o.answer.as_mut().await),
                    None => std::future::pending().await,
                }
            } => {
                operation = None;
                reply(channel, CBOR, &answer);
                continue;
            }
            _ = keepalive.tick() => {
                if let Some(o) = &operation {
                    reply(o.channel, KEEPALIVE_CMD, &[STATUS_USER_PRESENCE_NEEDED]);
                }
                continue;
            }
        };
        let channel = u32::from_be_bytes([report[0], report[1], report[2], report[3]]);
        // Without an answer, which the channel's own program would take for its.
        if owners.get(&channel).is_some_and(|owner| *owner != sender) {
            refused("the channel is another program's");
            continue;
        }
        let message = match assembler.feed(&report, Instant::now()) {
            Ok(Some(message)) => message,
            Ok(None) => continue,
            Err((channel, code)) => {
                reply(channel, ERROR, &[code]);
                continue;
            }
        };
        let Message {
            channel,
            command,
            data,
        } = message;
        let known = owners.contains_key(&channel);
        match command {
            INIT if data.len() != 8 => reply(channel, ERROR, &[ERR_INVALID_LEN]),
            INIT if channel == BROADCAST || known => {
                let assigned = if known {
                    // The channel starts over, whatever it was doing.
                    if operation.as_ref().is_some_and(|o| o.channel == channel) {
                        operation = None;
                    }
                    channel
                } else {
                    channels += 1;
                    owners.insert(channels, sender);
                    if owners.len() > MAX_CHANNELS {
                        owners.pop_first();
                    }
                    channels
                };
                let mut answer = data;
                answer.extend_from_slice(&assigned.to_be_bytes());
                // CTAPHID version 2, device version 1.0.0.
                answer.extend_from_slice(&[2, 1, 0, 0, CAPABILITIES]);
                reply(channel, INIT, &answer);
            }
            _ if !known => reply(channel, ERROR, &[ERR_INVALID_CHANNEL]),
            CANCEL => {
                // It has no answer of its own: the canceled request gets one.
                if let Some(o) = operation.as_mut().filter(|o| o.channel == channel) {
                    if let Some(cancel) = o.cancel.take() {
                        let _ = cancel.send(());
                    }
                }
            }
            _ if operation.is_some() => reply(channel, ERROR, &[ERR_CHANNEL_BUSY]),
            PING => reply(channel, PING, &data),
            CBOR if data.is_empty() => reply(channel, ERROR, &[ERR_INVALID_LEN]),
            CBOR => {
                let (cancel, canceled) = oneshot::channel();
                let bridge = bridge.clone();
                operation = Some(Operation {
                    channel,
                    answer: Box::pin(async move { answer(&bridge, &data, canceled).await }),
                    cancel: Some(cancel),
                });
            }
            _ => reply(channel, ERROR, &[ERR_INVALID_CMD]),
        }
    }
}

// ---------------------------------------------------------------------------
// CTAP2: requests and answers
// ---------------------------------------------------------------------------

const MAKE_CREDENTIAL: u8 = 0x01;
const GET_ASSERTION: u8 = 0x02;
const GET_INFO: u8 = 0x04;

const OK: u8 = 0x00;
const INVALID_COMMAND: u8 = 0x01;
const INVALID_CBOR: u8 = 0x12;
const MISSING_PARAMETER: u8 = 0x14;
const CREDENTIAL_EXCLUDED: u8 = 0x19;
const OPERATION_DENIED: u8 = 0x27;
const KEEPALIVE_CANCEL: u8 = 0x2D;
const NO_CREDENTIALS: u8 = 0x2E;
const USER_ACTION_TIMEOUT: u8 = 0x2F;

/// How long the client may take. The browser cancels sooner when its own time
/// is up, since CTAP doesn't carry the site's limit.
const PROMPT_TIMEOUT: Duration = Duration::from_secs(300);

type Map = BTreeMap<CborKey, CborValue>;

fn text(s: &str) -> CborValue {
    CborValue::Text(s.to_owned())
}

fn text_map(entries: &[(&str, CborValue)]) -> CborValue {
    CborValue::Map(
        entries
            .iter()
            .map(|(k, v)| (CborKey::text(*k), v.clone()))
            .collect(),
    )
}

async fn answer(bridge: &Bridge, message: &[u8], canceled: oneshot::Receiver<()>) -> Vec<u8> {
    let (command, body) = (message[0], &message[1..]);
    let create = match command {
        GET_INFO => return info(),
        MAKE_CREDENTIAL => true,
        GET_ASSERTION => false,
        _ => return vec![INVALID_COMMAND],
    };
    let id = random_id();
    let request = match request(create, body, id) {
        Ok(request) => request,
        Err(status) => return vec![status],
    };
    tracing::info!(create, "security key: asking the client");
    let result = bridge.ask(request, id, PROMPT_TIMEOUT, canceled).await;
    let answer = match &result {
        Ok(reply) => response(create, &reply.response),
        Err(refusal) => vec![refusal_status(*refusal)],
    };
    if answer[0] == OK {
        tracing::info!(create, "security key: the client answered");
    } else {
        let refusal = result.err();
        tracing::warn!(create, status = answer[0], ?refusal, "security key: failed");
    }
    answer
}

fn info() -> Vec<u8> {
    let yes = CborValue::Bool(true);
    let algorithm = |alg| {
        text_map(&[
            ("alg", CborValue::Negative(alg)),
            ("type", text("public-key")),
        ])
    };
    let fields = [
        (1, CborValue::Array(vec![text("FIDO_2_0")])),
        // No AAGUID: the client's authenticator puts its own in a registration.
        (3, CborValue::Bytes(vec![0; 16])),
        (
            4,
            text_map(&[("rk", yes.clone()), ("up", yes.clone()), ("uv", yes)]),
        ),
        (5, CborValue::Unsigned(MAX_MESSAGE as u64)),
        // High, so that browsers send a list whole. See `request`.
        (7, CborValue::Unsigned(64)),
        (8, CborValue::Unsigned(1023)),
        // As this key, and on the client's computer itself.
        (9, CborValue::Array(vec![text("usb"), text("internal")])),
        (10, CborValue::Array(vec![algorithm(-7), algorithm(-257)])),
    ];
    let map = fields
        .into_iter()
        .map(|(k, v)| (CborKey::Int(k), v))
        .collect();
    success(map)
}

fn success(map: Map) -> Vec<u8> {
    match encode_to_vec(&CborValue::Map(map)) {
        Ok(body) => [&[OK][..], &body].concat(),
        Err(_) => vec![INVALID_CBOR],
    }
}

/// The client's request for a CTAP one, or the status that answers it already.
fn request(create: bool, body: &[u8], cancellation: [u8; 16]) -> Result<RdpewaWebAuthnRequest, u8> {
    let mut map = decode_all(body)
        .and_then(CborValue::into_map)
        .map_err(|_| INVALID_CBOR)?;
    // Key numbers: hash, list, options, pinUvAuthParam; then what is passed on.
    let (hash, options, pin, kept) = if create {
        (1, 7, 8, 1..=5)
    } else {
        (2, 5, 6, 1..=3)
    };
    // An empty pinUvAuthParam asks for a touch and nothing else. There is
    // nothing to touch here, and browsers ignore this answer.
    if map.contains_key(&CborKey::Int(pin)) {
        return Err(USER_ACTION_TIMEOUT);
    }
    let options = map.remove(&CborKey::Int(options));
    let option = |name| {
        options
            .as_ref()
            .and_then(|o| o.as_map().ok())
            .and_then(|o| o.get(&CborKey::text(name)))
            .and_then(|v| v.as_bool().ok())
    };
    // up=false asks, without a prompt, whether the key knows one of the listed
    // credentials. Windows can't tell without its prompt. Safari sends this for
    // every list longer than one: on a bare success it goes on with the whole
    // list, so Windows decides; on "no credentials" it would drop a
    // registration's exclude list; on any other status it asks again forever.
    if !create && option("up") == Some(false) {
        return Err(OK);
    }
    let rp_id = if create {
        map.get(&CborKey::Int(2))
            .and_then(|v| v.as_map().ok())
            .and_then(|rp| rp.get(&CborKey::text("id")))
    } else {
        map.get(&CborKey::Int(1))
    }
    .and_then(|v| v.as_text().ok())
    .ok_or(MISSING_PARAMETER)?
    .to_owned();
    let hash_ok = map
        .get(&CborKey::Int(hash))
        .and_then(|v| v.as_bytes().ok())
        .is_some_and(|h| h.len() == 32);
    if !hash_ok || (create && !(3..=4).all(|k| map.contains_key(&CborKey::Int(k)))) {
        return Err(MISSING_PARAMETER);
    }
    map.retain(|k, _| matches!(k, CborKey::Int(k) if kept.contains(k)));
    let resident_key = create && option("rk") == Some(true);
    if resident_key {
        map.insert(CborKey::Int(7), text_map(&[("rk", CborValue::Bool(true))]));
    }
    Ok(RdpewaWebAuthnRequest {
        timeout_ms: PROMPT_TIMEOUT.as_millis() as u32,
        transaction_id: random_id(),
        // macOS gives a security key only the hash.
        client_data_json: Vec::new(),
        para: WebAuthnPara {
            attachment: Attachment::Any,
            attestation: Attestation::None,
            require_resident_key: resident_key,
            user_verification: if option("uv") == Some(true) {
                UserVerification::Required
            } else {
                UserVerification::Discouraged
            },
            cancellation_id: Some(cancellation.to_vec()),
            // The key isn't told the page's origin, only this.
            ui_origin: Some(format!("https://{rp_id}")),
            ..WebAuthnPara::default()
        },
        body: WebAuthnRequestBody {
            subcommand: if create {
                WebAuthnSubcommand::MakeCredential
            } else {
                WebAuthnSubcommand::GetAssertion
            },
            ctap_cbor: encode_to_vec(&CborValue::Map(map)).map_err(|_| INVALID_CBOR)?,
        },
        rp_id: Some(rp_id),
    })
}

/// The client's answer is CTAP already. Only its basic fields go on: the user
/// has picked the account on the client, so no count of further ones either.
fn response(create: bool, answer: &[u8]) -> Vec<u8> {
    match answer.split_first() {
        Some((&OK, body)) => {
            let kept = if create { 1..=3 } else { 1..=4 };
            match decode_all(body).and_then(CborValue::into_map) {
                Ok(mut map) => {
                    map.retain(|k, _| matches!(k, CborKey::Int(k) if kept.contains(k)));
                    success(map)
                }
                Err(_) => vec![INVALID_CBOR],
            }
        }
        Some((&status, _)) => vec![status],
        None => vec![OPERATION_DENIED],
    }
}

fn refusal_status(refusal: Refusal) -> u8 {
    match refusal {
        Refusal::Canceled | Refusal::Client(E_ABORT) => KEEPALIVE_CANCEL,
        Refusal::Client(0x8009_000F) => CREDENTIAL_EXCLUDED, // NTE_EXISTS
        Refusal::Client(0x8009_0011) => NO_CREDENTIALS,      // NTE_NOT_FOUND
        Refusal::Client(0x8007_05B4) => USER_ACTION_TIMEOUT, // ERROR_TIMEOUT
        Refusal::Gone | Refusal::Client(_) => OPERATION_DENIED,
    }
}

/// One report each way, on the FIDO usage page.
const DESCRIPTOR: [u8; 34] = [
    0x06, 0xD0, 0xF1, // usage page: FIDO alliance
    0x09, 0x01, // usage: authenticator
    0xA1, 0x01, // collection: application
    0x09, 0x20, 0x15, 0x00, 0x26, 0xFF, 0x00, // data in, 0 to 255
    0x75, 0x08, 0x95, 0x40, 0x81, 0x02, // 64 bytes
    0x09, 0x21, 0x15, 0x00, 0x26, 0xFF, 0x00, // data out, 0 to 255
    0x75, 0x08, 0x95, 0x40, 0x91, 0x02, // 64 bytes
    0xC0,
];

/// The key as macOS has it.
#[derive(Default)]
struct Plugged(OnceLock<Service>);

impl senders::Mac for Arc<Plugged> {
    fn clients(&self) -> Vec<Client> {
        self.0.get().map(Service::clients).unwrap_or_default()
    }

    fn process(&self, pid: i32) -> Option<Process> {
        crate::virtual_hid::process(pid)
    }
}

fn plug_in(
    events: mpsc::UnboundedSender<Event<Report>>,
) -> Option<(Device, Senders<Arc<Plugged>>)> {
    let description = Description {
        name: "Remote client's authenticator",
        product: 0x0001,
        report_descriptor: &DESCRIPTOR,
        usage: (0xF1D0, 0x01),
        display_uuid: None,
    };
    let plugged = Arc::new(Plugged::default());
    // SAFETY: getuid has no preconditions.
    let senders = Senders::new(Arc::clone(&plugged), unsafe { libc::getuid() });
    let receive = senders.receiver(move |event| drop(events.send(event))).ok()?;
    let received = move |report: Option<&[u8]>| receive(report.and_then(|r| r.try_into().ok()));
    // Before the first report can come.
    let device = Device::new(&description, received, |service| drop(plugged.0.set(service)))?;
    Some((device, senders))
}

/// Plugs the key in while a client with WebAuthn is connected.
pub async fn run(bridge: Bridge) {
    let mut active = bridge.active();
    let mut warned = false;
    loop {
        if active.wait_for(|active| *active).await.is_err() {
            return;
        }
        if !crate::console::on_console() {
            tokio::time::sleep(Duration::from_secs(1)).await;
            continue;
        }
        let (events, incoming) = mpsc::unbounded_channel();
        let Some((key, senders)) = plug_in(events) else {
            if !std::mem::replace(&mut warned, true) {
                tracing::warn!(
                    "security key: macOS refused it. The app needs the \
                     com.apple.developer.hid.virtual.device entitlement and Accessibility"
                );
            }
            // The user may be allowing Accessibility right now.
            tokio::time::sleep(RETRY).await;
            continue;
        };
        tracing::info!("security key: connected to macOS");
        tokio::select! {
            () = serve(bridge.clone(), incoming, |report| key.send(report), |why| senders.refused(why)) => {}
            () = look(&senders) => {}
            _ = active.wait_for(|active| !*active) => {}
            // It belongs to this person, and macOS shows it to whoever is on the screen.
            () = off_the_screen() => {}
        }
        tracing::info!("security key: removed from macOS");
    }
}

const RETRY: Duration = Duration::from_secs(30);

/// Often enough that no process ID comes round again in between: there are about 100,000.
const LOOK: Duration = Duration::from_secs(10);

async fn look<M: senders::Mac>(senders: &Senders<M>) {
    loop {
        tokio::time::sleep(LOOK).await;
        senders.look();
    }
}

async fn off_the_screen() {
    while crate::console::on_console() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
