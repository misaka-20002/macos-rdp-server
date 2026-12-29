use core::net::{IpAddr, Ipv4Addr};
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use ironrdp_connector::sspi::{self, Error, ErrorKind};
use ironrdp_connector::{ConnectorResult, custom_err};
use reqwest::Client;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpStream, UdpSocket};
use url::Url;

use crate::NetworkClient;

pub struct ReqwestNetworkClient {
    client: Option<Client>,
}

impl NetworkClient for ReqwestNetworkClient {
    async fn send(&mut self, network_request: &sspi::generator::NetworkRequest) -> ConnectorResult<Vec<u8>> {
        ReqwestNetworkClient::send_request(self, network_request).await
    }
}

impl ReqwestNetworkClient {
    pub fn new() -> Self {
        Self { client: None }
    }

    pub async fn send_request<'a>(
        &'a mut self,
        request: &'a sspi::generator::NetworkRequest,
    ) -> ConnectorResult<Vec<u8>> {
        match &request.protocol {
            sspi::network_client::NetworkProtocol::Tcp => self.send_tcp(&request.url, &request.data).await,
            sspi::network_client::NetworkProtocol::Udp => self.send_udp(&request.url, &request.data).await,
            sspi::network_client::NetworkProtocol::Http | sspi::network_client::NetworkProtocol::Https => {
                self.send_http(&request.url, &request.data).await
            }
        }
    }

    /// (macrdp 41) A KDC that doesn't answer is given up after a while, so that the caller can go on to the next one,
    /// and one that fails at once is asked again: a first connection after a quiet time can fail where the next works.
    async fn send_tcp(&self, url: &Url, data: &[u8]) -> ConnectorResult<Vec<u8>> {
        const TIMEOUT: Duration = Duration::from_secs(5);
        const PAUSE: Duration = Duration::from_millis(200);

        let addr = format!("{}:{}", url.host_str().unwrap_or_default(), url.port().unwrap_or(88));
        let ask = || async {
            match tokio::time::timeout(TIMEOUT, ask_over_tcp(&addr, data)).await {
                Ok(answer) => answer,
                Err(_) => Err(io::ErrorKind::TimedOut.into()),
            }
        };
        let answer = match ask().await {
            Err(error) if error.kind() != io::ErrorKind::TimedOut => {
                tokio::time::sleep(PAUSE).await;
                ask().await
            }
            answer => answer,
        };
        answer
            .map_err(|e| Error::new(ErrorKind::NoAuthenticatingAuthority, format!("{addr}: {e}")))
            .map_err(|e| custom_err!("failed to send KDC request over TCP", e))
    }

    async fn send_udp(&self, url: &Url, data: &[u8]) -> ConnectorResult<Vec<u8>> {
        let udp_socket = UdpSocket::bind((IpAddr::V4(Ipv4Addr::LOCALHOST), 0))
            .await
            .map_err(|e| custom_err!("cannot bind UDP socket", e))?;

        let addr = format!("{}:{}", url.host_str().unwrap_or_default(), url.port().unwrap_or(88));

        udp_socket
            .send_to(data, addr)
            .await
            .map_err(|e| custom_err!("failed to send UDP request", e))?;

        // 48 000 bytes: default maximum token len in Windows
        let mut buf = vec![0; 0xbb80];

        let n = udp_socket
            .recv(&mut buf)
            .await
            .map_err(|e| custom_err!("failed to receive UDP request", e))?;
        let buf = &buf[0..n];

        let mut reply_buf = Vec::with_capacity(n + 4);
        let n = u32::try_from(n).map_err(|e| custom_err!("invalid length", e))?;
        reply_buf.extend_from_slice(&n.to_be_bytes());
        reply_buf.extend_from_slice(buf);

        Ok(reply_buf)
    }

    async fn send_http(&mut self, url: &Url, data: &[u8]) -> ConnectorResult<Vec<u8>> {
        let client = self.client.get_or_insert_with(Client::new);

        let response = client
            .post(url.clone())
            .body(data.to_vec())
            .send()
            .await
            .map_err(|e| custom_err!("failed to send KDC request over proxy", e))?
            .error_for_status()
            .map_err(|e| custom_err!("KdcProxy", e))?;

        let body = response
            .bytes()
            .await
            .map_err(|e| custom_err!("failed to receive KDC response", e))?;

        // The type bytes::Bytes has a special From implementation for Vec<u8>.
        let body = Vec::from(body);

        Ok(body)
    }
}

/// Connects to a KDC. One that is off gives no answer at all, and DNS can go on naming it, so it is remembered: for a
/// while the next logons give it only a moment. It still gets that moment, as it can be the only one or back again.
async fn connect(addr: &str) -> io::Result<TcpStream> {
    const LIMIT: Duration = Duration::from_secs(2);
    const LIMIT_IF_SILENT: Duration = Duration::from_millis(500);
    const REMEMBERED: Duration = Duration::from_secs(10 * 60);
    static SILENT: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());

    let silent = || SILENT.lock().unwrap_or_else(PoisonError::into_inner);
    let was_silent = silent().get(addr).is_some_and(|since| since.elapsed() < REMEMBERED);
    let limit = if was_silent { LIMIT_IF_SILENT } else { LIMIT };
    match tokio::time::timeout(limit, TcpStream::connect(addr)).await {
        Ok(connected) => {
            silent().remove(addr);
            connected
        }
        Err(_) => {
            // From the first time on, so that it gets its full time again now and then.
            if !was_silent {
                silent().insert(addr.to_owned(), Instant::now());
            }
            Err(io::ErrorKind::TimedOut.into())
        }
    }
}

/// The answer with its length in front, as it came.
async fn ask_over_tcp(addr: &str, data: &[u8]) -> io::Result<Vec<u8>> {
    /// Far more than a KDC sends. The length comes before anything that proves who sent it.
    const MAX_LENGTH: u32 = 1024 * 1024;

    let mut stream = connect(addr).await?;
    stream.write_all(data).await?;
    let len = stream.read_u32().await?;
    if len > MAX_LENGTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the KDC's answer is too long",
        ));
    }
    let mut buf = len.to_be_bytes().to_vec();
    let end = buf.len() + usize::try_from(len).map_err(io::Error::other)?;
    buf.resize(end, 0);
    stream.read_exact(&mut buf[4..]).await?;
    Ok(buf)
}

impl Default for ReqwestNetworkClient {
    fn default() -> Self {
        Self::new()
    }
}
