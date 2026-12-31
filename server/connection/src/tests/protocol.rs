//! What the service relies on in the RDP library, and how it stands clients that do nothing.

use ironrdp_pdu::fast_path::{FastPathHeader, FastPathUpdatePdu, Fragmentation, UpdateCode};
use ironrdp_pdu::input::fast_path::FastPathInput;
use ironrdp_server::{BitmapUpdate, DisplayUpdate};
use tokio::io::{AsyncWriteExt as _, DuplexStream};

use super::*;

/// The beginning of every connection.
const HELLO: [u8; 19] = [3, 0, 0, 19, 14, 0xE0, 0, 0, 0, 0, 0, 1, 0, 8, 0, 3, 0, 0, 0];

fn tls_of(name: &str) -> Result<TlsAcceptor> {
    let folder = std::env::temp_dir().join(format!("connection-protocol-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let tls = tls::open(&folder, "localhost", None);
    std::fs::remove_dir_all(&folder)?;
    Ok(tls?.acceptor)
}

#[tokio::test(start_paused = true)]
async fn a_client_that_says_nothing_has_to_leave() -> Result<()> {
    let tls = tls_of("silent")?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    for says in [&[][..], &HELLO] {
        let mut client = TcpStream::connect(listener.local_addr()?).await?;
        client.write_all(says).await?;
        let (stream, _) = listener.accept().await?;
        let (events, _hub) = unbounded_channel();
        let since = tokio::time::Instant::now();
        serve(stream, Security::None(tls.clone()), None, ToHub { client: 1, events }).await;
        // Someone may have to type a password first.
        assert!((LOGON_TIME..LOGON_TIME + Duration::from_secs(1)).contains(&since.elapsed()), "{:?}", since.elapsed());
    }
    Ok(())
}

#[tokio::test]
async fn silent_clients_hold_nobody_up() -> Result<()> {
    with_the_service("silent", async |mac, address| {
        let mut silent = Vec::new();
        for says in [&[][..], &HELLO, b"nothing that RDP knows"].repeat(4) {
            let mut client = TcpStream::connect(address).await.unwrap();
            client.write_all(says).await.unwrap();
            silent.push(client);
        }
        let mut ann = Someone::comes("ann", address);
        ann.gets_to(ANN, mac).await;
        ann.client.abort();
        all_leave(mac).await;
    })
    .await
}

#[tokio::test]
async fn a_screen_that_is_too_large_gets_the_largest_desktop() -> Result<()> {
    with_the_service("huge", async |_, address| {
        let mut nobody = Someone::comes_with("nobody", How::Huge, address);
        let first = async {
            loop {
                if let Shown::Screen(width, height) = nobody.shown.recv().await.expect("the client ended") {
                    return (width, height);
                }
            }
        };
        let first = tokio::time::timeout(Duration::from_secs(8), first).await.expect("no page");
        assert_eq!(first, (LARGEST.width.into(), LARGEST.height.into()));
        nobody.client.abort();
    })
    .await
}

/// mstsc shows it as the quality of the connection. Only macOS says how far away a client is, and only a near one is told
/// from the start.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn the_client_hears_how_fast_the_network_is() -> Result<()> {
    with_the_service("speed", async |mac, address| {
        let mut ann = Someone::comes("ann", address);
        let speed = async {
            loop {
                if let Shown::Speed(speed) = ann.shown.recv().await.expect("the client ended") {
                    return speed;
                }
            }
        };
        assert!(tokio::time::timeout(Duration::from_secs(8), speed).await.expect("it hears nothing") > 0);
        ann.client.abort();
        all_leave(mac).await;
    })
    .await
}

struct Keys(UnboundedSender<KeyboardEvent>);

impl RdpServerInputHandler for Keys {
    fn keyboard(&mut self, event: KeyboardEvent) {
        let _ = self.0.send(event);
    }
    fn mouse(&mut self, _: MouseEvent) {}
}

const SIDE: u16 = 256;

struct Shows<F>(F);

#[async_trait::async_trait]
impl<F: Fn() -> Box<dyn RdpServerDisplayUpdates> + Send> RdpServerDisplay for Shows<F> {
    async fn size(&mut self) -> DesktopSize {
        DesktopSize { width: SIDE, height: SIDE }
    }
    async fn updates(&mut self, _: DisplayContext) -> ServerResult<Box<dyn RdpServerDisplayUpdates>> {
        Ok((self.0)())
    }
}

/// A client of `server` that is connected, and has read nothing since.
async fn connects(mut server: RdpServer, room: usize) -> Result<TokioFramed<tokio_rustls::client::TlsStream<DuplexStream>>> {
    let (ours, theirs) = tokio::io::duplex(room);
    tokio::task::spawn_local(async move {
        let _ = server.run_connection(theirs).await;
    });
    let mut connector = ClientConnector::new(config("test", &How::Plain), (Ipv4Addr::LOCALHOST, 0).into());
    let mut framed = TokioFramed::new(ours);
    let upgrade = ironrdp_tokio::connect_begin(&mut framed, &mut connector).await?;
    let mut tls = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    tls.resumption = rustls::client::Resumption::disabled();
    let stream = tokio_rustls::TlsConnector::from(Arc::new(tls))
        .connect(rustls::pki_types::ServerName::try_from("localhost")?.to_owned(), framed.into_inner_no_leftover())
        .await?;
    let upgraded = ironrdp_tokio::mark_as_upgraded(upgrade, &mut connector);
    let mut framed = TokioFramed::new(stream);
    ironrdp_tokio::connect_finalize(upgraded, connector, &mut framed, &mut NoNetwork, "localhost".into(), Vec::new(), None)
        .await?;
    Ok(framed)
}

/// Otherwise a key that is let go while a large picture is sent over a slow network goes on repeating.
#[tokio::test]
async fn keys_are_read_while_the_client_takes_nothing() -> Result<()> {
    /// Each picture differs, because one that doesn't isn't sent.
    struct Flood(u8);
    #[async_trait::async_trait]
    impl RdpServerDisplayUpdates for Flood {
        async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
            tokio::task::yield_now().await;
            self.0 = self.0.wrapping_add(1);
            let stride = usize::from(SIDE) * 4;
            let data = (0..stride * usize::from(SIDE)).map(|i| (i * 7919 % 251) as u8 ^ self.0).collect::<Vec<_>>();
            Ok(Some(DisplayUpdate::Bitmap(BitmapUpdate {
                x: 0,
                y: 0,
                width: SIDE.try_into().unwrap(),
                height: SIDE.try_into().unwrap(),
                format: ironrdp_server::PixelFormat::BgrA32,
                data: data.into(),
                stride: stride.try_into().unwrap(),
            })))
        }
    }

    let (to, mut pressed) = unbounded_channel();
    let server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(tls_of("keys")?)
        .with_input_handler(Keys(to))
        .with_display_handler(Shows(|| Box::new(Flood(0)) as _))
        .build();
    let events = server.event_sender().clone();
    let work = async {
        let mut client = connects(server, 16 * 1024).await?;
        // The pictures fill the line. Then the server has one more thing to write, and waits.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = events.send(ServerEvent::EvictedByOtherConnection);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let key = FastPathInput::single(FastPathInputEvent::KeyboardEvent(KeyboardFlags::empty(), 0x1E));
        client.write_all(&ironrdp_core::encode_vec(&key)?).await?;
        let read = tokio::time::timeout(Duration::from_secs(2), pressed.recv()).await;
        assert!(matches!(read, Ok(Some(_))), "the key doesn't arrive");
        Ok(())
    };
    tokio::task::LocalSet::new().run_until(work).await
}

