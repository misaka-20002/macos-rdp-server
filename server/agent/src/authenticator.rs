//! The client's authenticator, such as Windows Hello, for the websites and apps of this desktop: as a security key, and
//! for the installed app's passkey provider. Macrdp's code does it all. The channels that it opens to the client are
//! the connection service's; what they carry goes through here.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use ironrdp_core::encode_vec;
use ironrdp_dvc::DvcServerProcessor;
use ironrdp_server::ServerEvent;
use link::FromAgent;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tracing::warn;

use agent::serve::Outgoing;

use crate::webauthn::{socket_path, Bridge};

/// Another program may still have the passkey provider's socket when the desktop is shown.
const TRIES: u32 = 10;
const TRY_AGAIN: Duration = Duration::from_secs(2);

/// The answer to a request, or None if there won't be one.
type Answer = (u32, Option<Vec<u8>>);

/// For the client that is there.
pub struct Authenticator {
    /// Has everything that runs for the client. Nothing else waits for it.
    threads: Option<Runtime>,
    answers: UnboundedSender<Answer>,
}

impl Authenticator {
    pub fn new(permit: u32, to: &Outgoing) -> Result<Self> {
        let threads = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("authenticator")
            .enable_all()
            .build()
            .context("no thread")?;
        let (events, wanted) = unbounded_channel();
        let (answers, answered) = unbounded_channel();
        let inside = threads.enter();
        let bridge = Bridge::new();
        tokio::spawn(channels(wanted, answered, permit, to.clone()));
        bridge.opens(events);
        bridge.client_comes();
        tokio::spawn(crate::security_key::run(bridge.clone()));
        if let Some(path) = socket_path() {
            tokio::spawn(async move {
                for _ in 0..TRIES {
                    // It only ends if there is no socket.
                    bridge.clone().listen(path.clone()).await;
                    tokio::time::sleep(TRY_AGAIN).await;
                }
            });
        }
        drop(inside);
        Ok(Self { threads: Some(threads), answers })
    }

    pub fn answered(&self, ask: u32, answer: Option<Vec<u8>>) {
        let _ = self.answers.send((ask, answer));
    }
}

impl Drop for Authenticator {
    /// Takes the key out, and ends what waits for the client.
    fn drop(&mut self) {
        if let Some(threads) = self.threads.take() {
            threads.shutdown_background();
        }
    }
}

/// Stands in for an RDP server: each channel has one request and gets one answer.
async fn channels(
    mut wanted: UnboundedReceiver<ServerEvent>,
    mut answered: UnboundedReceiver<Answer>,
    permit: u32,
    to: Outgoing,
) {
    // Never the same one again, so that a late answer to an earlier client finds nobody.
    static ASKS: AtomicU32 = AtomicU32::new(1);
    let mut open: HashMap<u32, Box<dyn DvcServerProcessor>> = HashMap::new();
    loop {
        tokio::select! {
            event = wanted.recv() => match event {
                Some(ServerEvent::CreateDynamicChannel(make)) => {
                    let ask = ASKS.fetch_add(1, Ordering::Relaxed);
                    let mut channel = make(ask);
                    let requests = match channel.start(ask) {
                        Ok(requests) => requests,
                        Err(error) => {
                            warn!(%error, "can't ask the client's authenticator");
                            continue;
                        }
                    };
                    for request in requests.iter().filter_map(|request| encode_vec(request.as_ref()).ok()) {
                        let _ = to.send((FromAgent::Authenticate { permit, ask }, request));
                    }
                    open.insert(ask, channel);
                }
                Some(ServerEvent::CloseDynamicChannel { channel_id, is_current }) => {
                    if is_current() {
                        open.remove(&channel_id);
                        let _ = to.send((FromAgent::Authenticated { permit, ask: channel_id }, Vec::new()));
                    }
                }
                Some(_) => {}
                None => return,
            },
            Some((ask, answer)) = answered.recv() => match answer {
                Some(answer) => {
                    if let Some(Err(error)) = open.get_mut(&ask).map(|channel| channel.process(ask, &answer)) {
                        warn!(%error, "can't read the answer of the client's authenticator");
                    }
                }
                // Whoever waits hears that when it is dropped.
                None => drop(open.remove(&ask)),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webauthn::test_answer;

    #[tokio::test]
    async fn the_client_is_asked_through_the_connection_service() {
        let (to, mut asked) = unbounded_channel();
        let (events, wanted) = unbounded_channel();
        let (answers, answered) = unbounded_channel();
        tokio::spawn(channels(wanted, answered, 7, to));
        let bridge = Bridge::new();
        bridge.opens(events);
        let mut active = bridge.active();
        bridge.client_comes();
        // The first try fails, and the second is answered.
        for answer in [false, true] {
            let (FromAgent::Authenticate { permit: 7, ask }, request) = asked.recv().await.unwrap() else { panic!() };
            answers.send((ask, answer.then(|| test_answer(&request)))).unwrap();
            assert_eq!(asked.recv().await.unwrap().0, FromAgent::Authenticated { permit: 7, ask });
        }
        active.wait_for(|active| *active).await.unwrap();
    }
}
