//! `--webauthn`: websites and apps on the Mac use the client's authenticator
//! (Windows Hello, a security key) over the MS-RDPEWA channel.
//!
//! ```text
//! any browser or app -> macOS -> virtual security key (`security_key`) ----+
//!                         `-> passkey provider <-webauthn.sock-> server <--+
//! server <-WebAuthN_Channel-> mstsc -> Windows Hello
//! ```
//!
//! This is the channel's end, and the socket of the macOS passkey provider
//! (`packaging-kerberos/passkey-provider`). The socket carries one JSON object
//! per line. The server sends `{"type":"state","active":bool}` when a client
//! that can do WebAuthn comes or goes. macOS has checked the site against the
//! RP ID by then, and passes only the client data's hash along.
//! Every signature still needs the user's gesture on the client.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, URL_SAFE_NO_PAD};
use base64::engine::DecodePaddingMode;
use base64::Engine as _;
use ironrdp_rdpewa::pdu::{decode_all, encode_to_vec, CborKey, CborValue};
use ironrdp_rdpewa::{
    Attachment, Attestation, RdpewaServerRpc, RdpewaWebAuthnRequest, UserVerification,
    WebAuthnPara, WebAuthnRequestBody, WebAuthnResponsePayload, WebAuthnSubcommand, E_ABORT,
};
use ironrdp_server::{
    ConnectionHandler, ConnectionInfo, PostConnectionAction, ServerError, ServerEvent,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::{mpsc, oneshot, watch};

const SOCKET: &str = "webauthn.sock";
/// Longest line read from the socket.
const MAX_MESSAGE: usize = 1024 * 1024;
/// Waits before each try to reach the client's authenticator after it connects:
/// dynamic channels open a moment after the session starts.
const CONNECT_PROBES: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
const DISCONNECT_PROBES: [Duration; 2] = [Duration::ZERO, Duration::from_secs(3)];
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Ceremony time limits: what a site asks for is kept within these.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const TIMEOUT_RANGE_MS: (u64, u64) = (15_000, 600_000);

pub fn socket_path() -> Option<PathBuf> {
    crate::local_socket::app_support_path(SOCKET)
}

// ---------------------------------------------------------------------------
// WebAuthn JSON <-> CTAP
// ---------------------------------------------------------------------------

/// A failure as the page sees it: a DOMException name and message.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DomError {
    name: &'static str,
    message: String,
}

fn dom(name: &'static str, message: impl Into<String>) -> DomError {
    DomError {
        name,
        message: message.into(),
    }
}

fn invalid(e: anyhow::Error) -> DomError {
    dom("NotSupportedError", format!("{e:#}"))
}

