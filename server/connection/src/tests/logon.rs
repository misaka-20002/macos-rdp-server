//! Logons with Kerberos: a real client and the service's own server, against a small domain controller.

use ironrdp_tokio::reqwest::ReqwestNetworkClient;
use ironrdp_tokio::NetworkClient as _;
use kdc::config::{DomainUser, KerberosServer};
use picky_krb::crypto::CipherSuite;
use sspi::generator::NetworkRequest;
use sspi::kerberos::ServerProperties;
use sspi::network_client::NetworkProtocol;
use sspi::{AuthIdentity, CredentialsBuffers, KdcResolution, KerberosConfig, Username};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::*;

const REALM: &str = "EXAMPLE.COM";

async fn domain_controller(config: KerberosServer) -> Result<SocketAddr> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let config = config.clone();
            tokio::spawn(async move {
                let length = stream.read_u32().await?;
                let mut message = length.to_be_bytes().to_vec();
                message.resize(4 + length as usize, 0);
                stream.read_exact(&mut message[4..]).await?;
                let request = picky_krb::messages::KdcProxyMessage::from_raw_kerb_message(&message).expect("a request");
                let answer = kdc::handle_kdc_proxy_message(request, &config, "localhost").expect("an answer");
                stream.write_all(&answer.kerb_message.0 .0).await?;
                stream.flush().await
            });
        }
    });
    Ok(address)
}

#[derive(Clone, Copy, PartialEq)]
enum Logon {
    Kerberos,
    /// As mstsc's /remoteGuard.
    RemoteGuard,
    Ntlm,
    /// TLS without CredSSP.
    NoLogon,
}

