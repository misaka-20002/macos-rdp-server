//! (macrdp 39) Logging a client on in one process and serving its session in another.
//!
//! The front door negotiates security, does the TLS handshake and runs CredSSP ([`admit_client`]). It then passes the
//! client on to a server that takes it as [`TransportTls::Authenticated`]: first [`AdmittedClient::replay`], then what
//! the client sends inside TLS.
//!
//! [`TransportTls::Authenticated`]: crate::TransportTls::Authenticated

use ironrdp_acceptor::{Acceptor, DesktopSize, KerberosAuth};
use ironrdp_connector::Sequence as _;
use ironrdp_core::WriteBuf;
use ironrdp_error::ResultExt as _;
use ironrdp_pdu::nego::SecurityProtocol;
use ironrdp_tokio::{FramedWrite as _, TokioFramed};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;

use crate::error::{ServerError, ServerErrorExt as _, ServerErrorKind, ServerResult};

/// A client that logged on with CredSSP.
pub struct AdmittedClient<S> {
    /// What the server has to read before anything from `stream`: the client's X.224 Connection Request, so that it
    /// negotiates the same security again, and what was read from `stream` past the logon.
    pub replay: Vec<u8>,
    pub stream: TlsStream<S>,
}

/// Logs a client on over `stream`. Only tickets that `auth` accepts do.
///
/// `verdict` is told whether CredSSP accepted the client, with the reason if not. It isn't called for a connection that
/// ends before there is a verdict: a port scan, a client whose user is asked about the certificate, one without CredSSP.
///
/// `public_key` is the `subjectPublicKey` of the certificate in `tls`.
/// There is no time limit, so the caller has to set one.
pub async fn admit_client<S>(
    stream: S,
    tls: &TlsAcceptor,
    public_key: Vec<u8>,
    auth: KerberosAuth,
    verdict: impl FnOnce(bool, Option<&str>),
) -> ServerResult<AdmittedClient<S>>
where
    S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
{
    // The size and capabilities belong to a later phase, which the server behind the front door does.
    let mut acceptor = Acceptor::new(
        SecurityProtocol::HYBRID | SecurityProtocol::HYBRID_EX,
        DesktopSize {
            width: 1024,
            height: 768,
        },
        Vec::new(),
        None,
    );
    acceptor.set_remote_guard_support(true);
    // It is not known here whether the server opens the graphics pipeline. A client that is told so and gets none falls
    // back to bitmaps; one that is not told so would never try.
    acceptor.set_graphics_pipeline_offer(true);

    let mut framed = TokioFramed::new(stream);
    let request = framed
        .read_by_hint(&ironrdp_pdu::X224_HINT)
        .await
        .map_err(|e| ServerError::io("read the connection request", e))?;
    let mut confirm = WriteBuf::new();
    let negotiated = negotiate(&mut acceptor, &request, &mut confirm);
    // Also the refusal, when the client offers no CredSSP.
    let sent = framed.write_all(confirm.filled()).await;
    negotiated?;
    sent.map_err(|e| ServerError::io("write the connection confirm", e))?;

    let stream = tls
        .accept(framed.into_inner_no_leftover())
        .await
        .map_err(|e| ServerError::io("TLS handshake", e))?;
    let mut framed = TokioFramed::new(stream);
    acceptor.mark_security_upgrade_as_done();
    let result = ironrdp_acceptor::accept_credssp(
        &mut framed,
        &mut acceptor,
        &mut ironrdp_tokio::reqwest::ReqwestNetworkClient::new(),
        "rdp-client".to_owned().into(),
        public_key,
        Some(auth),
    )
    .await;
    match &result {
        Ok(()) => verdict(true, None),
        Err(error) if ironrdp_acceptor::client_left_credssp(error) => {}
        Err(error) => verdict(false, Some(&error.to_string())),
    }
    result.map_err_kind("accept_credssp", ServerErrorKind::Connector)?;

    let (stream, leftover) = framed.into_inner();
    let mut replay = request.to_vec();
    replay.extend_from_slice(&leftover);
    Ok(AdmittedClient { replay, stream })
}

/// Takes `request` and writes the answer to `confirm`.
fn negotiate(acceptor: &mut Acceptor, request: &[u8], confirm: &mut WriteBuf) -> ServerResult<()> {
    acceptor
        .step(request, None, confirm)
        .and_then(|_| acceptor.step(&[], None, confirm))
        .map(|_| ())
        .map_err_kind("security negotiation", ServerErrorKind::Connector)
}

/// Brings `acceptor` to where it is after CredSSP, from the replayed Connection Request alone. The client got its
/// answer at the front door.
pub(crate) async fn resume_after_logon<S>(framed: &mut TokioFramed<S>, acceptor: &mut Acceptor) -> ServerResult<()>
where
    S: AsyncRead + AsyncWrite + Send + Sync + Unpin,
{
    let request = framed
        .read_by_hint(&ironrdp_pdu::X224_HINT)
        .await
        .map_err(|e| ServerError::io("read the replayed connection request", e))?;
    negotiate(acceptor, &request, &mut WriteBuf::new())?;
    if acceptor
        .reached_security_upgrade()
        .is_none_or(|security| security.is_empty())
    {
        return Err(ServerError::reason(
            "front door",
            "the server has no security to resume",
        ));
    }
    acceptor.mark_security_upgrade_as_done();
    if !acceptor.should_perform_credssp() {
        return Err(ServerError::reason("front door", "the server did not select CredSSP"));
    }
    acceptor.mark_credssp_as_done();
    Ok(())
}
