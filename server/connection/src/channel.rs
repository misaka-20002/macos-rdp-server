//! Dynamic channels that are open only as long as something needs them.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ironrdp_core::impl_as_any;
use ironrdp_dvc::pdu::CreationStatus;
use ironrdp_dvc::{DvcMessage, DvcProcessor, DvcServerProcessor};
use ironrdp_pdu::PduResult;
use ironrdp_server::ServerEvent;
use tokio::sync::mpsc::UnboundedSender;

pub type Client = UnboundedSender<ServerEvent>;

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
pub struct Open {
    client: Client,
    state: SharedState,
}

impl Open {
    /// Without a client, `processor` goes at once.
    pub fn new(client: &Client, processor: impl DvcServerProcessor + 'static) -> Self {
        let state = SharedState::default();
        let channel = Channel { processor: Box::new(processor), state: Arc::clone(&state) };
        let to = client.clone();
        let make = move |id| {
            let over = {
                let mut state = lock(&channel.state);
                state.id = Some(id);
                state.over
            };
            if over {
                close(&to, id, &channel.state);
            }
            Box::new(channel) as Box<dyn DvcServerProcessor>
        };
        let _ = client.send(ServerEvent::CreateDynamicChannel(Box::new(make)));
        Self { client: client.clone(), state }
    }

    pub fn is_over(&self) -> bool {
        lock(&self.state).over
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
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

struct Channel {
    processor: Box<dyn DvcServerProcessor>,
    state: SharedState,
}

impl_as_any!(Channel);

impl DvcProcessor for Channel {
    fn channel_name(&self) -> &str {
        self.processor.channel_name()
    }

    fn max_message_size(&self) -> Option<usize> {
        self.processor.max_message_size()
    }

    fn start(&mut self, id: u32) -> PduResult<Vec<DvcMessage>> {
        if lock(&self.state).over {
            return Ok(Vec::new());
        }
        self.processor.start(id)
    }

    fn process(&mut self, id: u32, message: &[u8]) -> PduResult<Vec<DvcMessage>> {
        if lock(&self.state).over {
            return Ok(Vec::new());
        }
        self.processor.process(id, message)
    }

    fn close(&mut self, id: u32) {
        self.processor.close(id);
    }
}

impl DvcServerProcessor for Channel {
    fn creation_failed(&mut self, id: u32, status: CreationStatus) {
        self.processor.creation_failed(id, status);
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        *lock(&self.state) = State { id: None, over: true };
    }
}
