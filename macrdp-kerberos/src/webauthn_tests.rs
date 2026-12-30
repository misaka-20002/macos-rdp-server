use super::*;
use sha2::{Digest as _, Sha256};
use ironrdp_core::encode_vec;
use ironrdp_rdpewa::{DeviceInfo, RdpewaRequest, RdpewaResponse, RpcCommand, S_OK};

fn options(create: bool) -> Value {
    let hash = b64(&[7; 32]);
    if create {
        json!({
            "attestation": "none", "clientDataHash": hash, "excludeCredentials": [{"id": "CQk", "type": "public-key"}],
            "authenticatorSelection": {"residentKey": "required", "userVerification": "required", "authenticatorAttachment": "platform"},
            "pubKeyCredParams": [{"alg": -7, "type": "public-key"}, {"alg": -257, "type": "public-key"}],
            "rp": {"id": "example.com", "name": "Example"},
            "user": {"id": "AQI", "name": "u", "displayName": "U"},
        })
    } else {
        json!({"allowCredentials": [{"id": "CQk", "type": "public-key", "transports": ["internal"]}],
            "clientDataHash": hash, "rpId": "example.com", "userVerification": "preferred"})
    }
}

const GX: &str = "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296";
const GY: &str = "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5";

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

fn cbor_map(entries: Vec<(i64, CborValue)>) -> CborValue {
    CborValue::Map(
        entries
            .into_iter()
            .map(|(k, v)| (CborKey::Int(k), v))
            .collect(),
    )
}

fn es256_key() -> CborValue {
    cbor_map(vec![
        (1, int(2)),
        (3, int(-7)),
        (-1, int(1)),
        (-2, CborValue::Bytes(hex(GX))),
        (-3, CborValue::Bytes(hex(GY))),
    ])
}

fn auth_data(rp_id: &str, id: &[u8], key: &CborValue) -> Vec<u8> {
    let mut data = Sha256::digest(rp_id.as_bytes()).to_vec();
    data.extend_from_slice(&[0x45, 0, 0, 0, 0]);
    data.extend_from_slice(&[0xAB; 16]);
    data.extend_from_slice(&(id.len() as u16).to_be_bytes());
    data.extend_from_slice(id);
    data.extend_from_slice(&encode_to_vec(key).unwrap());
    data
}

/// What a Windows client would answer to one request on the channel.
pub(crate) fn fake_client(request: &[u8]) -> Vec<u8> {
    let request = RdpewaRequest::decode(request).unwrap();
    if request.command != RpcCommand::WebAuthn {
        return RdpewaResponse::with_u32(S_OK, 1).to_bytes();
    }
    let body = request.webauthn_body().unwrap();
    let ctap = decode_all(&body.ctap_cbor).unwrap().into_map().unwrap();
    let rp_id = request.rp_id.unwrap();
    // Requests have the client data's hash alone.
    assert!(request.client_data_json.is_none());
    let hash = CborValue::Bytes(vec![7; 32]);
    let answer = if body.subcommand == WebAuthnSubcommand::MakeCredential {
        assert_eq!(ctap[&CborKey::Int(1)], hash);
        cbor_map(vec![
            (1, text("packed")),
            (
                2,
                CborValue::Bytes(auth_data(&rp_id, &[9, 9], &es256_key())),
            ),
            (
                3,
                text_map(vec![("alg", int(-7)), ("sig", CborValue::Bytes(vec![1]))]),
            ),
        ])
    } else {
        assert_eq!(ctap[&CborKey::Int(2)], hash);
        let mut data = Sha256::digest(rp_id.as_bytes()).to_vec();
        data.extend_from_slice(&[0x05, 0, 0, 0, 1]);
        cbor_map(vec![
            (
                1,
                text_map(vec![
                    ("id", CborValue::Bytes(vec![9, 9])),
                    ("type", text("public-key")),
                ]),
            ),
            (2, CborValue::Bytes(data)),
            (3, CborValue::Bytes(vec![0x30, 0x00])),
            (4, text_map(vec![("id", CborValue::Bytes(vec![1, 2]))])),
        ])
    };
    let payload = WebAuthnResponsePayload {
        device_info: DeviceInfo {
            transports: 0x10,
            resident_key: Some(true),
            ..DeviceInfo::default()
        },
        status: 0,
        response: ironrdp_rdpewa::pdu::encode_ctap_response(0, &answer).unwrap(),
    };
    RdpewaResponse::with_payload(S_OK, payload.encode().unwrap()).to_bytes()
}

