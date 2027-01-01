use super::*;
use crate::webauthn::test_client;

fn int_map(entries: Vec<(i64, CborValue)>) -> CborValue {
    CborValue::Map(
        entries
            .into_iter()
            .map(|(k, v)| (CborKey::Int(k), v))
            .collect(),
    )
}

fn body(entries: Vec<(i64, CborValue)>) -> Vec<u8> {
    encode_to_vec(&int_map(entries)).unwrap()
}

fn credential(id: &[u8]) -> CborValue {
    text_map(&[
        ("id", CborValue::Bytes(id.to_vec())),
        ("type", text("public-key")),
    ])
}

fn options(entries: &[(&str, bool)]) -> CborValue {
    let entries: Vec<_> = entries
        .iter()
        .map(|&(k, v)| (k, CborValue::Bool(v)))
        .collect();
    text_map(&entries)
}

fn hash() -> CborValue {
    CborValue::Bytes(vec![7; 32])
}

fn registration(extra: Vec<(i64, CborValue)>) -> Vec<u8> {
    let mut entries = vec![
        (1, hash()),
        (
            2,
            text_map(&[("id", text("example.com")), ("name", text("Example"))]),
        ),
        (
            3,
            text_map(&[("id", CborValue::Bytes(vec![1, 2])), ("name", text("u"))]),
        ),
        (
            4,
            CborValue::Array(vec![text_map(&[
                ("alg", CborValue::Negative(-7)),
                ("type", text("public-key")),
            ])]),
        ),
    ];
    entries.extend(extra);
    body(entries)
}

fn sign_in(extra: Vec<(i64, CborValue)>) -> Vec<u8> {
    let mut entries = vec![
        (1, text("example.com")),
        (2, hash()),
        (3, CborValue::Array(vec![credential(&[9, 9])])),
    ];
    entries.extend(extra);
    body(entries)
}

#[test]
fn messages_survive_the_reports() {
    for length in [0, 1, 57, 58, 116, 117, 2000, MAX_MESSAGE] {
        let data: Vec<u8> = (0..length).map(|i| i as u8).collect();
        let mut assembler = Assembler::default();
        let mut reports = reports(5, CBOR, &data);
        let last = reports.pop().unwrap();
        for report in &reports {
            assert_eq!(assembler.feed(report, Instant::now()), Ok(None));
        }
        let message = assembler.feed(&last, Instant::now()).unwrap().unwrap();
        assert_eq!((message.channel, message.command), (5, CBOR));
        assert_eq!(message.data, data, "{length}");
    }
}

#[test]
fn broken_messages_are_refused() {
    let now = Instant::now();
    let long = reports(5, CBOR, &[1; 200]);
    let feed = |a: &mut Assembler, r: &Report| a.feed(r, now);

    let mut a = Assembler::default();
    assert_eq!(feed(&mut a, &long[1]), Ok(None)); // nobody waits for it
    assert_eq!(feed(&mut a, &long[0]), Ok(None));
    assert_eq!(
        feed(&mut a, &reports(6, PING, &[])[0]),
        Err((6, ERR_CHANNEL_BUSY))
    );
    assert_eq!(feed(&mut a, &long[2]), Err((5, ERR_INVALID_SEQ)));
    assert_eq!(feed(&mut a, &long[1]), Ok(None)); // dropped

    // INIT starts over; anything else in the middle is an error.
    feed(&mut a, &long[0]).unwrap();
    assert!(feed(&mut a, &reports(5, INIT, &[0; 8])[0])
        .unwrap()
        .is_some());
    feed(&mut a, &long[0]).unwrap();
    assert_eq!(feed(&mut a, &long[0]), Err((5, ERR_INVALID_SEQ)));

    // One that stalled no longer blocks the others.
    feed(&mut a, &long[0]).unwrap();
    let later = now + MESSAGE_TIMEOUT * 2;
    assert!(a.feed(&reports(6, PING, &[])[0], later).unwrap().is_some());

    let mut too_long = reports(5, CBOR, &[])[0];
    too_long[5..7].copy_from_slice(&(MAX_MESSAGE as u16 + 1).to_be_bytes());
    assert_eq!(feed(&mut a, &too_long), Err((5, ERR_INVALID_LEN)));
}

#[test]
fn a_registration_goes_to_the_client() {
    let body = registration(vec![
        (5, CborValue::Array(vec![credential(&[3])])),
        (6, text_map(&[("credProtect", CborValue::Unsigned(2))])),
        (7, options(&[("rk", true), ("uv", true)])),
    ]);
    let r = request(true, &body, [1; 16]).unwrap();
    assert_eq!(r.rp_id.as_deref(), Some("example.com"));
    assert!(r.client_data_json.is_empty());
    assert_eq!(r.para.ui_origin.as_deref(), Some("https://example.com"));
    assert_eq!(r.para.user_verification, UserVerification::Required);
    assert!(r.para.require_resident_key);
    let sent = decode_all(&r.body.ctap_cbor).unwrap().into_map().unwrap();
    // The extension isn't passed on; "uv" goes in the parameters.
    assert!(!sent.contains_key(&CborKey::Int(6)));
    assert_eq!(sent[&CborKey::Int(7)], options(&[("rk", true)]));
    assert_eq!(sent[&CborKey::Int(1)], hash());
    assert_eq!(
        sent[&CborKey::Int(5)],
        CborValue::Array(vec![credential(&[3])])
    );
}