/// The DOMException for an HRESULT of the Windows WebAuthn API.
fn hresult_error(hresult: u32) -> DomError {
    let name = match hresult {
        0x8009_000F => "InvalidStateError",               // NTE_EXISTS
        0x8009_0029 | 0x8000_4001 => "NotSupportedError", // NTE_NOT_SUPPORTED, E_NOTIMPL
        _ => "NotAllowedError",
    };
    dom(name, format!("the remote client reported {hresult:#010x}"))
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn unb64(v: &Value, what: &str) -> Result<Vec<u8>> {
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let s = v.as_str().with_context(|| format!("{what} is missing"))?;
    LENIENT
        .decode(s)
        .with_context(|| format!("{what} is not base64url"))
}

fn text(s: impl Into<String>) -> CborValue {
    CborValue::Text(s.into())
}

fn int(n: i64) -> CborValue {
    u64::try_from(n).map_or(CborValue::Negative(n), CborValue::Unsigned)
}

fn text_map(entries: Vec<(&str, CborValue)>) -> CborValue {
    CborValue::Map(
        entries
            .into_iter()
            .map(|(k, v)| (CborKey::text(k), v))
            .collect(),
    )
}

/// What is needed after the client answers, to build the page's result.
#[derive(Debug, Clone)]
struct Ceremony {
    create: bool,
    /// The site asked for no attestation: it gets none, as from a local browser.
    strip_attestation: bool,
    /// The only allowed credential; an authenticator may then leave it out.
    single_credential: Option<Vec<u8>>,
}

/// The passkey provider's request as an MS-RDPEWA request.
fn build_request(
    create: bool,
    options: &Value,
    cancellation_id: [u8; 16],
    transaction_id: [u8; 16],
) -> Result<(RdpewaWebAuthnRequest, Ceremony)> {
    let hash = unb64(&options["clientDataHash"], "clientDataHash")?;
    if hash.len() != 32 {
        bail!("clientDataHash is not a SHA-256 hash");
    }
    let hash = CborValue::Bytes(hash);
    let rp_id = if create {
        &options["rp"]["id"]
    } else {
        &options["rpId"]
    };
    let rp_id = rp_id.as_str().context("the RP ID is missing")?;

    let selection = &options["authenticatorSelection"];
    let user_verification = if create {
        &selection["userVerification"]
    } else {
        &options["userVerification"]
    };
    let mut para = WebAuthnPara {
        user_verification: match user_verification.as_str() {
            Some("required") => UserVerification::Required,
            Some("discouraged") => UserVerification::Discouraged,
            _ => UserVerification::Preferred,
        },
        cancellation_id: Some(cancellation_id.to_vec()),
        // Shown in the client's prompt.
        ui_origin: Some(format!("https://{rp_id}")),
        ..WebAuthnPara::default()
    };

    let mut ctap = BTreeMap::new();
    let mut single_credential = None;
    if create {
        let user = &options["user"];
        let params: Vec<CborValue> = options["pubKeyCredParams"]
            .as_array()
            .context("pubKeyCredParams is missing")?
            .iter()
            .filter_map(|p| p["alg"].as_i64())
            .map(|alg| text_map(vec![("alg", int(alg)), ("type", text("public-key"))]))
            .collect();
        if params.is_empty() {
            bail!("no key type was offered");
        }
        para.attachment = match selection["authenticatorAttachment"].as_str() {
            Some("platform") => Attachment::Platform,
            Some("cross-platform") => Attachment::CrossPlatform,
            _ => Attachment::Any,
        };
        para.attestation = match options["attestation"].as_str() {
            Some("direct" | "enterprise") => Attestation::Direct,
            Some("indirect") => Attestation::Indirect,
            _ => Attestation::None,
        };
        para.require_resident_key = match selection["residentKey"].as_str() {
            Some(rk) => rk == "required",
            None => selection["requireResidentKey"].as_bool().unwrap_or(false),
        };
        para.prefer_resident_key = selection["residentKey"].as_str() == Some("preferred");

        let name = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        ctap.insert(CborKey::Int(1), hash);
        ctap.insert(
            CborKey::Int(2),
            text_map(vec![
                ("id", text(rp_id)),
                ("name", text(name(&options["rp"]["name"]))),
            ]),
        );
        ctap.insert(
            CborKey::Int(3),
            text_map(vec![
                ("id", CborValue::Bytes(unb64(&user["id"], "user.id")?)),
                ("name", text(name(&user["name"]))),
                ("displayName", text(name(&user["displayName"]))),
            ]),
        );
        ctap.insert(CborKey::Int(4), CborValue::Array(params));
        let (_, excluded) = credentials(&options["excludeCredentials"])?;
        if !excluded.is_empty() {
            ctap.insert(CborKey::Int(5), CborValue::Array(excluded));
        }
        // "preferred" goes in the parameters only, where Windows can weigh it.
        if para.require_resident_key {
            ctap.insert(
                CborKey::Int(7),
                text_map(vec![("rk", CborValue::Bool(true))]),
            );
        }
    } else {
        ctap.insert(CborKey::Int(1), text(rp_id));
        ctap.insert(CborKey::Int(2), hash);
        let (mut ids, allowed) = credentials(&options["allowCredentials"])?;
        if ids.len() == 1 {
            single_credential = ids.pop();
        }
        if !allowed.is_empty() {
            ctap.insert(CborKey::Int(3), CborValue::Array(allowed));
        }
    }

    let ceremony = Ceremony {
        create,
        strip_attestation: para.attestation == Attestation::None,
        single_credential,
    };
    let request = RdpewaWebAuthnRequest {
        rp_id: Some(rp_id.to_owned()),
        timeout_ms: u32::try_from(timeout_ms(options)).unwrap_or(u32::MAX),
        transaction_id,
        client_data_json: Vec::new(),
        para,
        body: WebAuthnRequestBody {
            subcommand: if create {
                WebAuthnSubcommand::MakeCredential
            } else {
                WebAuthnSubcommand::GetAssertion
            },
            ctap_cbor: encode_to_vec(&CborValue::Map(ctap)).map_err(|e| anyhow!("{e}"))?,
        },
    };
    Ok((request, ceremony))
}

fn timeout_ms(options: &Value) -> u64 {
    options["timeout"]
        .as_f64()
        .map_or(DEFAULT_TIMEOUT_MS, |t| t as u64)
        .clamp(TIMEOUT_RANGE_MS.0, TIMEOUT_RANGE_MS.1)
}

/// A credential list as IDs and as CTAP descriptors.
fn credentials(list: &Value) -> Result<(Vec<Vec<u8>>, Vec<CborValue>)> {
    let mut ids = Vec::new();
    let mut descriptors = Vec::new();
    for c in list.as_array().into_iter().flatten() {
        let id = unb64(&c["id"], "credential id")?;
        descriptors.push(text_map(vec![
            ("id", CborValue::Bytes(id.clone())),
            ("type", text("public-key")),
        ]));
        ids.push(id);
    }
    Ok((ids, descriptors))
}

/// The client's answer as `PublicKeyCredential.toJSON()`.
fn build_credential(c: &Ceremony, reply: &WebAuthnResponsePayload) -> Result<Value, DomError> {
    let (&status, body) = reply
        .response
        .split_first()
        .ok_or_else(|| dom("NotAllowedError", "the remote client sent no answer"))?;
    if status != 0 {
        // 0x19: this authenticator already has one of the excluded credentials.
        let name = if status == 0x19 {
            "InvalidStateError"
        } else {
            "NotAllowedError"
        };
        return Err(dom(name, format!("authenticator status {status:#04x}")));
    }
    let bad = |e: &str| {
        dom(
            "UnknownError",
            format!("unreadable authenticator answer: {e}"),
        )
    };
    let map = decode_all(body)
        .and_then(CborValue::into_map)
        .map_err(|e| bad(&e.to_string()))?;
    let bytes = |key: i64| -> Result<Vec<u8>, DomError> {
        map.get(&CborKey::Int(key))
            .and_then(|v| v.as_bytes().ok())
            .map(<[u8]>::to_vec)
            .ok_or_else(|| bad(&format!("field {key} is missing")))
    };
    let info = &reply.device_info;
    let transports: Vec<&str> = [
        (0x01, "usb"),
        (0x02, "nfc"),
        (0x04, "ble"),
        (0x10, "internal"),
        (0x20, "hybrid"),
    ]
    .iter()
    .filter(|(bit, _)| info.transports & bit != 0)
    .map(|&(_, name)| name)
    .collect();
    let platform =
        transports == ["internal"] || (transports.is_empty() && info.provider_type == "Platform");
    let attachment = if platform {
        "platform"
    } else {
        "cross-platform"
    };
    let auth_data = bytes(2)?;

    let (id, response) = if c.create {
        let id = attested_id(&auth_data).map_err(|e| bad(&format!("{e:#}")))?;
        let (fmt, statement) = if c.strip_attestation {
            (text("none"), CborValue::Map(BTreeMap::new()))
        } else {
            let field = |k: i64| map.get(&CborKey::Int(k)).cloned();
            field(1)
                .zip(field(3))
                .ok_or_else(|| bad("the attestation is missing"))?
        };
        let object = encode_to_vec(&text_map(vec![
            ("fmt", fmt),
            ("attStmt", statement),
            ("authData", CborValue::Bytes(auth_data.clone())),
        ]))
        .map_err(|e| bad(&e.to_string()))?;
        let response = json!({"attestationObject": b64(&object)});
        (id, response)
    } else {
        let id = map
            .get(&CborKey::Int(1))
            .and_then(|v| v.as_map().ok())
            .and_then(|m| m.get(&CborKey::text("id")))
            .and_then(|v| v.as_bytes().ok())
            .map(<[u8]>::to_vec)
            .or_else(|| c.single_credential.clone())
            .ok_or_else(|| bad("the credential id is missing"))?;
        let mut response = json!({
            "authenticatorData": b64(&auth_data),
            "signature": b64(&bytes(3)?),
        });
        let user = map
            .get(&CborKey::Int(4))
            .and_then(|v| v.as_map().ok())
            .and_then(|m| m.get(&CborKey::text("id")))
            .and_then(|v| v.as_bytes().ok());
        if let Some(user) = user {
            response["userHandle"] = b64(user).into();
        }
        (id, response)
    };
    Ok(json!({
        "id": b64(&id),
        "rawId": b64(&id),
        "type": "public-key",
        "authenticatorAttachment": attachment,
        "response": response,
    }))
}

/// The new credential's ID in a registration's authenticator data: 32 bytes RP
/// ID hash, 1 flags, 4 counter, 16 AAGUID, 2 length, ID, public key.
fn attested_id(auth_data: &[u8]) -> Result<Vec<u8>> {
    const ID_AT: usize = 55;
    let length = auth_data.get(53..ID_AT).context("no credential data")?;
    let end = ID_AT + usize::from(u16::from_be_bytes([length[0], length[1]]));
    let id = auth_data.get(ID_AT..end).context("credential id cut short")?;
    Ok(id.to_vec())
}

// ---------------------------------------------------------------------------
// Server side
// ---------------------------------------------------------------------------

/// The server's end: opens channels to the live client, and knows whether the
/// client has WebAuthn.
#[derive(Clone)]
pub struct Bridge {
    /// Set once the server exists; its connection handlers are made earlier.
    events: Arc<OnceLock<mpsc::UnboundedSender<ServerEvent>>>,
    active: Arc<watch::Sender<bool>>,
    /// Counts probes, so an older one stops.
    probes: Arc<AtomicU64>,
    /// Counts sessions: a channel ID means nothing in the next one.
    sessions: Arc<AtomicU64>,
    runtime: tokio::runtime::Handle,
}

/// Why the client gave no result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// No session, or the client never answered.
    Gone,
    Canceled,
    /// The client's HRESULT.
    Client(u32),
}