/// Stands in for the server's event loop with a client on the other side.
/// `answer` false: the client opens the channel, and leaves the prompt open.
async fn fake_session(
    mut events: mpsc::UnboundedReceiver<ServerEvent>,
    answer: bool,
    log: Arc<std::sync::Mutex<Vec<String>>>,
) {
    let mut open = BTreeMap::new();
    let mut next = 1;
    while let Some(event) = events.recv().await {
        match event {
            ServerEvent::CreateDynamicChannel(build) => {
                let mut channel = build(next);
                for message in channel.start(next).unwrap() {
                    let request = encode_vec(message.as_ref()).unwrap();
                    let command = RdpewaRequest::decode(&request).unwrap().command;
                    log.lock().unwrap().push(format!("{command:?}"));
                    if answer || command != RpcCommand::WebAuthn {
                        channel.process(next, &fake_client(&request)).unwrap();
                    }
                }
                open.insert(next, channel);
                next += 1;
            }
            ServerEvent::CloseDynamicChannel {
                channel_id,
                is_current,
            } => {
                assert!(is_current());
                assert!(open.remove(&channel_id).is_some());
                log.lock().unwrap().push("closed".to_owned());
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

struct Provider {
    read: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
    write: tokio::net::unix::OwnedWriteHalf,
}

impl Provider {
    async fn send(&mut self, v: Value) {
        self.write
            .write_all(format!("{v}\n").as_bytes())
            .await
            .unwrap();
    }
    async fn next(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.read.next_line()).await;
        serde_json::from_str(&line.unwrap().unwrap().unwrap()).unwrap()
    }
}

async fn session(
    name: &str,
    answer: bool,
) -> (Bridge, Provider, Arc<std::sync::Mutex<Vec<String>>>) {
    let path = PathBuf::from(format!("/tmp/macrdp-wa-{name}-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let (events, rx) = mpsc::unbounded_channel();
    let log = Arc::default();
    tokio::spawn(fake_session(rx, answer, Arc::clone(&log)));
    let bridge = Bridge::new();
    tokio::spawn(bridge.clone().serve(events, path.clone()));
    let sock = loop {
        if let Ok(s) = tokio::net::UnixStream::connect(&path).await {
            break s;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let _ = std::fs::remove_file(&path);
    let (read, write) = sock.into_split();
    let read = tokio::io::BufReader::new(read).lines();
    (bridge, Provider { read, write }, log)
}

/// A bridge to a fake client, and what the client was asked.
pub(crate) fn client(answer: bool) -> (Bridge, Arc<std::sync::Mutex<Vec<String>>>) {
    let (events, rx) = mpsc::unbounded_channel();
    let log = Arc::default();
    tokio::spawn(fake_session(rx, answer, Arc::clone(&log)));
    let bridge = Bridge::new();
    bridge.events.set(events).unwrap();
    (bridge, log)
}

#[test]
fn a_registration_becomes_an_rdpewa_request() {
    let (request, ceremony) = build_request(true, &options(true), [1; 16], [2; 16]).unwrap();
    assert_eq!(request.rp_id.as_deref(), Some("example.com"));
    assert_eq!(request.para.attachment, Attachment::Platform);
    assert_eq!(request.para.user_verification, UserVerification::Required);
    assert!(request.para.require_resident_key && !request.para.prefer_resident_key);
    assert!(ceremony.strip_attestation);
    let ctap = decode_all(&request.body.ctap_cbor)
        .unwrap()
        .into_map()
        .unwrap();
    let keys: Vec<_> = ctap.keys().cloned().collect();
    assert_eq!(keys, [1, 2, 3, 4, 5, 7].map(CborKey::Int));
    assert_eq!(ctap[&CborKey::Int(4)].as_array().unwrap().len(), 2);
}

#[test]
fn authenticator_errors_become_dom_exceptions() {
    let (_, c) = build_request(true, &options(true), [1; 16], [2; 16]).unwrap();
    let reply = |response: Vec<u8>| WebAuthnResponsePayload {
        device_info: DeviceInfo::default(),
        status: 0,
        response,
    };
    assert_eq!(
        build_credential(&c, &reply(vec![0x19])).unwrap_err().name,
        "InvalidStateError"
    );
    assert_eq!(
        build_credential(&c, &reply(vec![0x27])).unwrap_err().name,
        "NotAllowedError"
    );
    assert_eq!(
        build_credential(&c, &reply(vec![0, 0xFF]))
            .unwrap_err()
            .name,
        "UnknownError"
    );
    assert_eq!(hresult_error(0x8009_000F).name, "InvalidStateError");
}

#[test]
fn a_cut_off_registration_has_no_id() {
    let data = auth_data("e", &[9, 9], &es256_key());
    assert_eq!(attested_id(&data).unwrap(), [9, 9]);
    for len in 0..57 {
        assert!(attested_id(&data[..len]).is_err(), "{len}");
    }
}

#[tokio::test]
async fn the_provider_registers_and_signs_in() {
    let (bridge, mut provider, log) = session("ok", true).await;
    assert_eq!(
        provider.next().await,
        json!({"type": "state", "active": false})
    );
    bridge.probe(&[Duration::ZERO]);
    assert_eq!(
        provider.next().await,
        json!({"type": "state", "active": true})
    );

    provider
        .send(json!({"type": "create", "id": -5, "options": options(true)}))
        .await;
    let created = provider.next().await;
    assert_eq!(created["id"], -5);
    let r = &created["result"];
    assert_eq!(
        (&r["id"], &r["authenticatorAttachment"]),
        (&json!("CQk"), &json!("platform"))
    );
    let object = decode_all(&unb64(&r["response"]["attestationObject"], "o").unwrap())
        .unwrap()
        .into_map()
        .unwrap();
    assert_eq!(object[&CborKey::text("fmt")], text("none"));

    provider
        .send(json!({"type": "get", "id": 6, "options": options(false)}))
        .await;
    let got = provider.next().await;
    assert_eq!(
        (
            &got["result"]["id"],
            &got["result"]["response"]["userHandle"]
        ),
        (&json!("CQk"), &json!("AQI"))
    );

    tokio::time::sleep(Duration::from_millis(50)).await;
    let log = log.lock().unwrap();
    assert_eq!(log.iter().filter(|l| *l == "closed").count(), 3, "{log:?}");
}

#[tokio::test]
async fn canceling_closes_the_clients_prompt() {
    let (_bridge, mut provider, log) = session("cancel", false).await;
    provider.next().await;
    provider
        .send(json!({"type": "get", "id": 1, "options": options(false)}))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    provider.send(json!({"type": "cancel", "id": 1})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(*log.lock().unwrap(), ["WebAuthn", "CancelCurOp", "closed"]);
}

#[tokio::test]
async fn without_a_session_the_provider_gets_an_error() {
    let (events, rx) = mpsc::unbounded_channel();
    // As the server does between connections: the request is dropped.
    tokio::spawn(async move {
        let mut rx = rx;
        while rx.recv().await.is_some() {}
    });
    let bridge = Bridge::new();
    bridge.events.set(events).unwrap();
    let (_keep, canceled) = oneshot::channel();
    let error = bridge
        .ceremony(false, &options(false), canceled)
        .await
        .unwrap_err();
    assert_eq!(error.name, "NotAllowedError");
}

#[test]
fn a_hash_only_request_leaves_out_the_client_data() {
    for create in [true, false] {
        let mut options = options(create);
        let (request, _) = build_request(create, &options, [1; 16], [2; 16]).unwrap();
        assert!(request.client_data_json.is_empty());
        assert_eq!(
            request.para.ui_origin.as_deref(),
            Some("https://example.com")
        );
        let ctap = decode_all(&request.body.ctap_cbor)
            .unwrap()
            .into_map()
            .unwrap();
        let key = if create { 1 } else { 2 };
        assert_eq!(ctap[&CborKey::Int(key)], CborValue::Bytes(vec![7; 32]));

        options["clientDataHash"] = json!(b64(&[7; 31]));
        assert!(build_request(create, &options, [1; 16], [2; 16]).is_err());
    }
}
