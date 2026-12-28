use super::*;
use ironrdp_core::encode_vec;
use ironrdp_rdpewa::{DeviceInfo, RdpewaRequest, RdpewaResponse, RpcCommand, S_OK};

fn options(create: bool) -> Value {
    let ext = json!({"credProps": true, "remoteDesktopClientOverride":
        {"origin": "https://login.example.com", "sameOriginWithAncestors": true}});
    if create {
        json!({
            "attestation": "none", "challenge": "AAEC", "excludeCredentials": [{"id": "CQk", "type": "public-key"}],
            "authenticatorSelection": {"residentKey": "required", "userVerification": "required", "authenticatorAttachment": "platform"},
            "pubKeyCredParams": [{"alg": -7, "type": "public-key"}, {"alg": -257, "type": "public-key"}],
            "rp": {"id": "example.com", "name": "Example"},
            "user": {"id": "AQI", "name": "u", "displayName": "U"}, "extensions": ext,
        })
    } else {
        json!({"allowCredentials": [{"id": "CQk", "type": "public-key", "transports": ["internal"]}],
            "challenge": "AAEC", "rpId": "example.com", "userVerification": "preferred", "extensions": ext})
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
fn fake_client(request: &[u8]) -> Vec<u8> {
    let request = RdpewaRequest::decode(request).unwrap();
    if request.command != RpcCommand::WebAuthn {
        // "no" lets a browser test tell this answer from the Mac's own.
        let no = std::env::var_os("FAKE_UVPAA_NO").is_some();
        return RdpewaResponse::with_u32(S_OK, u32::from(!no)).to_bytes();
    }
    let body = request.webauthn_body().unwrap();
    let ctap = decode_all(&body.ctap_cbor).unwrap().into_map().unwrap();
    let rp_id = request.rp_id.unwrap();
    // A security key's request has the hash alone.
    let hash = match request.client_data_json {
        Some(json) => CborValue::Bytes(Sha256::digest(json).to_vec()),
        None => CborValue::Bytes(vec![7; 32]),
    };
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

struct Browser {
    read: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
    write: tokio::net::unix::OwnedWriteHalf,
}

impl Browser {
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
) -> (Bridge, Browser, Arc<std::sync::Mutex<Vec<String>>>) {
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
    (bridge, Browser { read, write }, log)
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
    assert_eq!(
        String::from_utf8(request.client_data_json.clone()).unwrap(),
        r#"{"type":"webauthn.create","challenge":"AAEC","origin":"https://login.example.com","crossOrigin":false}"#
    );
    assert_eq!(request.rp_id.as_deref(), Some("example.com"));
    assert_eq!(request.para.attachment, Attachment::Platform);
    assert_eq!(request.para.user_verification, UserVerification::Required);
    assert!(request.para.require_resident_key && !request.para.prefer_resident_key);
    assert!(ceremony.strip_attestation && ceremony.cred_props);
    let ctap = decode_all(&request.body.ctap_cbor)
        .unwrap()
        .into_map()
        .unwrap();
    let keys: Vec<_> = ctap.keys().cloned().collect();
    assert_eq!(keys, [1, 2, 3, 4, 5, 7].map(CborKey::Int));
    assert_eq!(ctap[&CborKey::Int(4)].as_array().unwrap().len(), 2);
}

#[test]
fn a_request_without_the_browsers_origin_is_refused() {
    let mut o = options(false);
    o["extensions"] = json!({});
    assert!(build_request(false, &o, [1; 16], [2; 16]).is_err());
}

#[test]
fn an_embedded_page_is_marked_cross_origin() {
    let mut o = options(false);
    o["extensions"]["remoteDesktopClientOverride"]["sameOriginWithAncestors"] = false.into();
    let (request, _) = build_request(false, &o, [1; 16], [2; 16]).unwrap();
    assert!(String::from_utf8(request.client_data_json)
        .unwrap()
        .ends_with(r#""crossOrigin":true}"#));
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

/// The DER built here must be what OpenSSL reads as the same key.
#[test]
fn public_keys_are_valid_der() {
    let openssl = |spki: &[u8], args: &[&str]| {
        use std::io::Write as _;
        let mut child = std::process::Command::new("/usr/bin/openssl")
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(spki).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().to_lowercase()
    };
    let key = AttestedKey::parse(&auth_data("e", &[9, 9], &es256_key())).unwrap();
    assert_eq!((key.id.as_slice(), key.algorithm), (&[9, 9][..], -7));
    let text = openssl(
        &key.spki.unwrap(),
        &["ec", "-pubin", "-inform", "DER", "-noout", "-text"],
    );
    assert!(
        text.replace([':', ' ', '\n'], "")
            .contains(&format!("04{GX}{GY}")),
        "{text}"
    );

    let mut n = vec![0xC3; 256];
    n[255] = 0x01;
    let rsa = cbor_map(vec![
        (1, int(3)),
        (3, int(-257)),
        (-1, CborValue::Bytes(n.clone())),
        (-2, CborValue::Bytes(vec![1, 0, 1])),
    ]);
    let key = AttestedKey::parse(&auth_data("e", &[9, 9], &rsa)).unwrap();
    let modulus = openssl(
        &key.spki.unwrap(),
        &["rsa", "-pubin", "-inform", "DER", "-noout", "-modulus"],
    );
    assert_eq!(modulus.trim(), format!("modulus={}01", "c3".repeat(255)));
}

#[tokio::test]
async fn a_browser_registers_and_signs_in() {
    let (bridge, mut browser, log) = session("ok", true).await;
    assert_eq!(
        browser.next().await,
        json!({"type": "state", "active": false})
    );
    bridge.probe(&[Duration::ZERO]);
    assert_eq!(
        browser.next().await,
        json!({"type": "state", "active": true})
    );

    browser
        .send(json!({"type": "create", "id": -5, "options": options(true)}))
        .await;
    let created = browser.next().await;
    assert_eq!(created["id"], -5);
    let r = &created["result"];
    assert_eq!(
        (&r["id"], &r["authenticatorAttachment"]),
        (&json!("CQk"), &json!("platform"))
    );
    assert_eq!(
        r["clientExtensionResults"],
        json!({"credProps": {"rk": true}})
    );
    let object = decode_all(&unb64(&r["response"]["attestationObject"], "o").unwrap())
        .unwrap()
        .into_map()
        .unwrap();
    assert_eq!(object[&CborKey::text("fmt")], text("none"));

    browser
        .send(json!({"type": "get", "id": 6, "options": options(false)}))
        .await;
    let got = browser.next().await;
    assert_eq!(
        (
            &got["result"]["id"],
            &got["result"]["response"]["userHandle"]
        ),
        (&json!("CQk"), &json!("AQI"))
    );

    browser.send(json!({"type": "uvpaa", "id": 7})).await;
    assert_eq!(
        browser.next().await,
        json!({"type": "result", "id": 7, "result": true})
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let log = log.lock().unwrap();
    assert_eq!(log.iter().filter(|l| *l == "closed").count(), 4, "{log:?}");
}

#[tokio::test]
async fn canceling_closes_the_clients_prompt() {
    let (_bridge, mut browser, log) = session("cancel", false).await;
    browser.next().await;
    browser
        .send(json!({"type": "get", "id": 1, "options": options(false)}))
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    browser.send(json!({"type": "cancel", "id": 1})).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(*log.lock().unwrap(), ["WebAuthn", "CancelCurOp", "closed"]);
}

#[tokio::test]
async fn without_a_session_the_page_gets_an_error() {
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

#[tokio::test]
async fn the_native_host_relays_both_ways() {
    let path = PathBuf::from(format!("/tmp/macrdp-wa-relay-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let listener = crate::local_socket::bind_private(&path).unwrap();
    let (mut to_host, stdin) = tokio::io::duplex(4096);
    let (stdout, mut from_host) = tokio::io::duplex(4096);
    let host = tokio::spawn(relay(stdin, stdout, path.clone()));
    let (sock, _) = listener.accept().await.unwrap();
    let _ = std::fs::remove_file(&path);
    let (read, mut write) = sock.into_split();
    send_native(&mut to_host, br#"{"id":1}"#).await.unwrap();
    let mut line = String::new();
    tokio::io::BufReader::new(read)
        .read_line(&mut line)
        .await
        .unwrap();
    assert_eq!(line, "{\"id\":1}\n");
    write.write_all(b"{\"ok\":1}\n").await.unwrap();
    let mut got = [0; 12];
    from_host.read_exact(&mut got).await.unwrap();
    assert_eq!(&got[4..], br#"{"ok":1}"#);
    drop(to_host);
    assert_eq!(host.await.unwrap(), 0);
}

#[test]
fn edge_is_told_which_program_to_run() {
    let dir = std::env::temp_dir().join(format!("macrdp-host-{}", std::process::id()));
    let exe = std::path::Path::new("/Applications/Some.app/Contents/MacOS/macrdp");
    write_native_host(&dir, exe).unwrap();
    let file = dir.join(format!("{NATIVE_HOST}.json"));
    let manifest: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(manifest["path"], exe.to_str().unwrap());
    let script = include_str!("../packaging-kerberos/edge-extension/background.js");
    assert!(script.contains(&format!("HOST = {}", manifest["name"])));
    // An unchanged file is left alone.
    let written = std::fs::metadata(&file).unwrap().modified().unwrap();
    write_native_host(&dir, exe).unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), written);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Not a test: serves the real socket path with the fake client, so that a real
/// browser can be tried without a Windows computer. Set HOME to a scratch folder.
#[tokio::test]
#[ignore]
async fn fake_server_for_a_browser() {
    let (events, rx) = mpsc::unbounded_channel();
    tokio::spawn(fake_session(rx, true, Arc::default()));
    let bridge = Bridge::new();
    bridge.probe(&CONNECT_PROBES);
    let serve = bridge.serve(events, socket_path().unwrap());
    let _ = tokio::time::timeout(Duration::from_secs(45), serve).await;
}

#[test]
fn a_hash_only_request_leaves_out_the_client_data() {
    for create in [true, false] {
        let mut options = options(create);
        options["extensions"] = json!({});
        options["clientDataHash"] = json!(b64(&[7; 32]));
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
