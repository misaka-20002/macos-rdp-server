//! A real RDP client against the whole service, with an agent that only pretends to have a desktop.

use std::net::Ipv4Addr;
use std::path::PathBuf;

use ironrdp::graphics::image_processing::PixelFormat;
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStageBuilder, ActiveStageOutput};
use ironrdp_connector::{ClientConnector, Config, Credentials, DesktopSize as ClientSize};
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_dvc::DrdynvcClient;
use ironrdp_egfx::client::{GraphicsPipelineClient, GraphicsPipelineHandler as ClientHandler, Surface};
use ironrdp_egfx::decode::{DecodedFrame, DecoderResult, H264Decoder};
use ironrdp_tokio::{FramedWrite as _, TokioFramed};
use ironrdp_pdu::input::fast_path::FastPathInputEvent;
use ironrdp_pdu::input::mouse::PointerFlags;
use ironrdp_pdu::input::MousePdu;
use link::ToAgent;
use tokio::net::{TcpStream, UnixListener};

use super::*;

const PAGE: (u16, u16) = (1280, 800);
const DESKTOP: (u16, u16) = (1600, 900);

/// What the person does.
enum Input {
    Mouse(FastPathInputEvent),
    Window(u16, u16),
}

/// What the client was told to show.
#[derive(Debug, PartialEq)]
enum Shown {
    Screen(u32, u32),
    Surface(u16, u16),
    Picture,
}

struct Watches(UnboundedSender<Shown>);

impl ClientHandler for Watches {
    fn capabilities(&self) -> Vec<CapabilitySet> {
        vec![CapabilitySet::V8_1 { flags: CapabilitiesV81Flags::AVC420_ENABLED }]
    }
    fn on_reset_graphics(&mut self, width: u32, height: u32) {
        let _ = self.0.send(Shown::Screen(width, height));
    }
    fn on_surface_created(&mut self, surface: &Surface) {
        let _ = self.0.send(Shown::Surface(surface.width, surface.height));
    }
    fn on_frame_complete(&mut self, _frame_id: u32) {
        let _ = self.0.send(Shown::Picture);
    }
}

use ironrdp_egfx::pdu::{CapabilitiesV81Flags, CapabilitySet};

struct Gray;

impl H264Decoder for Gray {
    fn decode(&mut self, _data: &[u8]) -> DecoderResult<DecodedFrame> {
        let (width, height) = (u32::from(DESKTOP.0), u32::from(DESKTOP.1));
        Ok(DecodedFrame::new(vec![128; (width * height * 4) as usize], width, height))
    }
}

struct NoNetwork;

impl ironrdp_tokio::NetworkClient for NoNetwork {
    async fn send(
        &mut self,
        _request: &ironrdp_connector::sspi::generator::NetworkRequest,
    ) -> ironrdp_connector::ConnectorResult<Vec<u8>> {
        unreachable!("no CredSSP here")
    }
}

#[derive(Debug)]
struct AnyCertificate;

impl rustls::client::danger::ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

fn config() -> Config {
    use ironrdp_pdu::gcc::{ConnectionType, KeyboardType, RdpVersion};
    use ironrdp_pdu::rdp::capability_sets::{MajorPlatformType, RailSupportLevel};
    use ironrdp_pdu::rdp::client_info::{PerformanceFlags, TimezoneInfo};

    Config {
        credentials: Credentials::UsernamePassword { username: "test".into(), password: "test".into() },
        domain: None,
        enable_tls: true,
        enable_credssp: false,
        connection_type: ConnectionType::Lan,
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_layout: 0,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: ClientSize { width: PAGE.0, height: PAGE.1 },
        bitmap: None,
        client_build: 0,
        client_name: "trial-test".into(),
        client_dir: String::new(),
        platform: MajorPlatformType::UNIX,
        enable_server_pointer: false,
        request_data: None,
        autologon: false,
        #[allow(deprecated)]
        enable_audio_playback: false,
        audio_playback_mode: Some(ironrdp_connector::AudioPlaybackMode::Disabled),
        compression_type: None,
        pointer_software_rendering: false,
        multitransport_flags: None,
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 0,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        monitor_layout: None,
        enable_standard_rdp_security: false,
        enable_audio_capture: false,
        support_dyn_vc_gfx_protocol: true,
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        rdp_version: RdpVersion::V5_PLUS,
    }
}

/// Connects, and does what the server says until the connection ends.
async fn client(
    address: SocketAddr,
    shown: UnboundedSender<Shown>,
    mut input: UnboundedReceiver<Input>,
) -> Result<()> {
    let gfx = GraphicsPipelineClient::new(Box::new(Watches(shown)), Some(Box::new(Gray)));
    let mut connector = ClientConnector::new(config(), (Ipv4Addr::LOCALHOST, 0).into())
        .with_static_channel(DrdynvcClient::new().with_dynamic_channel(gfx).with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new()))));
    let mut framed = TokioFramed::new(TcpStream::connect(address).await?);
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
    let connected = ironrdp_tokio::connect_finalize(
        upgraded,
        connector,
        &mut framed,
        &mut NoNetwork,
        "localhost".into(),
        Vec::new(),
        None,
    )
    .await?
    .into_connected()?;
    let mut stage = ActiveStageBuilder {
        static_channels: connected.static_channels,
        user_channel_id: connected.user_channel_id,
        io_channel_id: connected.io_channel_id,
        message_channel_id: connected.message_channel_id,
        share_id: connected.share_id,
        compression_type: connected.compression_type,
        enable_server_pointer: connected.enable_server_pointer,
        pointer_software_rendering: connected.pointer_software_rendering,
    }
    .build();
    let mut image = DecodedImage::new(PixelFormat::RgbA32, PAGE.0, PAGE.1);
    loop {
        let outputs = tokio::select! {
            pdu = framed.read_pdu() => {
                let (action, payload) = pdu?;
                stage.process(&mut image, action, &payload, None)?
            }
            Some(input) = input.recv() => match input {
                Input::Mouse(event) => stage.process_fastpath_input(&mut image, &[event])?,
                Input::Window(width, height) => {
                    let frame = stage.encode_resize(width.into(), height.into(), None, None).expect("a channel for it")?;
                    vec![ActiveStageOutput::ResponseFrame(frame)]
                }
            },
        };
        for output in outputs {
            match output {
                ActiveStageOutput::ResponseFrame(frame) => framed.write_all(&frame).await?,
                ActiveStageOutput::DeactivateAll => anyhow::bail!("the server deactivated the client"),
                ActiveStageOutput::Terminate(reason) => anyhow::bail!("the session ended: {reason:?}"),
                _ => {}
            }
        }
    }
}

