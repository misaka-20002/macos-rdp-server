//! The connections to the manager and from the agents.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{ensure, Context as _, Result};
use link::control::{self, FromService};
use link::FromAgent;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};
use tracing::{debug, info, warn};

use crate::hub::Event;

/// The user of an agent, if the program at the other end is one.
pub type Check = Box<dyn Fn(&UnixStream) -> Option<u32>>;

async fn write<T: serde::Serialize>(to: &mut (impl tokio::io::AsyncWrite + Unpin), mut out: UnboundedReceiver<(T, Vec<u8>)>) -> Result<()> {
    while let Some((message, bytes)) = out.recv().await {
        link::write(to, &message, &bytes).await?;
    }
    Ok(())
}

/// Keeps a connection to the manager, which runs as `uid`.
pub async fn manager(path: PathBuf, uid: u32, events: UnboundedSender<Event>) {
    let mut said = false;
    loop {
        let end: Result<()> = async {
            let peer = UnixStream::connect(&path).await?;
            ensure!(peer.peer_cred()?.uid() == uid, "it isn't the manager");
            let (mut from, mut to) = peer.into_split();
            link::write(&mut to, &FromService::Hello { version: control::VERSION }, &[]).await?;
            let (out, messages) = unbounded_channel();
            let _ = events.send(Event::ManagerCame(out));
            let reads = async {
                loop {
                    let _ = events.send(Event::Manager(link::read(&mut from).await?.0));
                }
            };
            let end = tokio::select! { end = reads => end, end = write(&mut to, messages) => end };
            let _ = events.send(Event::ManagerGone);
            end
        }
        .await;
        if let Err(error) = end {
            if !std::mem::replace(&mut said, true) {
                warn!(path = %path.display(), error = format!("{error:#}"), "no manager; trying again");
            }
            debug!(error = format!("{error:#}"), "no manager");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Tells the manager why this service ends, so that the settings window can say it.
pub async fn cant_start(path: &Path, uid: u32, reason: &str) {
    let tell = async {
        let mut manager = UnixStream::connect(path).await?;
        ensure!(manager.peer_cred()?.uid() == uid, "it isn't the manager");
        link::write(&mut manager, &FromService::Hello { version: control::VERSION }, &[]).await?;
        link::write(&mut manager, &FromService::CantStart { reason: reason.to_owned() }, &[]).await?;
        anyhow::Ok(())
    };
    let _ = tokio::time::timeout(Duration::from_secs(2), tell).await;
}

pub fn listen(path: &Path) -> Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::remove_file(path);
    let listener = UnixListener::bind(path).with_context(|| path.display().to_string())?;
    // Who is there is checked for each connection.
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    Ok(listener)
}

/// Takes the agents, which come and go with the login sessions.
pub async fn agents(listener: UnixListener, check: Check, events: UnboundedSender<Event>) {
    loop {
        let Ok((peer, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Some(uid) = check(&peer) else {
            warn!(uid = ?peer.peer_cred().map(|peer| peer.uid()).ok(), "refused a program that isn't an agent");
            continue;
        };
        let events = events.clone();
        tokio::task::spawn_local(async move {
            if let Err(error) = agent(uid, peer, &events).await {
                info!(uid, error = format!("{error:#}"), "an agent is gone");
            }
        });
    }
}

async fn agent(uid: u32, peer: UnixStream, events: &UnboundedSender<Event>) -> Result<()> {
    let (mut from, mut to) = peer.into_split();
    let hello = tokio::time::timeout(Duration::from_secs(5), link::read(&mut from)).await.context("it says nothing")??;
    let (FromAgent::Hello { version }, _) = hello else { anyhow::bail!("it doesn't say hello") };
    ensure!(version == link::VERSION, "it has version {version} of the link, not {}", link::VERSION);
    info!(uid, "an agent is there");
    let (out, messages) = unbounded_channel();
    let _ = events.send(Event::AgentCame(uid, out.clone()));
    let reads = async {
        loop {
            let (message, bytes) = link::read(&mut from).await?;
            let _ = events.send(Event::Agent(uid, message, bytes));
        }
    };
    let end = tokio::select! { end = reads => end, end = write(&mut to, messages) => end };
    let _ = events.send(Event::AgentGone(uid, out));
    end
}