#[test]
fn what_the_client_cant_answer_never_reaches_it() {
    let status = |create, body: &[u8]| request(create, body, [0; 16]).unwrap_err();
    let empty = CborValue::Bytes(vec![]);
    assert_eq!(
        status(true, &registration(vec![(8, empty.clone())])),
        USER_ACTION_TIMEOUT
    );
    assert_eq!(
        status(false, &sign_in(vec![(6, empty)])),
        USER_ACTION_TIMEOUT
    );
    assert_eq!(
        status(false, &sign_in(vec![(5, options(&[("up", false)]))])),
        OK
    );
    assert_eq!(status(true, &body(vec![(1, hash())])), MISSING_PARAMETER);
    assert_eq!(
        status(false, &body(vec![(1, text("example.com"))])),
        MISSING_PARAMETER
    );
    assert_eq!(status(true, b"\xff"), INVALID_CBOR);
}

#[test]
fn answers_keep_only_ctaps_fields() {
    let full = [
        &[OK][..],
        &body((1..=7).map(|k| (k, CborValue::Unsigned(1))).collect()),
    ]
    .concat();
    let keys = |create| {
        let answer = response(create, &full);
        decode_all(&answer[1..]).unwrap().into_map().unwrap().len()
    };
    assert_eq!((keys(true), keys(false)), (3, 4));
    assert_eq!(
        response(true, &[CREDENTIAL_EXCLUDED]),
        [CREDENTIAL_EXCLUDED]
    );
    assert_eq!(response(true, &[]), [OPERATION_DENIED]);
}

const BROWSER: u64 = 7;

/// The Mac's end of the key.
struct Mac {
    to_key: mpsc::UnboundedSender<Event<Report>>,
    from_key: mpsc::UnboundedReceiver<Report>,
    assembler: Assembler,
}

impl Mac {
    fn plug_in(bridge: Bridge) -> Self {
        let (to_key, incoming) = mpsc::unbounded_channel();
        let (out, from_key) = mpsc::unbounded_channel();
        let send = move |r: &Report| {
            let _ = out.send(*r);
        };
        tokio::spawn(serve(bridge, incoming, send, |_| {}));
        Self {
            to_key,
            from_key,
            assembler: Assembler::default(),
        }
    }

    fn send(&self, channel: u32, command: u8, data: &[u8]) {
        self.send_as(BROWSER, channel, command, data);
    }

    fn send_as(&self, sender: u64, channel: u32, command: u8, data: &[u8]) {
        for report in reports(channel, command, data) {
            self.to_key.send(Event::Report(sender, report)).unwrap();
        }
    }

    async fn next(&mut self) -> Message {
        loop {
            let report = tokio::time::timeout(Duration::from_secs(20), self.from_key.recv())
                .await
                .expect("the key answers")
                .unwrap();
            if let Some(m) = self.assembler.feed(&report, Instant::now()).unwrap() {
                return m;
            }
        }
    }

    /// The next message that isn't a keepalive.
    async fn answer(&mut self) -> Message {
        loop {
            let m = self.next().await;
            if m.command != KEEPALIVE_CMD {
                return m;
            }
        }
    }

    async fn open(&mut self) -> u32 {
        self.send(BROADCAST, INIT, &[4; 8]);
        let m = self.answer().await;
        assert_eq!((m.channel, m.command, m.data.len()), (BROADCAST, INIT, 17));
        assert_eq!(m.data[..8], [4; 8]);
        assert_eq!(m.data[16], CAPABILITIES);
        u32::from_be_bytes(m.data[8..12].try_into().unwrap())
    }
}

#[tokio::test]
async fn a_browser_registers_and_signs_in() {
    let (bridge, _log) = test_client(true);
    let mut mac = Mac::plug_in(bridge);
    let channel = mac.open().await;

    mac.send(channel, CBOR, &[GET_INFO]);
    let info = mac.answer().await.data;
    let info = decode_all(&info[1..]).unwrap().into_map().unwrap();
    assert_eq!(
        info[&CborKey::Int(1)],
        CborValue::Array(vec![text("FIDO_2_0")])
    );

    mac.send(
        channel,
        CBOR,
        &[&[MAKE_CREDENTIAL][..], &registration(vec![])].concat(),
    );
    let made = mac.answer().await;
    assert_eq!((made.channel, made.data[0]), (channel, OK));
    let made = decode_all(&made.data[1..]).unwrap().into_map().unwrap();
    assert!(made[&CborKey::Int(2)].as_bytes().unwrap().len() > 55);

    mac.send(
        channel,
        CBOR,
        &[&[GET_ASSERTION][..], &sign_in(vec![])].concat(),
    );
    let signed = mac.answer().await.data;
    assert_eq!(signed[0], OK);
    let signed = decode_all(&signed[1..]).unwrap().into_map().unwrap();
    assert!(signed.contains_key(&CborKey::Int(3)));

    mac.send(channel, CBOR, &[0x07]); // reset
    assert_eq!(mac.answer().await.data, [INVALID_COMMAND]);
    mac.send(channel, 0x03, &[0; 7]); // U2F
    assert_eq!(mac.answer().await.data, [ERR_INVALID_CMD]);
    mac.send(99, PING, &[]);
    assert_eq!(mac.answer().await.data, [ERR_INVALID_CHANNEL]);
}