/// Sends pictures while it is shown.
async fn pretend_agent(listener: UnixListener) -> Result<()> {
    let (mut from, mut to) = listener.accept().await?.0.into_split();
    let hello = FromAgent::Hello { version: link::VERSION, account: "test".into() };
    link::write(&mut to, &hello, &[]).await?;
    let mut shown = 0;
    loop {
        let key = match link::read(&mut from).await?.0 {
            ToAgent::Show { show, .. } => {
                shown = show;
                true
            }
            ToAgent::Seen if shown != 0 => false,
            ToAgent::Hide | ToAgent::Lock => {
                shown = 0;
                continue;
            }
            _ => continue,
        };
        let picture = FromAgent::Picture { show: shown, width: DESKTOP.0, height: DESKTOP.1, key };
        link::write(&mut to, &picture, &[0, 0, 0, 1, 0x65, 0]).await?;
    }
}

fn certificate() -> Result<(PathBuf, TlsAcceptor)> {
    let folder = std::env::temp_dir().join(format!("connection-test-{}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let (tls, _) = tls::acceptor(&folder, "localhost")?;
    Ok((folder, tls))
}

/// What the trial on the Mac shows with mstsc: from the page to a desktop of another size and back, 20 times, in one
/// connection.
#[tokio::test]
async fn a_client_changes_20_times_in_one_connection() -> Result<()> {
    const TIMES: usize = 20;
    let (folder, tls) = certificate()?;
    let socket = folder.join("agent.sock");
    let listener = UnixListener::bind(&socket)?;
    let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?.local_addr()?;
    let seen = tokio::task::LocalSet::new()
        .run_until(async move {
            let events = unbounded_channel();
            let mut server = server(port, Security::None(tls), &events.0);
            let cycle = Cycle { times: TIMES as u32, page: Duration::from_millis(50), desktop: Duration::from_millis(250) };
            start(vec![socket], true, Some(cycle), events);
            tokio::task::spawn_local(async move { server.run().await });
            tokio::task::spawn_local(pretend_agent(listener));
            tokio::time::sleep(Duration::from_millis(200)).await;
            let (shown_tx, mut shown) = unbounded_channel();
            let (input, input_rx) = unbounded_channel();
            let mut client = tokio::task::spawn_local(client(port, shown_tx, input_rx));
            let mut seen = Vec::new();
            let page = Shown::Screen(PAGE.0.into(), PAGE.1.into());
            let done = async {
                // A page before and after each desktop, and a picture on the last one.
                while seen.iter().filter(|s| **s == page).count() <= TIMES || seen.last() != Some(&Shown::Picture) {
                    seen.push(shown.recv().await.expect("the client goes on"));
                }
                // After that, the page follows the window, and its button opens the desktop.
                let window = (1920, 1080);
                input.send(Input::Window(window.0, window.1)).unwrap_or_else(|_| panic!("no client"));
                let page = Shown::Screen(window.0.into(), window.1.into());
                while shown.recv().await.expect("the client goes on") != page {}
                let (_, button) = page::layout(window);
                let at = |flags| {
                    FastPathInputEvent::MouseEvent(MousePdu {
                        flags,
                        number_of_wheel_rotation_units: 0,
                        x_position: (button.x + button.w / 2) as u16,
                        y_position: (button.y + button.h / 2) as u16,
                    })
                };
                let left = PointerFlags::LEFT_BUTTON;
                for flags in [PointerFlags::MOVE, left | PointerFlags::DOWN, left] {
                    input.send(Input::Mouse(at(flags))).unwrap_or_else(|_| panic!("no client"));
                }
                let desktop = Shown::Screen(DESKTOP.0.into(), DESKTOP.1.into());
                while shown.recv().await.expect("the client goes on") != desktop {}
            };
            tokio::select! {
                () = done => {}
                end = &mut client => panic!("the client ended: {end:?}"),
                () = tokio::time::sleep(Duration::from_secs(20)) => panic!("it takes too long"),
            }
            assert!(!client.is_finished());
            seen
        })
        .await;
    let _ = std::fs::remove_dir_all(folder);
    let desktops: Vec<_> = seen
        .iter()
        .enumerate()
        .filter(|(_, shown)| **shown == Shown::Screen(DESKTOP.0.into(), DESKTOP.1.into()))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(desktops.len(), TIMES);
    for at in desktops {
        // Each desktop starts anew, and shows more than its first picture.
        let next = &seen[at + 1..at + 4];
        assert_eq!(next, [Shown::Surface(DESKTOP.0, DESKTOP.1), Shown::Picture, Shown::Picture]);
    }
    Ok(())
}