/// Closes an RPC's channel when the RPC ends or is dropped.
struct OpenChannel {
    events: mpsc::UnboundedSender<ServerEvent>,
    id: oneshot::Receiver<u32>,
    abandoned: Arc<AtomicBool>,
    sessions: Arc<AtomicU64>,
    session: u64,
}

impl Drop for OpenChannel {
    fn drop(&mut self) {
        self.abandoned.store(true, Ordering::Relaxed);
        if let Ok(channel_id) = self.id.try_recv() {
            let (sessions, session) = (Arc::clone(&self.sessions), self.session);
            let _ = self.events.send(ServerEvent::CloseDynamicChannel {
                channel_id,
                is_current: Box::new(move || sessions.load(Ordering::Relaxed) == session),
            });
        }
    }
}

impl Bridge {
    /// Call from within the tokio runtime.
    pub fn new() -> Self {
        Self {
            events: Arc::default(),
            active: Arc::new(watch::channel(false).0),
            probes: Arc::default(),
            sessions: Arc::default(),
            runtime: tokio::runtime::Handle::current(),
        }
    }

    /// Runs one RPC on a channel of its own. `None` when the client never
    /// answered: no session, or it doesn't open the channel.
    async fn rpc<T: Send + 'static>(
        &self,
        wait: Duration,
        build: impl FnOnce(Box<dyn FnOnce(Result<T, u32>) + Send>) -> RdpewaServerRpc + Send + 'static,
    ) -> Option<Result<T, u32>> {
        let events = self.events.get()?.clone();
        let (done, answer) = oneshot::channel();
        let (id_tx, id) = oneshot::channel();
        let abandoned = Arc::new(AtomicBool::new(false));
        let stale = Arc::clone(&abandoned);
        let _channel = OpenChannel {
            events: events.clone(),
            id,
            abandoned,
            session: self.sessions.load(Ordering::Relaxed),
            sessions: Arc::clone(&self.sessions),
        };
        events
            .send(ServerEvent::CreateDynamicChannel(Box::new(move |id| {
                let _ = id_tx.send(id);
                Box::new(
                    build(Box::new(move |result| {
                        let _ = done.send(result);
                    }))
                    .with_start_guard(Box::new(move || !stale.load(Ordering::Relaxed))),
                )
            })))
            .ok()?;
        tokio::time::timeout(wait, answer).await.ok()?.ok()
    }

    /// Asks whether the client has a platform authenticator.
    async fn iuvpaa(&self) -> Option<Result<bool, u32>> {
        let transaction = random_id();
        self.rpc(PROBE_TIMEOUT, move |done| {
            RdpewaServerRpc::iuvpaa(transaction, done)
        })
        .await
    }

    /// Looks for a client with WebAuthn, at each of `waits` until one answers.
    fn probe(&self, waits: &'static [Duration]) {
        let probe = self.probes.fetch_add(1, Ordering::Relaxed) + 1;
        let bridge = self.clone();
        self.runtime.spawn(async move {
            for wait in waits {
                tokio::time::sleep(*wait).await;
                if bridge.probes.load(Ordering::Relaxed) != probe {
                    return;
                }
                let answer = bridge.iuvpaa().await;
                if bridge.probes.load(Ordering::Relaxed) != probe {
                    return;
                }
                match answer {
                    // An aborted channel: closed or refused, perhaps too early.
                    None | Some(Err(E_ABORT)) => {
                        bridge.active.send_replace(false);
                    }
                    Some(answer) => {
                        tracing::info!(
                            ?answer,
                            "WebAuthn: the client's authenticator is reachable"
                        );
                        bridge.active.send_replace(true);
                        return;
                    }
                }
            }
            tracing::info!(
                "WebAuthn: no client with WebAuthn; sites use the Mac's own passkeys"
            );
        });
    }

    /// Follows whether a client with WebAuthn is connected.
    pub(crate) fn active(&self) -> watch::Receiver<bool> {
        self.active.subscribe()
    }

    /// Sends one request to the client, and closes the client's prompt if
    /// `canceled` fires. `cancellation_id` is the one in the request.
    pub(crate) async fn ask(
        &self,
        request: RdpewaWebAuthnRequest,
        cancellation_id: [u8; 16],
        wait: Duration,
        canceled: oneshot::Receiver<()>,
    ) -> Result<WebAuthnResponsePayload, Refusal> {
        let rpc = self.rpc(wait, move |done| RdpewaServerRpc::webauthn(request, done));
        tokio::pin!(rpc);
        let answer = tokio::select! {
            answer = &mut rpc => answer,
            Ok(()) = canceled => {
                let transaction = random_id();
                self.rpc(PROBE_TIMEOUT, move |done| {
                    RdpewaServerRpc::cancel(cancellation_id, transaction, done)
                })
                .await;
                // Let the client close its prompt and answer before the channel goes.
                let _ = tokio::time::timeout(PROBE_TIMEOUT, &mut rpc).await;
                return Err(Refusal::Canceled);
            }
        };
        answer.ok_or(Refusal::Gone)?.map_err(Refusal::Client)
    }

    async fn ceremony(
        &self,
        create: bool,
        options: &Value,
        canceled: oneshot::Receiver<()>,
    ) -> Result<Value, DomError> {
        let cancellation_id = random_id();
        let (request, ceremony) =
            build_request(create, options, cancellation_id, random_id()).map_err(invalid)?;
        // Later than the client's own limit, so that normally it reports.
        let wait = Duration::from_millis(timeout_ms(options) + 5_000);
        tracing::info!(create, rp_id = ?request.rp_id, "WebAuthn: asking the client");
        let result = match self.ask(request, cancellation_id, wait, canceled).await {
            Ok(reply) => build_credential(&ceremony, &reply),
            Err(Refusal::Canceled) => return Err(dom("AbortError", "canceled")),
            Err(Refusal::Gone) => Err(dom("NotAllowedError", "the remote client did not answer")),
            Err(Refusal::Client(hresult)) => Err(hresult_error(hresult)),
        };
        match &result {
            Ok(_) => tracing::info!(create, "WebAuthn: the client answered"),
            Err(e) => tracing::warn!(create, error = ?e, "WebAuthn: failed"),
        }
        result
    }

    /// The way to the server, whose channels this opens.
    pub fn opens(&self, events: mpsc::UnboundedSender<ServerEvent>) {
        let _ = self.events.set(events);
    }

    /// A new session: looks for the client's authenticator.
    pub fn client_comes(&self) {
        self.sessions.fetch_add(1, Ordering::Relaxed);
        self.probe(&CONNECT_PROBES);
    }

    /// Serves the passkey provider until the process exits.
    pub async fn serve(self, events: mpsc::UnboundedSender<ServerEvent>, path: PathBuf) {
        self.opens(events);
        self.listen(path).await;
    }

    /// Ends only if there is no socket.
    pub async fn listen(self, path: PathBuf) {
        let listener = match crate::local_socket::bind_private(&path) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "WebAuthn: not listening");
                return;
            }
        };
        #[cfg(target_os = "macos")]
        let provider = crate::peer_signature::Provider::of_this_app();
        #[cfg(target_os = "macos")]
        if provider.is_none() {
            tracing::warn!("WebAuthn: this build has no developer signature, so any program of this user can use this socket");
        }
        tracing::info!(path = %path.display(), "WebAuthn: waiting for the passkey provider");
        loop {
            match listener.accept().await {
                Ok((sock, _)) if crate::local_socket::peer_allowed(&sock, false) => {
                    #[cfg(target_os = "macos")]
                    if provider.as_ref().is_some_and(|provider| !provider.is_peer(&sock)) {
                        tracing::warn!("WebAuthn: refusing a program that is not the passkey provider");
                        continue;
                    }
                    tokio::spawn(self.clone().serve_provider(sock));
                }
                Ok(_) => tracing::debug!("WebAuthn: refusing a connection from another user"),
                Err(e) => {
                    tracing::debug!(error = %e, "WebAuthn: accept error");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }

    async fn serve_provider(self, sock: tokio::net::UnixStream) {
        let (read, mut write) = sock.into_split();
        let mut read = tokio::io::BufReader::new(read);
        let (out, mut outgoing) = mpsc::unbounded_channel::<Value>();
        let mut active = self.active.subscribe();
        let state = out.clone();
        let states = tokio::spawn(async move {
            loop {
                let now = *active.borrow_and_update();
                if state.send(json!({"type": "state", "active": now})).is_err()
                    || active.changed().await.is_err()
                {
                    return;
                }
            }
        });
        let writer = tokio::spawn(async move {
            while let Some(message) = outgoing.recv().await {
                if write
                    .write_all(format!("{message}\n").as_bytes())
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        // Dropping an entry leaves its ceremony running; sending cancels it.
        let mut cancels: BTreeMap<i64, oneshot::Sender<()>> = BTreeMap::new();
        loop {
            let mut line = String::new();
            let mut limited = (&mut read).take(MAX_MESSAGE as u64);
            match limited.read_line(&mut line).await {
                Ok(n) if n > 0 && line.ends_with('\n') => {}
                _ => break,
            }
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                break;
            };
            let Some(id) = message["id"].as_i64() else {
                continue;
            };
            let kind = message["type"].as_str().unwrap_or_default().to_owned();
            if kind == "cancel" {
                if let Some(cancel) = cancels.remove(&id) {
                    let _ = cancel.send(());
                }
                continue;
            }
            cancels.retain(|_, c| !c.is_closed());
            let (cancel, canceled) = oneshot::channel();
            cancels.insert(id, cancel);
            let (bridge, out) = (self.clone(), out.clone());
            tokio::spawn(async move {
                let result = match kind.as_str() {
                    "create" | "get" => {
                        bridge
                            .ceremony(kind == "create", &message["options"], canceled)
                            .await
                    }
                    _ => Err(dom("NotSupportedError", "unknown request")),
                };
                let _ = out.send(match result {
                    Ok(v) => json!({"type": "result", "id": id, "result": v}),
                    Err(e) => json!({"type": "result", "id": id,
                        "error": {"name": e.name, "message": e.message}}),
                });
            });
        }
        // The provider is gone: nobody is left to use an open prompt's answer.
        for (_, cancel) in cancels {
            let _ = cancel.send(());
        }
        states.abort();
        drop(out);
        let _ = writer.await;
    }
}

pub(crate) fn random_id() -> [u8; 16] {
    let mut id = [0; 16];
    getrandom::getrandom(&mut id).expect("the system has random numbers");
    id
}

/// Tells the bridge about sessions.
pub struct WebAuthnHook(pub Bridge);

impl ConnectionHandler for WebAuthnHook {
    fn on_connection_info(&mut self, _info: &ConnectionInfo) {
        self.0.client_comes();
    }

    /// Also runs for a connection that never became the session, so it looks
    /// again instead of assuming that the session is gone.
    fn on_disconnected(
        &mut self,
        _peer: std::net::SocketAddr,
        _duration: Duration,
        _error: Option<&ServerError>,
    ) -> PostConnectionAction {
        self.0.probe(&DISCONNECT_PROBES);
        PostConnectionAction::Continue
    }
}

#[cfg(test)]
#[path = "webauthn_tests.rs"]
mod tests;

#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use tests::{client as test_client, fake_client as test_answer};
