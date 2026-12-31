//! The manager of a Mac. See the library.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use clap::Parser;

// The parts of macrdp that this shares, under the names that they know each other by. Elsewhere than on a Mac they are
// there for their tests only.
#[cfg(any(target_os = "macos", test))]
#[path = "../../../macrdp-kerberos/src/allowed_user.rs"]
mod allowed_user;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/console.rs"]
mod console;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/local_socket.rs"]
mod local_socket;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/login_card/mod.rs"]
mod login_card;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/login_sessions.rs"]
mod login_sessions;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/peer_signature.rs"]
mod peer_signature;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/rights.rs"]
mod rights;

/// For [`login_card`].
#[cfg(any(target_os = "macos", test))]
mod takeover {
    pub use link::control::Pin;
}
/// For [`login_card`].
#[cfg(any(target_os = "macos", test))]
mod unlock {
    pub use manager::Card;
}
#[cfg(any(target_os = "macos", test))]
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
    /// People log on as their Mac accounts, and not with a domain.
    #[arg(long, conflicts_with = "users")]
    local: bool,
}

/// `manager check <folder> [--json]`: has the running manager check the whole setup. For administrators.
async fn check(arguments: Vec<String>) -> Result<()> {
    const ROOT: u32 = 0;
    let folder = arguments.first().context("usage: manager check <folder> [--json]")?;
    let found = manager::check::ask(&link::control::Places::new(folder.as_ref()), ROOT).await;
    let found = found.unwrap_or_else(|error| manager::check::no_manager(&format!("{error:#}")));
    if arguments.iter().any(|argument| argument == "--json") {
        println!("{}", serde_json::to_string(&found)?);
    } else {
        print!("{}", manager::check::print(&found, speaks_chinese()));
    }
    let bad = found.iter().any(|found| found.level == link::check::Level::Bad);
    std::process::exit(i32::from(bad));
}

/// The first language in the settings of macOS.
fn speaks_chinese() -> bool {
    let languages = std::process::Command::new("/usr/bin/defaults").args(["read", "-g", "AppleLanguages"]).output();
    let Ok(languages) = languages else { return false };
    let languages = String::from_utf8_lossy(&languages.stdout).into_owned();
    languages.lines().nth(1).is_some_and(|first| first.contains("zh"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    if std::env::args().nth(1).as_deref() == Some("check") {
        return check(std::env::args().skip(2).collect()).await;
    }
    // `manager card pair|unpair <Mac account>`, as root.
    #[cfg(target_os = "macos")]
    if std::env::args().nth(1).as_deref() == Some("card") {
        // It has a runtime of its own.
        let done = std::thread::spawn(|| login_card::manage(std::env::args().skip(2))).join();
        return done.unwrap_or_else(|_| anyhow::bail!("it failed"));
    }
    let args = Args::parse();
    #[cfg(target_os = "macos")]
    return tokio::task::LocalSet::new().run_until(mac::run(args)).await;
    #[cfg(not(target_os = "macos"))]
    anyhow::bail!("this only works on a Mac, not for {}", args.run.display())
}
