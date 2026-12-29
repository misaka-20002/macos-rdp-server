//! The manager of a Mac. See the library.

use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;

// The parts of macrdp that this shares, under the names that they know each other by.
#[cfg(target_os = "macos")]
#[path = "../../../macrdp-kerberos/src/allowed_user.rs"]
mod allowed_user;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/console.rs"]
mod console;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/local_socket.rs"]
mod local_socket;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/login_card/mod.rs"]
mod login_card;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/login_sessions.rs"]
mod login_sessions;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/peer_signature.rs"]
mod peer_signature;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/rights.rs"]
mod rights;

/// For [`login_card`].
#[cfg(target_os = "macos")]
mod takeover {
    pub use link::control::Pin;
}
/// For [`login_card`].
#[cfg(target_os = "macos")]
mod unlock {
    pub use manager::Card;
}
#[cfg(target_os = "macos")]
use link::read_private_file;

#[derive(Parser)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
struct Args {
    /// Where the sockets are. Only root may write to this folder.
    #[arg(long)]
    run: PathBuf,
    /// The account of the connection service.
    #[arg(long)]
    service_uid: u32,
    /// How the connection service is signed, by the same team as this.
    #[arg(long)]
    service_identifier: String,
    /// The same of the agents.
    #[arg(long)]
    agent_identifier: String,
    /// The launchd job of the agents, in /Library/LaunchAgents.
    #[arg(long)]
    agent_job: String,
    /// The Mac accounts of people that Platform SSO didn't link to one, one `user@REALM = mac-account` per line.
    #[arg(long)]
    users: Option<PathBuf>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    #[cfg(target_os = "macos")]
    return tokio::task::LocalSet::new().run_until(mac::run(args)).await;
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("this only works on a Mac, not for {}", args.run.display())
}
