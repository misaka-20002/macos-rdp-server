//! The agent of one login session: it sends the desktop as H.264 and does what the client's keyboard and mouse do. It
//! decides nothing by itself, with one exception: if the connection service goes away while the desktop is shown, it
//! locks the desktop.
//!
//! `agent <socket>`: takes the connection service there, which has to be root or the same account.

use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context as _, Result};
use link::{FromAgent, ToAgent};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tracing::{info, warn};

#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/h264_sps.rs"]
mod h264_sps;
#[cfg(target_os = "macos")]
mod input;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/input/scancodes.rs"]
mod scancodes;
#[cfg(target_os = "macos")]
mod show;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/videotoolbox.rs"]
mod videotoolbox;

/// To the connection service, with its bytes.
pub type Outgoing = UnboundedSender<(FromAgent, Vec<u8>)>;

/// A desktop that can be shown.
trait Desktop {
    fn show(&mut self, show: u32, size: Option<(u16, u16)>, to: &Outgoing) -> Result<()>;
    fn hide(&mut self);
    fn lock(&mut self);
    /// The client has seen a picture.
    fn seen(&mut self);
    fn input(&mut self, message: &ToAgent);
}

/// Serves one connection service, until it goes away.
async fn serve(service: UnixStream, desktop: &mut impl Desktop, account: String) -> Result<()> {
    let (mut from, mut to) = service.into_split();
    let (outgoing, mut messages) = unbounded_channel::<(FromAgent, Vec<u8>)>();
    outgoing.send((FromAgent::Hello { version: link::VERSION, account }, vec![]))?;
    // On its own, so that a picture on its way doesn't hold up the input.
    let writes = async {
        while let Some((message, bytes)) = messages.recv().await {
            link::write(&mut to, &message, &bytes).await?;
        }
        anyhow::Ok(())
    };
    // It was shown since the last lock.
    let mut open = false;
    let reads = async {
        loop {
            let (message, _) = link::read::<ToAgent>(&mut from).await?;
            match message {
                ToAgent::Show { show, size } => {
                    open = true;
                    if let Err(error) = desktop.show(show, size, &outgoing) {
                        let reason = format!("{error:#}");
                        warn!(reason, "can't show the desktop");
                        outgoing.send((FromAgent::Failed { show, reason }, vec![]))?;
                    }
                }
                ToAgent::Hide => desktop.hide(),
                ToAgent::Lock => {
                    desktop.hide();
                    if std::mem::take(&mut open) {
                        desktop.lock();
                    }
                }
                ToAgent::Seen => desktop.seen(),
                input => desktop.input(&input),
            }
        }
    };
    let end: Result<()> = tokio::select! { end = reads => end, end = writes => end };
    desktop.hide();
    if open {
        warn!("the connection service is gone: locking the desktop");
        desktop.lock();
    }
    end
}

fn listen(path: &Path) -> Result<UnixListener> {
    if let Ok(old) = std::fs::symlink_metadata(path) {
        if !old.file_type().is_socket() {
            bail!("{} is there and isn't a socket", path.display());
        }
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path).with_context(|| format!("socket {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

async fn run(path: &Path, mut desktop: impl Desktop) -> Result<()> {
    let listener = listen(path)?;
    // SAFETY: it can't fail.
    let me = unsafe { libc::geteuid() };
    let account = std::env::var("USER").unwrap_or_else(|_| me.to_string());
    info!(path = %path.display(), account, "waiting for the connection service");
    loop {
        let (service, _) = listener.accept().await?;
        let peer = service.peer_cred()?.uid();
        if peer != 0 && peer != me {
            warn!(peer, "refused another account");
            continue;
        }
        info!("the connection service is there");
        let end = serve(service, &mut desktop, account.clone()).await;
        info!(end = ?end.err().map(|error| error.to_string()), "the connection service left");
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let path = PathBuf::from(std::env::args_os().nth(1).context("usage: agent <socket>")?);
    #[cfg(target_os = "macos")]
    return run(&path, show::ThisDesktop::new()).await;
    #[cfg(not(target_os = "macos"))]
    return run(&path, Nothing).await;
}

/// Off macOS, this only builds.
#[cfg(not(target_os = "macos"))]
struct Nothing;

#[cfg(not(target_os = "macos"))]
impl Desktop for Nothing {
    fn show(&mut self, _: u32, _: Option<(u16, u16)>, _: &Outgoing) -> Result<()> {
        bail!("this only works on a Mac")
    }
    fn hide(&mut self) {}
    fn lock(&mut self) {}
    fn seen(&mut self) {}
    fn input(&mut self, _: &ToAgent) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake(Vec<&'static str>);

    impl Desktop for Fake {
        fn show(&mut self, show: u32, _: Option<(u16, u16)>, _: &Outgoing) -> Result<()> {
            self.0.push("show");
            if show == 9 { bail!("no screen") }
            Ok(())
        }
        fn hide(&mut self) {
            self.0.push("hide");
        }
        fn lock(&mut self) {
            self.0.push("lock");
        }
        fn seen(&mut self) {
            self.0.push("seen");
        }
        fn input(&mut self, _: &ToAgent) {
            self.0.push("input");
        }
    }

    /// What a desktop goes through when the service sends `messages` and hangs up, and what the service got.
    async fn after(messages: &[ToAgent]) -> (Vec<&'static str>, Vec<FromAgent>) {
        let (near, mut far) = UnixStream::pair().unwrap();
        let mut desktop = Fake::default();
        let service = async {
            let mut got = vec![link::read(&mut far).await.unwrap().0];
            for message in messages {
                link::write(&mut far, message, &[]).await.unwrap();
                if matches!(message, ToAgent::Show { show: 9, .. }) {
                    got.push(link::read(&mut far).await.unwrap().0);
                }
            }
            drop(far);
            got
        };
        let (end, got) = tokio::join!(serve(near, &mut desktop, "me".into()), service);
        assert!(end.is_err());
        (desktop.0, got)
    }

    #[tokio::test]
    async fn a_desktop_is_locked_once_after_it_was_shown() {
        let show = ToAgent::Show { show: 1, size: None };
        // The service hangs up without a word.
        assert_eq!(after(&[show.clone(), ToAgent::Seen]).await.0, ["show", "seen", "hide", "lock"]);
        // Hidden is not locked.
        assert_eq!(after(&[show.clone(), ToAgent::Hide]).await.0, ["show", "hide", "hide", "lock"]);
        assert_eq!(after(&[show, ToAgent::Lock, ToAgent::Lock]).await.0, ["show", "hide", "lock", "hide", "hide"]);
        // Never shown: it is whoever's who sits there.
        assert_eq!(after(&[ToAgent::Lock]).await.0, ["hide", "hide"]);
    }

    #[tokio::test]
    async fn the_service_hears_that_a_desktop_can_t_be_shown() {
        let (_, got) = after(&[ToAgent::Show { show: 9, size: None }]).await;
        assert_eq!(got[0], FromAgent::Hello { version: link::VERSION, account: "me".into() });
        assert_eq!(got[1], FromAgent::Failed { show: 9, reason: "no screen".into() });
    }
}
