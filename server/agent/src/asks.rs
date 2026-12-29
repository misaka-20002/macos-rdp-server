//! What the devices of the client are asked to do, through the connection service, and the answers.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result};
use link::drive::Refusal;
use link::FromAgent;
use tokio::sync::oneshot;

use agent::serve::Outgoing;

/// Is in the error if the client refused something.
#[derive(Debug)]
pub struct Refused(pub Refusal);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the client refused it: {:?}", self.0)
    }
}

impl std::error::Error for Refused {}

pub type Answer = Result<Vec<u8>, Refusal>;

/// None once the client is gone.
#[derive(Clone)]
struct Waiting(Arc<Mutex<Option<HashMap<u32, oneshot::Sender<Answer>>>>>);

impl Waiting {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(Some(HashMap::new()))))
    }

    fn lock(&self) -> MutexGuard<'_, Option<HashMap<u32, oneshot::Sender<Answer>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The client that is there. What still asks it when it goes gets an error.
#[derive(Clone)]
pub struct Client {
    permit: u32,
    to: Outgoing,
    waiting: Waiting,
}

impl Client {
    /// `message` gets the permit.
    pub fn tells(&self, message: impl FnOnce(u32) -> FromAgent) {
        let _ = self.to.send((message(self.permit), Vec::new()));
    }

    /// `message` gets the permit and the number of what is asked.
    pub async fn asks(&self, message: impl FnOnce(u32, u32) -> FromAgent, bytes: Vec<u8>) -> Result<Vec<u8>> {
        // Never the same one again, so that a late answer to an earlier client finds nobody.
        static ASKS: AtomicU32 = AtomicU32::new(0);
        let ask = ASKS.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        self.waiting.lock().as_mut().context("the client is gone")?.insert(ask, answer);
        let _ = self.to.send((message(self.permit, ask), bytes));
        answered.await.context("the client is gone")?.map_err(|refusal| Refused(refusal).into())
    }
}

pub struct Asks(Waiting);

impl Asks {
    pub fn new() -> Self {
        Self(Waiting::new())
    }

    pub fn client(&self, permit: u32, to: &Outgoing) -> Client {
        Client { permit, to: to.clone(), waiting: self.0.clone() }
    }

    pub fn answer(&self, ask: u32, answer: Answer) {
        if let Some(asked) = self.0.lock().as_mut().and_then(|waiting| waiting.remove(&ask)) {
            let _ = asked.send(answer);
        }
    }

    /// A new list for the next client: what still runs for this one must not reach that one.
    pub fn client_goes(&mut self) {
        *std::mem::replace(&mut self.0, Waiting::new()).lock() = None;
    }
}