#[tokio::test]
async fn canceling_closes_the_clients_prompt_and_frees_the_key() {
    let (bridge, log) = test_client(false);
    let mut mac = Mac::plug_in(bridge);
    let (channel, other) = (mac.open().await, mac.open().await);
    mac.send(
        channel,
        CBOR,
        &[&[GET_ASSERTION][..], &sign_in(vec![])].concat(),
    );
    let waiting = mac.next().await;
    assert_eq!((waiting.channel, waiting.command), (channel, KEEPALIVE_CMD));

    // Others wait their turn, and can't cancel it.
    mac.send(other, PING, &[1]);
    assert_eq!(mac.answer().await.data, [ERR_CHANNEL_BUSY]);
    mac.send(other, CANCEL, &[]);
    mac.send(channel, CANCEL, &[]);
    let answer = mac.answer().await;
    assert_eq!(
        (answer.channel, answer.data),
        (channel, vec![KEEPALIVE_CANCEL])
    );
    assert_eq!(log.lock().unwrap()[..2], ["WebAuthn", "CancelCurOp"]);

    mac.send(other, PING, &[1]);
    assert_eq!(mac.answer().await.data, [1]);
}

#[tokio::test]
async fn a_channel_is_only_for_the_program_that_asked_for_it() {
    let (bridge, log) = test_client(false);
    let mut mac = Mac::plug_in(bridge);
    let channel = mac.open().await;
    let ask = [&[GET_ASSERTION][..], &sign_in(vec![])].concat();
    mac.send(channel, CBOR, &ask);
    assert_eq!(mac.next().await.command, KEEPALIVE_CMD);

    // Another one can't cancel it, start the channel over, or put a word in.
    for (command, data) in [(CANCEL, &[][..]), (INIT, &[0; 8]), (PING, &[1]), (CBOR, &ask)] {
        mac.send_as(8, channel, command, data);
    }
    for _ in 0..3 {
        assert_eq!(mac.next().await.command, KEEPALIVE_CMD);
    }
    mac.send(channel, CANCEL, &[]);
    assert_eq!(mac.answer().await.data, [KEEPALIVE_CANCEL]);
    assert_eq!(log.lock().unwrap().iter().filter(|call| *call == "WebAuthn").count(), 1);

    // Nor in the middle of a message.
    let message = reports(channel, PING, &[5; 100]);
    mac.to_key.send(Event::Report(BROWSER, message[0])).unwrap();
    mac.to_key.send(Event::Report(8, message[1])).unwrap();
    mac.to_key.send(Event::Report(BROWSER, message[1])).unwrap();
    assert_eq!(mac.answer().await.data, [5; 100]);
}

#[tokio::test]
async fn when_nobody_can_tell_who_sent_what_all_start_over() {
    let (bridge, _log) = test_client(false);
    let mut mac = Mac::plug_in(bridge);
    let channel = mac.open().await;
    mac.send(channel, CBOR, &[&[GET_ASSERTION][..], &sign_in(vec![])].concat());
    assert_eq!(mac.next().await.command, KEEPALIVE_CMD);
    mac.to_key.send(Event::Confused).unwrap();
    mac.send(channel, PING, &[1]);
    assert_eq!(mac.answer().await.data, [ERR_INVALID_CHANNEL]);
    let again = mac.open().await;
    assert_ne!(again, channel);
    mac.send(again, PING, &[1]);
    assert_eq!(mac.answer().await.data, [1]);
}

/// What macOS says of processes: this one's, and one of macOS's own.
#[cfg(target_os = "macos")]
#[test]
fn processes_have_an_owner_and_a_start() {
    let process = |pid| crate::virtual_hid::process(pid);
    // SAFETY: getuid has no preconditions.
    let me = unsafe { libc::getuid() };
    let this = process(std::process::id() as i32).unwrap();
    assert_eq!(this.uids, [me; 2]);
    assert!(this.started.0 > 1_600_000_000);
    let launchd = process(1).unwrap();
    assert_eq!(launchd.uids, [0; 2]);
    assert!((1_600_000_000..=this.started.0).contains(&launchd.started.0));
    assert_eq!(process(-1), None);
}

/// Without the entitlement, as in tests, macOS must refuse rather than crash.
#[cfg(target_os = "macos")]
#[test]
fn without_the_entitlement_there_is_no_device() {
    let (reports, _) = mpsc::unbounded_channel();
    assert!(plug_in(reports).is_none());
}