/// The two that have no pixels. They have to come in one piece each, or a client waits for the rest.
#[tokio::test]
async fn the_client_hears_that_the_pointer_is_hidden_and_back() -> Result<()> {
    use ironrdp_core::Decode as _;

    let (shape, shapes) = watch::channel(pointer::Pointer::Hidden);
    let server = RdpServer::builder()
        .with_addr((Ipv4Addr::LOCALHOST, 3389))
        .with_tls(tls_of("pointer")?)
        .with_no_input()
        .with_display_handler(Shows(move || Box::new(pointer::Updates::new(shapes.clone())) as _))
        .build();
    let work = async {
        let mut client = connects(server, 64 * 1024).await?;
        let mut heard = Vec::new();
        while heard.len() < 2 {
            let (action, bytes) = tokio::time::timeout(Duration::from_secs(3), client.read_pdu()).await.context("no pointer")??;
            if action != ironrdp_pdu::Action::FastPath {
                continue;
            }
            let mut rest = ironrdp_core::ReadCursor::new(&bytes);
            FastPathHeader::decode(&mut rest)?;
            while !rest.is_empty() {
                let update = FastPathUpdatePdu::decode(&mut rest)?;
                if matches!(update.update_code, UpdateCode::HiddenPointer | UpdateCode::DefaultPointer) {
                    assert_eq!(update.fragmentation, Fragmentation::Single);
                    heard.push(update.update_code);
                    let _ = shape.send(pointer::Pointer::Arrow);
                }
            }
        }
        assert_eq!(heard, [UpdateCode::HiddenPointer, UpdateCode::DefaultPointer]);
        Ok(())
    };
    tokio::task::LocalSet::new().run_until(work).await
}

