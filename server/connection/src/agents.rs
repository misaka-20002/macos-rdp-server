//! The connections to the session agents.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{ensure, Context as _, Result};
use link::{FromAgent, ToAgent};
use tokio::net::UnixStream;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tracing::{info, warn};

use crate::Event;

/// Keeps a connection to the agent at `path`.
pub async fn keep(agent: usize, path: PathBuf, mut messages: UnboundedReceiver<ToAgent>, events: UnboundedSender<Event>) {
    let mut said = false;
    loop {
        match serve(agent, &path, &mut messages, &events, &mut said).await {
            Ok(()) => return,
            Err(error) if !said => {
                warn!(agent, path = %path.display(), error = format!("{error:#}"), "no agent");
                said = true;
            }
            Err(_) => {}
        }
        let _ = events.send(Event::AgentGone(agent));
        tokio::time::sleep(Duration::from_secs(1)).await;
        // What it missed is of no use later.
        while messages.try_recv().is_ok() {}
    }
}

/// Ok once this service ends.
async fn serve(
    agent: usize,
    path: &PathBuf,
    messages: &mut UnboundedReceiver<ToAgent>,
    events: &UnboundedSender<Event>,
    said: &mut bool,
) -> Result<()> {
    let (mut from, mut to) = UnixStream::connect(path).await?.into_split();
    let hello = tokio::time::timeout(Duration::from_secs(5), link::read(&mut from)).await.context("it says nothing")??;
    let (FromAgent::Hello { version, account }, _) = hello else { anyhow::bail!("it doesn't say hello") };
    ensure!(version == link::VERSION, "it has version {version} of the link, not {}", link::VERSION);
    info!(agent, account, "connected to the agent");
    *said = false;
    let reads = async {
        loop {
            let (message, bytes) = link::read(&mut from).await?;
            let _ = events.send(Event::Agent { agent, message, bytes });
        }
    };
    let writes = async {
        while let Some(message) = messages.recv().await {
            link::write(&mut to, &message, &[]).await?;
        }
        Ok(())
    };
    tokio::select! { end = reads => end, end = writes => end }
}
