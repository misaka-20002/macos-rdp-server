//! Real RDP clients of two people against the whole service: the real manager and the real agents, on a Mac that is only
//! pretended.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::Ipv4Addr;
use std::sync::atomic::AtomicBool;

use agent::serve::{Desktop, Outgoing, Wanted};

use ironrdp::graphics::image_processing::PixelFormat;
use ironrdp::session::image::DecodedImage;
use ironrdp::session::{ActiveStageBuilder, ActiveStageOutput};
use ironrdp_cliprdr::pdu::{ClipboardFormat, ClipboardFormatId, FormatDataResponse};
use ironrdp_cliprdr::CliprdrClient;
use ironrdp_connector::{ClientConnector, Config, Credentials, DesktopSize as ClientSize};
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_dvc::pdu::SoftSyncTunnelType;
use ironrdp_dvc::{encode_dvc_messages, DrdynvcClient, DvcClientProcessor, DvcEncode, DvcMessage, DvcProcessor};
use ironrdp_egfx::client::{BitmapUpdate, GraphicsPipelineClient, GraphicsPipelineHandler as ClientHandler, Surface};
use ironrdp_egfx::decode::{DecodedFrame, DecoderResult, H264Decoder};
use ironrdp_graphics::clearcodec::ClearCodecEncoder;
use ironrdp_pdu::rdp::autodetect::AutoDetectRequest;
use ironrdp_pdu::PduResult;
use ironrdp_rdpdr::pdu::efs::{self, CreateOptions, DeviceIoResponse, NtStatus, PrinterIoRequest, ServerDriveIoRequest};
use ironrdp_rdpdr::pdu::{esc, RdpdrPdu};
use ironrdp_rdpdr::{Rdpdr, RdpdrBackend, RdpdrPrinter};
use ironrdp_rdpsnd::client::{Rdpsnd, RdpsndClientHandler};
use ironrdp_rdpsnd::pdu::{AudioFormat, PitchPdu, QualityMode, VolumePdu, WaveFormat};
use ironrdp_tokio::{FramedWrite as _, TokioFramed};
use ironrdp_pdu::input::fast_path::{FastPathInputEvent, KeyboardFlags};
use link::clipboard::{Format, Message};
use link::control::Pin;
use link::drive::{Drive, Work};
use link::printer::Printer;
use link::{Area, FromAgent, ToAgent};
use manager::check::{Account, System};
use manager::turns::{Facts, Person, Screen, LOGIN_WINDOW};
use tokio::net::UnixStream;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;

mod logon;
mod protocol;
mod udp_port;

const PAGE: (u16, u16) = (1280, 800);
const HEIGHT: u16 = 900;
const ANN: u32 = 501;
const BOB: u32 = 502;
/// Of the clients' keyboards.
const GERMAN: u32 = 0x407;
/// A client without the graphics that the server needs.
const BLIND: &str = "blind";

/// Whose desktop it is shows in its width.
fn width(uid: u32) -> u16 {
    1600 + if uid == LOGIN_WINDOW { 0 } else { (uid - 500) as u16 * 16 }
}

#[derive(Clone, PartialEq)]
enum How {
    Plain,
    /// Also one on the left of the main one.
    TwoMonitors,
    /// It takes pictures over UDP, until nothing gets through any more.
    Udp,
    /// Its screen is larger than any that a Mac here can fill.
    Huge,
    /// Its last connection broke.
    ComesBack(ServerAutoReconnect),
}

/// How many messages get through.
const OVER_UDP: u32 = 30;

/// What the client was told to show.
#[derive(Debug, PartialEq)]
enum Shown {
    Screen(u32, u32),
    Surface(u16, u16),
    Picture,
    /// Whose desktop this part without loss came from.
    Sharp(u8),
    /// It can come back with this when its connection breaks.
    MayComeBack(ServerAutoReconnect),
    OverUdp,
    /// The server told it how fast the network is, in kbit/s.
    Speed(u32),
    /// Whose desktop it was pasted or came from.
    Pasted(u8),
    Heard(u8),
    /// The desktop made this folder in the client's drive.
    Folder(String),
    /// The desktop printed this.
    Printed(Vec<u8>),
}

/// The client's drive and printer. Every file has the client's name in it.
#[derive(Debug)]
struct Holds(UnboundedSender<Shown>, String, Vec<u8>);

ironrdp_core::impl_as_any!(Holds);