#[test]
fn wheel_rotation_survives_the_pdu_round_trip_in_both_directions() {
    use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
    use ironrdp_server::MouseEvent;

    for units in [-1_i16, -3, -120, 1, 3, 120] {
        let mut flags = PointerFlags::VERTICAL_WHEEL;
        if units < 0 {
            flags |= PointerFlags::WHEEL_NEGATIVE;
        }
        let pdu = MousePdu {
            flags,
            number_of_wheel_rotation_units: units,
            x_position: 0,
            y_position: 0,
        };

        let encoded = ironrdp_core::encode_vec(&pdu).expect("encode mouse pdu");
        let decoded: MousePdu = ironrdp_core::decode(&encoded).expect("decode mouse pdu");

        match MouseEvent::from(decoded) {
            MouseEvent::VerticalScroll { value } => assert_eq!(
                value, units,
                "wheel delta {units} came back as {value}: a scroll-down that is \
                 inflated while scroll-up is correct means the vendored \
                 two's-complement compensation is being applied on top of an \
                 already-correct upstream decode (macrdp #113)"
            ),
            other => panic!("expected VerticalScroll for {units}, got {other:?}"),
        }
    }
}

/// Windows leaves out what it may leave out.
#[test]
fn spnego_neg_token_resp_without_neg_state_unwraps_ntlm_token() {
    use sspi::ntlm::NtlmConfig;
    use sspi::{
        BufferType, CredentialUse, DataRepresentation, ErrorKind, Negotiate, NegotiateConfig,
        SecurityBuffer, SecurityStatus, ServerRequestFlags, Sspi,
    };

    fn der_wrap(tag: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = payload.len();
        if len < 0x80 {
            out.push(len as u8);
        } else if len < 0x100 {
            out.push(0x81);
            out.push(len as u8);
        } else {
            out.push(0x82);
            out.push((len >> 8) as u8);
            out.push((len & 0xFF) as u8);
        }
        out.extend_from_slice(payload);
        out
    }

    let mut server = Negotiate::new_server(
        NegotiateConfig::new(
            Box::new(NtlmConfig::new("TESTHOST".to_owned())),
            None,
            "TESTHOST".to_owned(),
        ),
        Vec::new(),
    )
    .expect("create Negotiate server");

    let mut creds = server
        .acquire_credentials_handle()
        .with_credential_use(CredentialUse::Inbound)
        .execute(&mut server)
        .expect("acquire inbound credentials")
        .credentials_handle;

    // Minimal valid NTLM NEGOTIATE_MESSAGE (Type 1, 32 bytes).
    let mut ntlm_neg = vec![0u8; 32];
    ntlm_neg[..8].copy_from_slice(b"NTLMSSP\0");
    ntlm_neg[8..12].copy_from_slice(&1u32.to_le_bytes());
    // NTLMSSP_NEGOTIATE_UNICODE | NTLMSSP_REQUEST_TARGET | NTLMSSP_NEGOTIATE_NTLM | NTLMSSP_NEGOTIATE_EXTENDED_SESSIONSECURITY
    ntlm_neg[12..16].copy_from_slice(&0x0008_0205u32.to_le_bytes());

    // SPNEGO NegTokenInit: Application[0] { OID(SPNEGO), [0] SEQUENCE { [0] SEQUENCE { OID(NTLMSSP) }, [2] OCTET STRING(ntlm_neg) } }
    let oid_spnego = [0x06, 0x06, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x02];
    let oid_ntlm = [
        0x06, 0x0a, 0x2b, 0x06, 0x01, 0x04, 0x01, 0x82, 0x37, 0x02, 0x02, 0x0a,
    ];
    let mech_types = der_wrap(0xa0, &der_wrap(0x30, &oid_ntlm));
    let mech_token = der_wrap(0xa2, &der_wrap(0x04, &ntlm_neg));
    let mut init_body = Vec::new();
    init_body.extend_from_slice(&mech_types);
    init_body.extend_from_slice(&mech_token);
    let neg_token_init = der_wrap(0xa0, &der_wrap(0x30, &init_body));
    let mut gss_init = Vec::new();
    gss_init.extend_from_slice(&oid_spnego);
    gss_init.extend_from_slice(&neg_token_init);
    let step1_token = der_wrap(0x60, &gss_init);

    let mut in1 = [SecurityBuffer::new(step1_token, BufferType::Token)];
    let mut out1 = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
    let res1 = server
        .accept_security_context()
        .with_credentials_handle(&mut creds)
        .with_context_requirements(ServerRequestFlags::empty())
        .with_target_data_representation(DataRepresentation::Native)
        .with_input(&mut in1)
        .with_output(&mut out1)
        .execute(&mut server)
        .expect("step 1 NegTokenInit")
        .resolve_to_result()
        .expect("step 1 result");
    assert_eq!(res1.status, SecurityStatus::ContinueNeeded);

    // Step 2: RFC 4178 NegTokenResp omitting optional negState [0] and supportedMech [1],
    // carrying an NTLMSSP-prefixed Authenticate payload in [2] OCTET STRING.
    let mut fake_auth = vec![0u8; 64];
    fake_auth[..8].copy_from_slice(b"NTLMSSP\0");
    fake_auth[8..12].copy_from_slice(&3u32.to_le_bytes()); // Type 3 (AUTHENTICATE_MESSAGE)
    let resp_token = der_wrap(0xa2, &der_wrap(0x04, &fake_auth));
    let step2_token = der_wrap(0xa1, &der_wrap(0x30, &resp_token));

    let mut in2 = [SecurityBuffer::new(step2_token, BufferType::Token)];
    let mut out2 = [SecurityBuffer::new(Vec::new(), BufferType::Token)];
    let res2 = server
        .accept_security_context()
        .with_credentials_handle(&mut creds)
        .with_context_requirements(ServerRequestFlags::empty())
        .with_target_data_representation(DataRepresentation::Native)
        .with_input(&mut in2)
        .with_output(&mut out2)
        .execute(&mut server)
        .and_then(|mut g| g.resolve_to_result());

    // With picky-asn1-der >= 0.5.8, SPNEGO strips the OCTET STRING header so
    // sspi::ntlm parses the NTLMSSP Type 3 header and reaches Authenticate field
    // validation (failing on the empty NtChallengeResponse rather than an
    // invalid NTLM signature starting with 0x04).
    let err = res2.expect_err("empty NTLM Authenticate fields should be rejected");
    assert_eq!(
        err.error_type,
        ErrorKind::InvalidToken,
        "unexpected error: {err:?}"
    );
    assert_eq!(
        err.description, "NtChallengeResponse cannot be empty",
        "unexpected NTLM failure (before 0.5.8 this was 'Read NTLM signature is invalid'): {err:?}"
    );
}
