//! The server of one Mac account behind the front door (`--session-socket`): instead of listening on the network, it
//! takes the clients that [`crate::front_door`] has logged on, through a private Unix socket.
//!
//! Each connection starts with a PROXY protocol v2 header that names the client. Then come its Connection Request and
//! what it sends inside TLS. Nothing here checks a password or ticket, so only root, which runs the front door, and
//! the account itself, which could already do anything the session can, may connect.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use ironrdp_server::{ConnectionSource, IncomingConnection, TransportTls};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, Semaphore};
use tracing::{info, warn};

/// File name of the socket, next to config.env.
pub const SOCKET_NAME: &str = "session.sock";

const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections whose header is still being read, and ones waiting for the server, at most.
const MAX_WAITING: usize = 16;

pub struct SessionSource(mpsc::Receiver<(UnixStream, SocketAddr)>);

impl SessionSource {
    /// Must run inside a tokio runtime.
    pub fn bind(path: &Path) -> anyhow::Result<Self> {
        let listener = local_bind(path)?;
        let (tx, rx) = mpsc::channel(MAX_WAITING);
        tokio::spawn(listen(listener, tx));
        info!(path = %path.display(), "taking clients from the front door only (--session-socket)");
        Ok(Self(rx))
    }
}

fn local_bind(path: &Path) -> anyhow::Result<UnixListener> {
    crate::local_socket::bind_private(path).with_context(|| format!("bind the session socket {}", path.display()))
}

#[async_trait::async_trait]
impl ConnectionSource for SessionSource {
    type Stream = UnixStream;

    // Cancel safe: `Receiver::recv` is, and headers are read in tasks of their own.
    async fn accept(&mut self) -> io::Result<Option<IncomingConnection<UnixStream>>> {
        Ok(self
            .0
            .recv()
            .await
            .map(|(stream, client)| IncomingConnection::new(stream, TransportTls::Authenticated, Some(client))))
    }
}

async fn listen(listener: UnixListener, tx: mpsc::Sender<(UnixStream, SocketAddr)>) {
    let reading = Arc::new(Semaphore::new(MAX_WAITING));
    loop {
        let mut stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                warn!(%error, "session socket: accept failed");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        if !crate::local_socket::peer_allowed(&stream, true) {
            warn!("session socket: refused a connection from another user");
            continue;
        }
        let Ok(permit) = Arc::clone(&reading).try_acquire_owned() else {
            warn!("session socket: too many connections still sending their header; closed one");
            continue;
        };
        let tx = tx.clone();
        tokio::spawn(async move {
            let _permit = permit;
            match tokio::time::timeout(HEADER_TIMEOUT, crate::relay_socket::read_header(&mut stream)).await {
                Ok(Ok(client)) => {
                    if tx.try_send((stream, client)).is_err() {
                        warn!(%client, "session socket: too many clients waiting; closed one");
                    }
                }
                Ok(Err(error)) => warn!(%error, "session socket: refused a connection with a bad header"),
                Err(_) => warn!("session socket: no header within {HEADER_TIMEOUT:?}; closed"),
            }
        });
    }
}
