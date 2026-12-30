//! The client's authenticator, such as Windows Hello or a security key (MS-RDPEWA). The desktop that the client sees
//! writes the requests and reads the answers; here they only get channels: one for each request, as that protocol wants.

use std::collections::HashMap;

use ironrdp_core::{ensure_size, impl_as_any, Encode, EncodeResult, WriteCursor};
use ironrdp_dvc::pdu::CreationStatus;
use ironrdp_dvc::{DvcEncode, DvcMessage, DvcProcessor, DvcServerProcessor};
use ironrdp_pdu::PduResult;
use link::ToAgent;
use tracing::warn;

use crate::channel::{Client, Open};
use crate::devices::Agent;

/// More than a desktop needs at the same time.
const MOST: usize = 16;
/// As in macrdp's own channel.
const LONGEST: usize = 256 * 1024;

#[derive(Default)]
pub struct Authenticator {
    client: Option<Client>,
    /// By the number that the desktop gave it.
    requests: HashMap<u32, Open>,
}

impl Authenticator {
    /// Whether the client has an authenticator is for the desktop to find out.
    pub fn opens(&mut self, client: Client, desktop: Option<&Agent>) {
        self.client = Some(client);
        if let Some(desktop) = desktop {
            self.desktop_comes(desktop);
        }
    }

    pub fn desktop_comes(&self, desktop: &Agent) {
        if self.client.is_some() {
            let _ = desktop.send((ToAgent::Authenticator, Vec::new()));
        }
    }

    /// The client must not go on with what nobody waits for.
    pub fn desktop_goes(&mut self) {
        self.requests.clear();
    }

    pub fn desktop_asks(&mut self, ask: u32, request: Vec<u8>, desktop: &Agent) {
        self.requests.retain(|_, request| !request.is_over());
        let no = |why: &str| {
            warn!(why, "a request for the client's authenticator isn't sent");
            let _ = desktop.send((ToAgent::Authenticated { ask, done: false }, Vec::new()));
        };
        let Some(client) = &self.client else { return no("no client") };
        if self.requests.len() >= MOST {
            return no("too many");
        }
        let channel = Channel { ask, request: Some(request), desktop: Some(desktop.clone()) };
        self.requests.insert(ask, Open::new(client, channel));
    }

    /// Nobody waits for the answer any more, or it is there.
    pub fn desktop_ends(&mut self, ask: u32) {
        self.requests.remove(&ask);
    }
}

/// Has one request, and gets one answer.
struct Channel {
    ask: u32,
    request: Option<Vec<u8>>,
    /// Until it has the answer.
    desktop: Option<Agent>,
}

impl_as_any!(Channel);

impl Channel {
    fn answer(&mut self, done: bool, bytes: Vec<u8>) {
        if let Some(desktop) = self.desktop.take() {
            let _ = desktop.send((ToAgent::Authenticated { ask: self.ask, done }, bytes));
        }
    }
}

impl DvcProcessor for Channel {
    fn channel_name(&self) -> &str {
        "WebAuthN_Channel"
    }

    fn max_message_size(&self) -> Option<usize> {
        Some(LONGEST)
    }

    fn start(&mut self, _: u32) -> PduResult<Vec<DvcMessage>> {
        Ok(self.request.take().into_iter().map(|request| Box::new(Request(request)) as DvcMessage).collect())
    }

    fn process(&mut self, _: u32, answer: &[u8]) -> PduResult<Vec<DvcMessage>> {
        self.answer(true, answer.to_vec());
        Ok(Vec::new())
    }

    fn close(&mut self, _: u32) {
        self.answer(false, Vec::new());
    }
}

impl DvcServerProcessor for Channel {
    fn creation_failed(&mut self, _: u32, _: CreationStatus) {
        self.answer(false, Vec::new());
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.answer(false, Vec::new());
    }
}

struct Request(Vec<u8>);

impl Encode for Request {
    fn encode(&self, dst: &mut WriteCursor<'_>) -> EncodeResult<()> {
        ensure_size!(in: dst, size: self.0.len());
        dst.write_slice(&self.0);
        Ok(())
    }

    fn name(&self) -> &'static str {
        "WebAuthn request"
    }

    fn size(&self) -> usize {
        self.0.len()
    }
}

impl DvcEncode for Request {}