impl RdpdrBackend for Holds {
    fn handle_server_device_announce_response(&mut self, _: efs::ServerDeviceAnnounceResponse) -> PduResult<()> {
        Ok(())
    }
    fn handle_scard_call(
        &mut self,
        _: efs::DeviceControlRequest<esc::ScardIoCtlCode>,
        _: esc::ScardCall,
    ) -> PduResult<Vec<ironrdp_svc::SvcMessage>> {
        unreachable!("no smart card here")
    }
    fn handle_printer_io_request(&mut self, request: PrinterIoRequest) -> PduResult<Vec<ironrdp_svc::SvcMessage>> {
        let reply = |request| DeviceIoResponse::new(request, NtStatus::SUCCESS);
        let answer = match request {
            PrinterIoRequest::Create(create) => RdpdrPdu::DeviceCreateResponse(efs::DeviceCreateResponse {
                device_io_reply: reply(create.device_io_request),
                file_id: 2,
                information: efs::Information::FILE_OPENED,
            }),
            PrinterIoRequest::Write(write) => {
                self.2.extend_from_slice(&write.write_data);
                RdpdrPdu::DeviceWriteResponse(efs::DeviceWriteResponse {
                    device_io_reply: reply(write.device_io_request),
                    length: write.write_data.len().try_into().unwrap(),
                })
            }
            PrinterIoRequest::Close(close) => {
                let _ = self.0.send(Shown::Printed(std::mem::take(&mut self.2)));
                RdpdrPdu::DeviceCloseResponse(efs::DeviceCloseResponse { device_io_response: reply(close.device_io_request) })
            }
        };
        Ok(vec![answer.into()])
    }
    fn handle_drive_io_request(&mut self, request: ServerDriveIoRequest) -> PduResult<Vec<ironrdp_svc::SvcMessage>> {
        let reply = |request| DeviceIoResponse::new(request, NtStatus::SUCCESS);
        let answer = match request {
            ServerDriveIoRequest::ServerCreateDriveRequest(create) => {
                if create.create_options.contains(CreateOptions::FILE_DIRECTORY_FILE) {
                    let _ = self.0.send(Shown::Folder(create.path));
                }
                RdpdrPdu::DeviceCreateResponse(efs::DeviceCreateResponse {
                    device_io_reply: reply(create.device_io_request),
                    file_id: 1,
                    information: efs::Information::FILE_OPENED,
                })
            }
            ServerDriveIoRequest::DeviceReadRequest(read) => RdpdrPdu::DeviceReadResponse(efs::DeviceReadResponse {
                device_io_reply: reply(read.device_io_request),
                read_data: self.1.clone().into_bytes(),
            }),
            ServerDriveIoRequest::DeviceCloseRequest(close) => {
                RdpdrPdu::DeviceCloseResponse(efs::DeviceCloseResponse { device_io_response: reply(close.device_io_request) })
            }
            other => panic!("not asked for: {other:?}"),
        };
        Ok(vec![answer.into()])
    }
}

#[derive(Debug)]
struct Listens(UnboundedSender<Shown>, [AudioFormat; 2], QualityMode);

impl RdpsndClientHandler for Listens {
    fn get_formats(&self) -> &[AudioFormat] {
        &self.1
    }
    fn wave(&mut self, format: &AudioFormat, _: u32, sound: Cow<'_, [u8]>) {
        let wanted = if self.2 == QualityMode::Medium { WaveFormat::AAC_MS } else { WaveFormat::PCM };
        assert_eq!(format.format, wanted);
        let _ = self.0.send(Shown::Heard(sound[0]));
    }
    fn set_volume(&mut self, _: VolumePdu) {}
    fn set_pitch(&mut self, _: PitchPdu) {}
    fn close(&mut self) {}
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
    fn on_bitmap_updated(&mut self, update: &BitmapUpdate) {
        if update.codec_id == Codec1Type::ClearCodec {
            assert_eq!((update.destination_rectangle.top, update.data.len()), (SHARP.top, 64 * 32 * 4));
            assert!(update.data.chunks(4).all(|pixel| pixel == [update.data[0], 20, 10, 255]));
            let _ = self.0.send(Shown::Sharp(update.data[0]));
        }
    }
    fn on_frame_complete(&mut self, _frame_id: u32) {
        let _ = self.0.send(Shown::Picture);
    }
}

use ironrdp_egfx::pdu::{CapabilitiesV81Flags, CapabilitySet, Codec1Type};

struct Gray;