/// Logs Alice on. Who the service says it is, or what the client or the service says is wrong.
async fn log_on(how: Logon) -> Result<Option<(Vec<String>, String)>> {
    let account = |name: &str, password: &str| DomainUser {
        username: format!("{name}@{REALM}"),
        password: password.to_owned().into(),
        salt: format!("{REALM}{name}"),
    };
    // This domain controller knows an account by the first part of its name.
    let service = account("TERMSRV", "service-password");
    let key = CipherSuite::Aes256CtsHmacSha196
        .cipher()
        .generate_key_from_password(b"service-password", service.salt.as_bytes())?;
    let kdc = domain_controller(KerberosServer {
        realm: REALM.to_owned(),
        users: vec![account("alice", "alice-password"), service.clone()],
        max_time_skew: 300,
        krbtgt_key: vec![7; 32].into(),
        ticket_decryption_key: Some(key.to_vec().into()),
        service_user: Some(service),
    })
    .await?;
    let kdc = format!("tcp://{kdc}");

    // For the Mac's own ticket, as the computer account has it.
    let username = Username::new_down_level_logon_name("TERMSRV", REALM)?;
    let identity = AuthIdentity { username, password: "service-password".to_owned().into() };
    let own = Some(CredentialsBuffers::AuthIdentity(identity.into()));
    let mut server_properties =
        ServerProperties::new(&["TERMSRV", "localhost"], own, Duration::from_secs(300), None, Arc::default())?;
    server_properties.add_service_key(&["TERMSRV", "localhost"], key.to_vec().into())?;
    let kerberos_config = KerberosConfig::new(KdcResolution::KdcUrl(Some(kdc.parse()?)), "localhost".into());
    let computer = link::check::Computer {
        account: "TERMSRV".into(),
        name: "localhost".into(),
        realm: REALM.into(),
        has_name: true,
        days: None,
        trouble: None,
    };
    let domain = Domain {
        config: watch::channel(KerberosServerConfig { kerberos_config, server_properties }).1,
        computer: watch::channel(computer).1,
    };

    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let next = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let folder = std::env::temp_dir().join(format!("connection-logon-{}-{next}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let tls = tls::open(&folder, "localhost", None);
    std::fs::remove_dir_all(&folder)?;
    let tls = tls?;
    let public_key = tls.public_key.clone();

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let service = async {
        let (stream, _) = listener.accept().await?;
        let (events, _hub) = unbounded_channel();
        let (who, events) = (Who::default(), ToHub { client: 1, events });
        let security = Security::Kerberos(tls.acceptor, tls.public_key, domain);
        let mut server = server(address, security, &who, Arc::default(), &Arc::default(), &events);
        server.run_connection_handshake(stream).await?;
        let who = who.lock().unwrap().clone();
        anyhow::Ok(who)
    };
    let client = async {
        let mut config = config("alice", &How::Plain);
        config.enable_credssp = how != Logon::NoLogon;
        config.enable_tls = how == Logon::NoLogon;
        config.domain = Some(REALM.to_owned());
        config.credentials =
            Credentials::UsernamePassword { username: "alice".into(), password: "alice-password".into() };
        let mut connector = ClientConnector::new(config, (Ipv4Addr::LOCALHOST, 0).into());
        if how == Logon::RemoteGuard {
            connector = connector.with_remote_guard(DrdynvcClient::new())?;
        }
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
        let kerberos = matches!(how, Logon::Kerberos | Logon::RemoteGuard)
            .then(|| ironrdp_connector::credssp::KerberosConfig::new_with_kdc_url(Some(kdc), "client.example.com".into()))
            .transpose()?;
        let mut framed = TokioFramed::new(stream);
        let network = &mut ReqwestNetworkClient::new();
        ironrdp_tokio::connect_finalize(upgraded, connector, &mut framed, network, "localhost".into(), public_key, kerberos)
            .await?;
        anyhow::Ok(())
    };
    let both = async {
        tokio::pin!(service);
        tokio::select! {
            who = &mut service => who,
            // The service has the last word if the client only finds the connection closed.
            client = client => match client {
                Ok(()) => service.await,
                Err(error) => Err(error),
            },
        }
    };
    tokio::time::timeout(Duration::from_secs(10), both).await.context("the logon does not end")?
}

#[tokio::test]
async fn a_ticket_logs_its_person_on() -> Result<()> {
    assert_eq!(log_on(Logon::Kerberos).await?, Some((vec!["alice".to_owned()], REALM.to_owned())));
    Ok(())
}

#[tokio::test]
async fn nobody_gets_in_without_a_ticket() {
    for how in [Logon::Ntlm, Logon::NoLogon] {
        let error = format!("{:#}", log_on(how).await.unwrap_err());
        assert!(!error.contains("does not end"), "{error}");
    }
}

/// This domain controller has no computer accounts, so the client stops after the service has confirmed Remote Credential
/// Guard. The logon itself is tested in sspi, with one that has them.
#[tokio::test]
async fn remote_credential_guard_is_confirmed() {
    if let Err(error) = log_on(Logon::RemoteGuard).await {
        let error = format!("{error:#}");
        assert!(error.contains("sname") || error.contains("HOST"), "{error}");
    }
}

fn question(address: SocketAddr) -> Result<NetworkRequest> {
    let url = format!("tcp://{address}").parse()?;
    Ok(NetworkRequest { protocol: NetworkProtocol::Tcp, url, data: b"question".to_vec() })
}

#[tokio::test]
async fn a_domain_controller_that_fails_once_is_asked_again() -> Result<()> {
    let kdc = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let request = question(kdc.local_addr()?)?;
    let serve = async {
        drop(kdc.accept().await?);
        let (mut client, _) = kdc.accept().await?;
        let mut question = [0; 8];
        client.read_exact(&mut question).await?;
        assert_eq!(&question, b"question");
        client.write_all(b"\0\0\0\x06answer").await?;
        anyhow::Ok(())
    };
    let mut client = ReqwestNetworkClient::new();
    let (served, answer) = tokio::join!(serve, client.send(&request));
    served?;
    assert_eq!(answer?, b"\0\0\0\x06answer");
    Ok(())
}

/// And sooner the next time.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_silent_domain_controller_is_given_up_soon() -> Result<()> {
    // Once its queue is full, a listener that accepts nobody leaves further connections without an answer.
    let socket = tokio::net::TcpSocket::new_v4()?;
    socket.bind((Ipv4Addr::LOCALHOST, 0).into())?;
    let kdc = socket.listen(0)?;
    let address = kdc.local_addr()?;
    let mut waiting = Vec::new();
    while let Ok(client) = tokio::time::timeout(Duration::from_millis(200), TcpStream::connect(address)).await {
        waiting.push(client?);
    }
    let request = question(address)?;
    let mut client = ReqwestNetworkClient::new();
    for (least, most) in [(1500, 4000), (300, 1400)] {
        let asked = std::time::Instant::now();
        assert!(client.send(&request).await.is_err());
        let took = asked.elapsed().as_millis();
        assert!((least..most).contains(&took), "{took} ms");
    }
    Ok(())
}
