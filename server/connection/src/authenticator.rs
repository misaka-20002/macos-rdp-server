//! The client's authenticator, such as Windows Hello or a security key (MS-RDPEWA). The desktop that the client sees
//! writes the requests and reads the answers; here they only get channels: one for each request, as that protocol wants.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ironrdp_core::{ensure_size, impl_as_any, Encode, EncodeResult, WriteCursor};
use ironrdp_dvc::pdu::CreationStatus;
use ironrdp_dvc::{DvcEncode, DvcMessage, DvcProcessor, DvcServerProcessor};
use ironrdp_pdu::PduResult;
use ironrdp_server::ServerEvent;
use link::ToAgent;
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;

use crate::devices::Agent;

/// More than a desktop needs at the same time.
const MOST: usize = 16;
/// As in macrdp's own channel.
const LONGEST: usize = 256 * 1024;

type Client = UnboundedSender<ServerEvent>;

#[derive(Default)]
pub struct Authenticator {
    client: Option<Client>,
    /// By the number that the desktop gave it.
    requests: HashMap<u32, Shared>,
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
        self.requests.retain(|_, request| !request.lock().over);
        let no = |why: &str| {
            warn!(why, "a request for the client's authenticator isn't sent");
            let _ = desktop.send((ToAgent::Authenticated { ask, done: false }, Vec::new()));
        };
        let Some(client) = &self.client else { return no("no client") };
        if self.requests.len() >= MOST {
            return no("too many");
        }
        let shared = Shared { client: client.clone(), state: SharedState::default() };
        let state = Arc::clone(&shared.state);
        let channel = Channel { ask, request: Some(request), desktop: Some(desktop.clone()), state };
        let to = client.clone();
        let make = move |id| {
            channel.state().id = Some(id);
            if channel.state().over {
                close(&to, id, &channel.state);
            }
            Box::new(channel) as Box<dyn DvcServerProcessor>
        };
        if client.send(ServerEvent::CreateDynamicChannel(Box::new(make))).is_ok() {
            self.requests.insert(ask, shared);
        }
    }

    /// Nobody waits for the answer any more, or it is there.
    pub fn desktop_ends(&mut self, ask: u32) {
        self.requests.remove(&ask);
    }
}

#[derive(Default)]
struct State {
    /// Once the server has made the channel.
    id: Option<u32>,
    /// The channel is gone, or has to go.
    over: bool,
}

type SharedState = Arc<Mutex<State>>;

fn lock(state: &SharedState) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Closes the channel when it goes.
struct Shared {
    client: Client,
    state: SharedState,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let mut state = self.lock();
        if std::mem::replace(&mut state.over, true) {
            return;
        }
        // One that isn't made yet closes when it is.
        if let Some(channel_id) = state.id {
            close(&self.client, channel_id, &self.state);
        }
    }
}

/// The number may be another channel's by the time that the server does it.
fn close(client: &Client, channel_id: u32, state: &SharedState) {
    let state = Arc::downgrade(state);
    let is_current = Box::new(move || state.upgrade().is_some_and(|state| lock(&state).id == Some(channel_id)));
    let _ = client.send(ServerEvent::CloseDynamicChannel { channel_id, is_current });
}

/// Has one request, and gets one answer.
struct Channel {
    ask: u32,
    request: Option<Vec<u8>>,
    /// Until it has the answer.
    desktop: Option<Agent>,
    state: SharedState,
}

impl_as_any!(Channel);

impl Channel {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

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
        if self.state().over {
            return Ok(Vec::new());
        }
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
        *self.state() = State { id: None, over: true };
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