impl H264Decoder for Gray {
    fn decode(&mut self, data: &[u8]) -> DecoderResult<DecodedFrame> {
        let (width, height) = (1600 + u32::from(*data.last().unwrap()) * 16, u32::from(HEIGHT));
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

fn config(name: &str, how: &How) -> Config {
    use ironrdp_pdu::gcc::{ClientMonitorData, ClientMonitorExtendedData, ExtendedMonitorInfo, MonitorOrientation, ConnectionType, KeyboardType, Monitor, MonitorFlags, MultiTransportFlags, RdpVersion};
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
        keyboard_layout: GERMAN,
        keyboard_functional_keys_count: 12,
        ime_file_name: String::new(),
        dig_product_id: String::new(),
        desktop_size: if *how == How::Huge { ClientSize { width: 8000, height: 5000 } } else { ClientSize { width: PAGE.0, height: PAGE.1 } },
        bitmap: None,
        client_build: 0,
        client_name: name.into(),
        client_dir: String::new(),
        platform: MajorPlatformType::UNIX,
        enable_server_pointer: false,
        request_data: None,
        autologon: false,
        #[allow(deprecated)]
        enable_audio_playback: false,
        audio_playback_mode: Some(ironrdp_connector::AudioPlaybackMode::Client),
        compression_type: None,
        pointer_software_rendering: false,
        multitransport_flags: (*how == How::Udp)
            .then_some(MultiTransportFlags::TRANSPORT_TYPE_UDP_FECR | MultiTransportFlags::SOFT_SYNC_TCP_TO_UDP),
        performance_flags: PerformanceFlags::default(),
        desktop_scale_factor: 125,
        hardware_id: None,
        license_cache: None,
        timezone_info: TimezoneInfo::default(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        monitor_layout: (*how == How::TwoMonitors).then(|| {
            let (width, height) = (i32::from(PAGE.0), i32::from(PAGE.1));
            let left = Monitor { left: -640, top: 0, right: -1, bottom: 479, flags: MonitorFlags::empty() };
            let main = Monitor { left: 0, top: 0, right: width - 1, bottom: height - 1, flags: MonitorFlags::PRIMARY };
            ClientMonitorData { monitors: vec![left, main] }
        }),
        enable_standard_rdp_security: false,
        enable_audio_capture: false,
        support_dyn_vc_gfx_protocol: true,
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: (*how == How::TwoMonitors).then(|| {
            let info = |desktop_scale_factor, device_scale_factor| ExtendedMonitorInfo {
                physical_width: 300,
                physical_height: 200,
                orientation: MonitorOrientation::Landscape,
                desktop_scale_factor,
                device_scale_factor,
            };
            ClientMonitorExtendedData { extended_monitors_info: vec![info(100, 100), info(150, 140)] }
        }),
        relative_mouse_input: false,
        rdp_version: RdpVersion::V5_PLUS,
    }
}

/// A message of a dynamic channel.
struct Raw(Vec<u8>);

impl ironrdp_core::Encode for Raw {
    fn encode(&self, dst: &mut ironrdp_core::WriteCursor<'_>) -> ironrdp_core::EncodeResult<()> {
        ironrdp_core::ensure_size!(in: dst, size: self.0.len());
        dst.write_slice(&self.0);
        Ok(())
    }
    fn name(&self) -> &'static str {
        "Raw"
    }
    fn size(&self) -> usize {
        self.0.len()
    }
}

impl DvcEncode for Raw {}

/// The client's microphone. True once the server has opened it.
struct Microphone(bool);

ironrdp_core::impl_as_any!(Microphone);

impl DvcProcessor for Microphone {
    fn channel_name(&self) -> &str {
        "AUDIO_INPUT"
    }
    fn start(&mut self, _: u32) -> PduResult<Vec<DvcMessage>> {
        Ok(vec![])
    }
    fn close(&mut self, _: u32) {
        self.0 = false;
    }
    fn process(&mut self, _: u32, payload: &[u8]) -> PduResult<Vec<DvcMessage>> {
        let answer = match payload[0] {
            // It has the version and the formats of the server.
            1 | 2 => payload.to_vec(),
            3 => {
                self.0 = true;
                vec![4, 0, 0, 0, 0]
            }
            other => panic!("not expected: {other}"),
        };
        Ok(vec![Box::new(Raw(answer))])
    }
}

impl DvcClientProcessor for Microphone {}

/// The client's authenticator. It says whose it is, whatever it is asked.
struct Key(String);

ironrdp_core::impl_as_any!(Key);

impl DvcProcessor for Key {
    fn channel_name(&self) -> &str {
        "WebAuthN_Channel"
    }
    fn start(&mut self, _: u32) -> PduResult<Vec<DvcMessage>> {
        Ok(vec![])
    }
    fn process(&mut self, _: u32, request: &[u8]) -> PduResult<Vec<DvcMessage>> {
        assert_eq!(request, b"sign");
        Ok(vec![Box::new(Raw(self.0.as_bytes().to_vec()))])
    }
}

impl DvcClientProcessor for Key {}

/// Who connects from where, instead of a ticket.
static NAMES: Mutex<Vec<(SocketAddr, String)>> = Mutex::new(Vec::new());

pub fn name_of(client: SocketAddr) -> Option<String> {
    let names = NAMES.lock().unwrap();
    names.iter().rev().find(|(address, _)| *address == client).map(|(_, name)| name.clone())
}

/// Connects, and does what the server says until the connection ends.
async fn client(
    name: &str,
    how: How,
    address: SocketAddr,
    shown: UnboundedSender<Shown>,
    mut input: UnboundedReceiver<FastPathInputEvent>,
) -> Result<()> {
    let pcm = AudioFormat {
        format: WaveFormat::PCM,
        n_channels: 2,
        n_samples_per_sec: 44_100,
        n_avg_bytes_per_sec: 176_400,
        n_block_align: 4,
        bits_per_sample: 16,
        data: None,
    };
    // Windows clients have many more, in an order of their own.
    let aac = AudioFormat { format: WaveFormat::AAC_MS, n_avg_bytes_per_sec: 16_000, ..pcm.clone() };
    let quality = if name == "bob" { QualityMode::Medium } else { QualityMode::High };
    let sound = Rdpsnd::new(Box::new(Listens(shown.clone(), [aac, pcm], quality))).with_quality_mode(quality);
    let (to, mut clipboard) = unbounded_channel();
    let channel = CliprdrClient::new(Box::new(clip::Forward(move |message, bytes| {
        let _ = to.send((message, bytes));
    })));
    let (pasted, over_udp, cookies) = (shown.clone(), shown.clone(), shown.clone());
    let drive = Rdpdr::new(Box::new(Holds(shown.clone(), name.into(), Vec::new())), name.into())
        .with_drives(Some(vec![(7, name.into())]))
        .with_redirected_printer(RdpdrPrinter::new(8, name.into(), "Microsoft Print to PDF".into()));
    let gfx = GraphicsPipelineClient::new(Box::new(Watches(shown)), Some(Box::new(Gray)));
    let channels = DrdynvcClient::new();
    let channels = if name == BLIND { channels } else { channels.with_dynamic_channel(gfx) };
    let mut connector = ClientConnector::new(config(name, &how), (Ipv4Addr::LOCALHOST, 0).into())
        .with_static_channel(channels.with_dynamic_channel(DisplayControlClient::new(|_| Ok(Vec::new()))).with_dynamic_channel(Microphone(false)).with_dynamic_channel(Key(name.into())))
        .with_static_channel(channel)
        .with_static_channel(sound)
        .with_static_channel(drive);
    if let How::ComesBack(cookie) = how {
        connector = connector.with_auto_reconnect_cookie(cookie);
    }
    let stream = TcpStream::connect(address).await?;
    NAMES.lock().unwrap().push((stream.local_addr()?, name.to_owned()));
    let mut framed = TokioFramed::new(stream);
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
    let (mut tunnel, mut left) = (None, OVER_UDP);
    let connected = ironrdp_tokio::connect_finalize_with_multitransport(
        upgraded,
        connector,
        &mut framed,
        &mut NoNetwork,
        "localhost".into(),
        Vec::new(),
        None,
        async |request, _| {
            let mut udp = ironrdp_rdpeudp_tokio::MultitransportBootstrap::new(request);
            let (config, tls) = (Default::default(), ironrdp_rdpeudp_tokio::UdpTlsConfig::new("localhost".into()));
            udp.connect(address, "localhost".into(), config, tls).await.expect("no UDP");
            tunnel = udp.take_transport();
            Ok(ironrdp_connector::MultitransportResult::Success)
        },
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
    if tunnel.is_some() {
        stage.enable_reliable_udp_dvc_tunnel()?;
    }
    let mut image = DecodedImage::new(PixelFormat::RgbA32, PAGE.0, PAGE.1);
    let text = ClipboardFormatId::CF_UNICODETEXT;
    // The server is ready for the clipboard as soon as the client is connected.
    let copies = tokio::time::sleep(Duration::from_millis(100));
    tokio::pin!(copies);
    let mut copied = false;
    let mut speaks = tokio::time::interval(Duration::from_millis(20));
    loop {
        let outputs = tokio::select! {
            () = &mut copies, if !copied => {
                copied = true;
                let clipboard = stage.get_svc_processor_mut::<CliprdrClient>().unwrap();
                let messages = clipboard.initiate_copy(&[ClipboardFormat::new(text)])?;
                vec![ActiveStageOutput::ResponseFrame(stage.process_svc_processor_messages(messages)?)]
            }
            _ = speaks.tick() => {
                let microphone = stage.get_dvc::<Microphone>().filter(|channel| channel.processor().0);
                let Some(channel) = microphone.map(|channel| channel.channel_id()) else { continue };
                let sound = [&[6], name.as_bytes()].concat();
                let messages = encode_dvc_messages(channel, vec![Box::new(Raw(sound))], ironrdp_svc::ChannelFlags::empty())?;
                vec![ActiveStageOutput::ResponseFrame(stage.encode_dvc_messages(messages)?)]
            }
            Some((message, bytes)) = clipboard.recv() => {
                let clipboard = stage.get_svc_processor_mut::<CliprdrClient>().unwrap();
                let messages = match message {
                    Message::Ask { .. } => clipboard.submit_format_data(FormatDataResponse::new_data(name.as_bytes().to_vec()))?,
                    Message::Copied if bytes != b"[]" => clipboard.initiate_paste(text)?,
                    Message::Data { ok: true } => {
                        let _ = pasted.send(Shown::Pasted(bytes[0]));
                        continue;
                    }
                    _ => continue,
                };
                vec![ActiveStageOutput::ResponseFrame(stage.process_svc_processor_messages(messages)?)]
            }
            Some(payload) = async { tunnel.as_mut().unwrap().recv().await }, if tunnel.is_some() && left > 0 => {
                left -= 1;
                let _ = over_udp.send(Shown::OverUdp);
                let (batch, outputs) = stage.process_dvc_tunnel(&mut image, SoftSyncTunnelType::RELIABLE_UDP, &payload)?;
                for message in batch.into_messages() {
                    tunnel.as_ref().unwrap().send(message.encode_unframed_pdu()?).await?;
                }
                outputs
            }
            pdu = framed.read_pdu() => {
                let (action, payload) = pdu?;
                stage.process(&mut image, action, &payload, None)?
            }
            Some(input) = input.recv() => stage.process_fastpath_input(&mut image, &[input])?,
        };
        for output in outputs {
            match output {
                ActiveStageOutput::ResponseFrame(frame) => framed.write_all(&frame).await?,
                ActiveStageOutput::DeactivateAll => anyhow::bail!("the server deactivated the client"),
                ActiveStageOutput::AutoDetect(AutoDetectRequest::NetworkCharacteristicsResult { bandwidth_kbps: Some(speed), .. }) => {
                    let _ = cookies.send(Shown::Speed(speed));
                }
                ActiveStageOutput::AutoReconnectCookie(cookie) => drop(cookies.send(Shown::MayComeBack(cookie))),
                ActiveStageOutput::Terminate(reason) => anyhow::bail!("the session ended: {reason:?}"),
                _ => {}
            }
        }
    }
}

/// The Mac: what is on its screen, and who is logged in.
struct World {
    screen: u32,
    locked: HashMap<u32, bool>,
    /// The person whose card is in the reader, and whether it was given its PIN.
    card: Option<(u32, bool)>,
    /// The agents that connect next, by the socket that they connect to.
    next: [VecDeque<u32>; 2],
    /// Of the client's monitors, as the last desktop was told.
    scales: Vec<Option<u16>>,
    /// The client's keyboard, as the last desktop was told.
    keyboard: u32,
}

impl World {
    /// What is on the screen is private while someone else is connected.
    fn open(&self) -> HashSet<u32> {
        self.locked.iter().filter(|(_, locked)| !**locked).map(|(uid, _)| *uid).collect()
    }
}

type TheMac = Arc<Mutex<World>>;

const SHORT: Duration = Duration::from_millis(80);

fn later(mac: &TheMac, what: impl FnOnce(&mut World) + Send + 'static) {
    let mac = Arc::clone(mac);
    std::thread::spawn(move || {
        std::thread::sleep(SHORT);
        what(&mut mac.lock().unwrap());
    });
}

struct FakeMac(TheMac);
struct FakeCard(TheMac);

impl Drop for FakeCard {
    fn drop(&mut self) {
        self.0.lock().unwrap().card = None;
    }
}

impl manager::Card for FakeCard {
    fn pin(&self) -> Pin {
        Pin("123456".to_owned().into())
    }
    fn was_read(&self) -> bool {
        true
    }
    fn was_opened(&self) -> bool {
        self.0.lock().unwrap().card.is_some_and(|(_, opened)| opened)
    }
    fn refusals(&self) -> u8 {
        0
    }
}

impl Facts for FakeMac {
    fn has_card(&self, _: u32) -> bool {
        true
    }
    fn has_desktop(&self, _: u32) -> bool {
        true
    }
}

fn person(uid: u32) -> Person {
    let account = if uid == ANN { "ann" } else { "bob" };
    Person { uid, account: account.into(), name: account.into() }
}

#[async_trait::async_trait(?Send)]
impl manager::Mac for FakeMac {
    fn screen(&self) -> Option<Screen> {
        Some(match self.0.lock().unwrap().screen {
            LOGIN_WINDOW => Screen::LoginWindow,
            uid => Screen::Person(person(uid)),
        })
    }
    fn person(&self, name: &[String], _: &str) -> Result<Person> {
        match name[0].as_str() {
            "ann" => Ok(person(ANN)),
            "bob" => Ok(person(BOB)),
            _ => anyhow::bail!("nobody"),
        }
    }
    fn is_service(&self, _: &UnixStream) -> bool {
        true
    }
    fn agent(&self, _: &UnixStream) -> Option<u32> {
        self.0.lock().unwrap().next[0].pop_front()
    }
    async fn insert_card(&self, person: &Person) -> Result<Box<dyn manager::Card + Send>> {
        self.0.lock().unwrap().card = Some((person.uid, false));
        Ok(Box::new(FakeCard(Arc::clone(&self.0))))
    }
    fn may_check(&self, _: &UnixStream) -> bool {
        true
    }
    fn look(&self) -> (Result<Vec<Account>>, System) {
        let account = |uid| Account {
            uid,
            account: person(uid).account,
            users: vec![person(uid).name],
            may_log_on: true,
            has_card: true,
            logged_in: true,
        };
        (Ok(vec![account(ANN), account(BOB)]), System { card_reader: true, ..System::default() })
    }
    fn start_agent(&self, _: u32) {}
    fn end_session(&self, _: u32) {}
}

/// What the desktops send without loss: one color.
const SHARP: Area = Area { left: 64, top: 32, width: 64, height: 32 };

struct FakeDesktop {
    mac: TheMac,
    uid: u32,
    shown: Option<(u32, u8, Outgoing)>,
    /// It has read the file, and does the next thing when it hears its person.
    read: bool,
    /// Its own person has signed something.
    signed: bool,
}

impl FakeDesktop {
    fn picture(&self, key: bool) {
        let Some((show, monitors, to)) = &self.shown else { return };
        // What macOS captures is what is on the screen.
        let on_screen = self.mac.lock().unwrap().screen;
        for monitor in 0..*monitors {
            let picture = FromAgent::Picture { show: *show, monitor, width: width(on_screen), height: HEIGHT, key, areas: vec![SHARP] };
            let whose = ((width(on_screen) - 1600) / 16) as u8;
            let _ = to.send((picture, vec![0, 0, 0, 1, 0x65, whose]));
            let tile = ClearCodecEncoder::new().encode(&[10, 20, whose, 255].repeat(64 * 32), 64, 32);
            let areas = vec![(SHARP, tile.len() as u32); 2];
            let sharp = FromAgent::Sharp { show: *show, monitor, width: width(on_screen), height: HEIGHT, areas };
            let _ = to.send((sharp, tile.repeat(2)));
        }
    }
}

impl Desktop for FakeDesktop {
    fn show(&mut self, wanted: &Wanted, to: &Outgoing) {
        self.shown = Some((wanted.show, wanted.monitors.len() as u8, to.clone()));
        let mut mac = self.mac.lock().unwrap();
        mac.scales = wanted.monitors.iter().map(|monitor| monitor.scale).collect();
        mac.keyboard = wanted.keyboard.layout;
        drop(mac);
        self.picture(true);
    }
    fn check(&mut self) -> Result<()> {
        Ok(())
    }
    fn hide(&mut self) {
        self.shown = None;
    }
    fn lock(&mut self) {
        let uid = self.uid;
        later(&self.mac, move |mac| {
            mac.locked.insert(uid, true);
        });
    }
    fn state(&self) -> (bool, bool) {
        let mac = self.mac.lock().unwrap();
        if self.uid == LOGIN_WINDOW { (true, true) } else { (mac.locked[&self.uid], mac.screen == self.uid) }
    }
    fn show_login_window(&mut self) {
        let uid = self.uid;
        later(&self.mac, move |mac| {
            mac.locked.insert(uid, true);
            mac.screen = LOGIN_WINDOW;
        });
    }
    fn allowed(&self) -> (bool, bool) {
        (true, true)
    }
    fn ask(&self, _: &str, _: Arc<AtomicBool>, answer: Box<dyn FnOnce(bool) + Send>) {
        later(&self.mac, |_| answer(true));
    }
    fn type_pin(&self, _: Pin) {
        later(&self.mac, |mac| {
            let Some((uid, opened)) = &mut mac.card else { return };
            *opened = true;
            let uid = *uid;
            if mac.screen == LOGIN_WINDOW || mac.screen == uid {
                mac.screen = uid;
                mac.locked.insert(uid, false);
            }
        });
    }
    fn set_bitrate(&mut self, _: u32) {}
    fn seen(&mut self, _: usize) {
        self.picture(false);
    }
    fn seen_sharp(&mut self, _: usize) {}
    fn input(&mut self, _: &ToAgent) {}
    fn device(&mut self, message: ToAgent, bytes: Vec<u8>, permit: u32, to: &Outgoing) {
        let whose = vec![(self.uid - 500) as u8; 4];
        let (answer, bytes) = match message {
            ToAgent::Sound { compressed } => (FromAgent::Sound { permit, compressed }, whose),
            ToAgent::Clipboard(message) => {
                let (message, bytes) = match message {
                    Message::Copied => (Message::Ask { format: 13 }, vec![]),
                    // It pastes what its own person has copied, and copies something then.
                    Message::Data { ok } => {
                        assert!(ok);
                        assert_eq!(bytes, person(self.uid).name.as_bytes());
                        (Message::Copied, serde_json::to_vec(&[Format { id: 13, name: None }]).unwrap())
                    }
                    Message::Ask { format: 13 } => (Message::Data { ok: true }, whose),
                    _ => return,
                };
                (FromAgent::Clipboard { permit, message }, bytes)
            }
            // It reads a file of its own person, and makes a folder once they have signed something and it hears them.
            ToAgent::Drives => {
                let name = person(self.uid).name;
                assert_eq!(serde_json::from_slice::<Vec<Drive>>(&bytes).unwrap(), [Drive { id: 7, name }]);
                let work = Work::Read { file: "\\file".into(), position: 0, length: 100 };
                (FromAgent::Work { permit, ask: 0, drive: 7, work }, vec![])
            }
            ToAgent::Worked { ask: 0, refused: None } => {
                assert_eq!(bytes, person(self.uid).name.as_bytes());
                self.read = true;
                return;
            }
            ToAgent::Watch(recorder) => (FromAgent::InUse { permit, recorder, used: true }, vec![]),
            ToAgent::Microphone { .. } => {
                assert_eq!(bytes, person(self.uid).name.as_bytes());
                if !(self.signed && std::mem::take(&mut self.read)) {
                    return;
                }
                let work = Work::CreateFolder { folder: format!("\\{}", self.uid) };
                (FromAgent::Work { permit, ask: 1, drive: 7, work }, vec![])
            }
            ToAgent::Authenticator => (FromAgent::Authenticate { permit, ask: 3 }, b"sign".to_vec()),
            ToAgent::Authenticated { ask: 3, done: true } => {
                assert_eq!(bytes, person(self.uid).name.as_bytes());
                self.signed = true;
                (FromAgent::Authenticated { permit, ask: 3 }, vec![])
            }
            // It prints more than fits into one write.
            ToAgent::Printers => {
                let printers = serde_json::from_slice::<Vec<Printer>>(&bytes).unwrap();
                assert_eq!((printers.len(), printers[0].id, &printers[0].name), (1, 8, &person(self.uid).name));
                let job = self.uid.to_le_bytes().repeat(50_000);
                (FromAgent::Print { permit, ask: 2, printer: 8 }, job)
            }
            ToAgent::Worked { ask: 1 | 2, refused: None } => return,
            // The client has left.
            ToAgent::Worked { refused: Some(_), .. } | ToAgent::Authenticated { done: false, .. } => return,
            other => panic!("not expected: {other:?}"),
        };
        let _ = to.send((answer, bytes));
    }
}

/// Someone who connects.
struct Someone {
    pages: u32,
    cookie: Option<ServerAutoReconnect>,
    shown: UnboundedReceiver<Shown>,
    keys: UnboundedSender<FastPathInputEvent>,
    client: tokio::task::JoinHandle<Result<()>>,
}

impl Someone {
    fn comes(name: &'static str, address: SocketAddr) -> Self {
        Self::comes_with(name, How::Plain, address)
    }

    fn comes_with(name: &'static str, how: How, address: SocketAddr) -> Self {
        let ((to, shown), (keys, pressed)) = (unbounded_channel(), unbounded_channel());
        Self { pages: 0, cookie: None, shown, keys, client: tokio::task::spawn_local(client(name, how, address, to, pressed)) }
    }

    /// Presses Return on every page until the desktop is there, with its clipboard, sound, drive, printer, microphone and authenticator. Nobody else's may show
    /// on the way.
    async fn gets_to(&mut self, uid: u32, mac: &TheMac) {
        let mut presses = tokio::time::interval(Duration::from_millis(50));
        let end = tokio::time::sleep(Duration::from_secs(8));
        tokio::pin!(end);
        let (mut there, mut pasted, mut heard, mut made, mut printed) = (false, false, false, false, false);
        while !(there && pasted && heard && made && printed) {
            tokio::select! {
                shown = self.shown.recv() => match shown {
                    Some(Shown::Screen(now, _)) if now == u32::from(width(uid)) => {
                        assert_eq!(mac.lock().unwrap().open(), HashSet::from([uid]));
                        there = true;
                    }
                    Some(Shown::MayComeBack(cookie)) => self.cookie = Some(cookie),
                    Some(Shown::Pasted(from)) => {
                        assert_eq!(u32::from(from) + 500, uid);
                        pasted = true;
                    }
                    Some(Shown::Heard(from)) => {
                        assert_eq!(u32::from(from) + 500, uid);
                        heard = true;
                    }
                    Some(Shown::Folder(from)) => {
                        assert_eq!(from, format!("\\{uid}"));
                        made = true;
                    }
                    Some(Shown::Printed(job)) => {
                        assert_eq!(job, uid.to_le_bytes().repeat(50_000));
                        printed = true;
                    }
                    Some(Shown::Screen(now, _)) => {
                        assert_eq!(now, u32::from(PAGE.0), "not a page");
                        self.pages += 1;
                    }
                    Some(_) => {}
                    None => panic!("the client ended: {:?}", (&mut self.client).await),
                },
                _ = presses.tick(), if !there => {
                    for flags in [KeyboardFlags::empty(), KeyboardFlags::RELEASE] {
                        let _ = self.keys.send(FastPathInputEvent::KeyboardEvent(flags, 0x1C));
                    }
                }
                () = &mut end => panic!("it takes too long"),
            }
        }
    }

    /// Nothing but the own desktop is there until the end, which the server gives a reason for.
    async fn is_sent_away(mut self, uid: u32) {
        while let Some(shown) = self.shown.recv().await {
            match shown {
                Shown::Screen(now, _) => assert_eq!(now, u32::from(width(uid))),
                Shown::Pasted(from) | Shown::Heard(from) | Shown::Sharp(from) => assert_eq!(u32::from(from) + 500, uid),
                Shown::Folder(from) => assert_eq!(from, format!("\\{uid}")),
                Shown::Printed(job) => assert_eq!(job, uid.to_le_bytes().repeat(50_000)),
                Shown::Surface(..) | Shown::Picture | Shown::MayComeBack(_) | Shown::OverUdp | Shown::Speed(_) => {}
            }
        }
        let end = self.client.await.unwrap().unwrap_err().to_string();
        assert!(end.contains("session ended") && end.to_lowercase().contains("another"), "{end}");
    }
}

/// Runs the service on a Mac of two people, for `work`.
async fn with_the_service(name: &str, work: impl AsyncFnOnce(&TheMac, SocketAddr)) -> Result<()> {
    if let Ok(filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    }
    let folder = std::env::temp_dir().join(format!("connection-test-{}-{name}", std::process::id()));
    let places = Places::new(&folder);
    std::fs::create_dir_all(places.service_folder())?;
    let tls::Tls { acceptor: tls, certificate, .. } = tls::open(&folder, "localhost", None)?;
    let mac: TheMac = Arc::new(Mutex::new(World {
        screen: LOGIN_WINDOW,
        locked: HashMap::from([(ANN, true), (BOB, true)]),
        card: None,
        next: Default::default(),
        scales: Vec::new(),
        keyboard: 0,
    }));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let udp = Udp::listen(address, Arc::clone(tls.config())).await?;
    // SAFETY: it can't fail.
    let me = unsafe { libc::geteuid() };
    let work = async {
        tokio::task::spawn_local(manager_runs(FakeMac(Arc::clone(&mac)), folder.clone()));
        let agents = Arc::clone(&mac);
        let check: peers::Check = Box::new(move |_| agents.lock().unwrap().next[1].pop_front());
        tokio::task::spawn_local(run(listener, Some(udp), crate::limits::Limits::default(), vec![], Some(certificate), Security::None(tls), Places::new(&folder), me, check));
        while !places.agents().exists() || !places.desktops().exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for uid in [LOGIN_WINDOW, ANN, BOB] {
            for next in &mut mac.lock().unwrap().next {
                next.push_back(uid);
            }
            let (folder, desktop) = (folder.clone(), FakeDesktop { mac: Arc::clone(&mac), uid, shown: None, read: false, signed: false });
            tokio::task::spawn_local(async move {
                agent::serve::run(&Places::new(&folder), me, me, desktop).await;
            });
            while mac.lock().unwrap().next.iter().any(|next| !next.is_empty()) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        // The service is there, and so are the agents.
        let found = manager::check::ask(&places, me).await.unwrap();
        assert_eq!(found.len(), 6, "{found:?}");
        assert!(found.iter().all(|found| found.level == link::check::Level::Good), "{found:?}");
        work(&mac, address).await;
    };
    let work = tokio::time::timeout(Duration::from_secs(50), work);
    let done = tokio::task::LocalSet::new().run_until(work).await;
    let _ = std::fs::remove_dir_all(folder);
    done.context("it takes too long")
}


async fn all_leave(mac: &TheMac) {
    while !mac.lock().unwrap().open().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Two people take the Mac from each other 10 times. Nobody who comes has to connect a second time, and nobody sees the
/// other one's desktop.
#[tokio::test]
async fn two_people_change_ten_times() -> Result<()> {
    with_the_service("change", async |mac, address| {
        let mut before = Someone::comes("ann", address);
        before.gets_to(ANN, mac).await;
        assert_eq!(before.pages, 0, "nobody else is there: the desktop is the first thing to see");
        for change in 1..=10 {
            let (name, uid, other) = if change % 2 == 0 { ("ann", ANN, BOB) } else { ("bob", BOB, ANN) };
            let mut now = Someone::comes(name, address);
            tokio::join!(now.gets_to(uid, mac), before.is_sent_away(other));
            before = now;
        }
        // The last one closes the window.
        before.client.abort();
        all_leave(mac).await;
    })
    .await
}

#[tokio::test]
async fn a_client_comes_back_when_its_connection_breaks() -> Result<()> {
    with_the_service("back", async |mac, address| {
        let mut before = Someone::comes("ann", address);
        before.gets_to(ANN, mac).await;
        let cookie = before.cookie.take().expect("it doesn't know how to come back");
        // The service finds out later.
        let mut now = Someone::comes_with("ann", How::ComesBack(cookie.clone()), address);
        now.gets_to(ANN, mac).await;
        assert_eq!(now.pages, 0);
        assert_eq!(mac.lock().unwrap().scales, [Some(125)]);
        assert_eq!(mac.lock().unwrap().keyboard, GERMAN);
        assert!(now.cookie.take().is_some_and(|next| next != cookie));
        now.client.abort();
        before.client.abort();
        all_leave(mac).await;
        // It says nothing about who comes with it.
        let mut other = Someone::comes_with("bob", How::ComesBack(cookie), address);
        other.gets_to(BOB, mac).await;
        other.client.abort();
        all_leave(mac).await;
    })
    .await
}

#[tokio::test]
async fn every_kind_of_client_gets_what_it_can_show() -> Result<()> {
    with_the_service("kinds", async |mac, address| {
        // One who uses two monitors gets a desktop on each of them.
        let mut wide = Someone::comes_with("ann", How::TwoMonitors, address);
        let (mut screen, mut surfaces) = (None, 0);
        while surfaces < 2 {
            let next = tokio::time::timeout(Duration::from_secs(8), wide.shown.recv()).await.expect("no desktop");
            match next.expect("the client ended") {
                Shown::Screen(width, height) => screen = Some((width, height)),
                Shown::Surface(now, height) if (now, height) == (width(ANN), HEIGHT) => surfaces += 1,
                Shown::Surface(now, height) => assert_eq!((now, height), PAGE),
                _ => {}
            }
        }
        assert_eq!(screen, Some((640 + u32::from(PAGE.0), PAGE.1.into())));
        assert_eq!(mac.lock().unwrap().scales, [Some(100), Some(150)]);
        wide.client.abort();
        all_leave(mac).await;
        // One gets the pictures over UDP, and over TCP again when nothing gets through. Unlike mstsc, this client doesn't
        // take that. It comes again, and gets everything over TCP.
        let mut fast = Someone::comes_with("ann", How::Udp, address);
        let mut over_udp = 0;
        while let Some(shown) = tokio::time::timeout(Duration::from_secs(8), fast.shown.recv()).await.expect("no end") {
            over_udp += u32::from(matches!(shown, Shown::OverUdp));
        }
        assert_eq!(over_udp, OVER_UDP);
        let end = format!("{:?}", fast.client.await.unwrap().unwrap_err());
        assert!(end.contains("TCP data for a channel selected by Soft-Sync"), "{end}");
        all_leave(mac).await;
        let mut fast = Someone::comes_with("ann", How::Udp, address);
        // More parts than the client counts to.
        let (mut pictures, mut sharp) = (0, 0);
        while pictures < 20 || sharp < 300 {
            let shown = tokio::time::timeout(Duration::from_secs(8), fast.shown.recv()).await.expect("no picture");
            match shown.expect("the client ended") {
                Shown::OverUdp => panic!("it was offered UDP again"),
                Shown::Picture => pictures += 1,
                Shown::Sharp(_) => sharp += 1,
                _ => {}
            }
        }
        fast.client.abort();
        all_leave(mac).await;
        // Someone without a Mac account gets one page, and leaves with Esc.
        let nobody = Someone::comes("nobody", address);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = nobody.keys.send(FastPathInputEvent::KeyboardEvent(KeyboardFlags::empty(), 0x01));
        assert!(nobody.client.await.unwrap().is_err());
        // One that can't show that page doesn't stay.
        let blind = Someone::comes(BLIND, address);
        let end = tokio::time::timeout(Duration::from_secs(8), blind.client).await.expect("it stays").unwrap();
        assert!(end.unwrap_err().to_string().contains("session ended"));
        assert!(mac.lock().unwrap().open().is_empty());
    })
    .await
}

async fn manager_runs(mac: FakeMac, folder: PathBuf) {
    manager::run(mac, &Places::new(&folder)).await.unwrap();
}

#[test]
fn clients_can_leave_out_the_domain() {
    let names = ["mac.example.com", "MAC", "other"].map(str::to_owned).to_vec();
    assert_eq!(crate::with_short(names), ["mac.example.com", "mac", "other"]);
}
