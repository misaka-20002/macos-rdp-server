//! The agent of one login session: it sends the desktop as H.264 and does what the client's keyboard and mouse do. It
//! decides nothing by itself, with one exception: if the manager goes away, it locks a desktop that was shown.
//!
//! `agent <folder> <user ID> [option ...]`: finds the manager and the connection service, which runs as that user, by
//! their sockets in that folder. The options are those of macrdp for the keyboard and the mouse, for people who haven't
//! chosen their own (choices.rs).

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use link::control::Places;

// The parts of macrdp that this shares, under the names that they know each other by. `input` is a link to a file, and
// not a path here, because it has modules of its own. Elsewhere than on a Mac they are there for their tests only.
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/aac.rs"]
mod aac;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/alert.rs"]
mod alert;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/ask_dialog.rs"]
mod ask_dialog;
#[cfg(target_os = "macos")]
mod asks;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/audin/mod.rs"]
mod audin;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/audio.rs"]
mod audio;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/audio_driver.rs"]
mod audio_driver;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/audio_stale.rs"]
mod audio_stale;
#[cfg(target_os = "macos")]
mod authenticator;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/camera/mod.rs"]
mod camera;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod capture;
#[cfg(target_os = "macos")]
mod choices;
#[cfg(target_os = "macos")]
mod client;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/clipboard.rs"]
mod clipboard;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/clipboard_rich.rs"]
mod clipboard_rich;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/command.rs"]
mod command;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/config_bool.rs"]
mod config_bool;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/console.rs"]
mod console;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/core_audio.rs"]
mod core_audio;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/cursor/mod.rs"]
mod cursor;
#[cfg(target_os = "macos")]
mod devices;
#[cfg(target_os = "macos")]
mod drives;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/file_promise.rs"]
mod file_promise;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/file_promise_lazy.rs"]
mod file_promise_lazy;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/h264_sps.rs"]
mod h264_sps;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
mod input;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/input_source.rs"]
mod input_source;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/keyboard_layout.rs"]
mod keyboard_layout;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/local_socket.rs"]
mod local_socket;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/login_sessions.rs"]
mod login_sessions;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/main_display.rs"]
mod main_display;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/monitor_layout.rs"]
mod monitor_layout;
#[cfg(target_os = "macos")]
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/peer_signature.rs"]
mod peer_signature;
#[cfg(target_os = "macos")]
mod pointer;
#[cfg(target_os = "macos")]
mod printers;

#[cfg(target_os = "macos")]
mod recorders;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/reaper.rs"]
mod reaper;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/runloop_thread.rs"]
mod runloop_thread;
#[cfg(target_os = "macos")]
mod screen;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/security_key/mod.rs"]
mod security_key;
#[cfg(target_os = "macos")]
mod show;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/side_thread.rs"]
mod side_thread;
#[cfg(target_os = "macos")]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/speaker.rs"]
mod speaker;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/switcher_hud.rs"]
mod switcher_hud;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/touch.rs"]
mod touch;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/type_pin.rs"]
mod type_pin;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/videotoolbox.rs"]
mod videotoolbox;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/virtual_display/mod.rs"]
mod virtual_display;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/virtual_hid.rs"]
mod virtual_hid;
#[cfg(any(target_os = "macos", test))]
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/webauthn.rs"]
mod webauthn;
/// In [`printers`] on a Mac.
#[cfg(all(test, not(target_os = "macos")))]
#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/rdpdr/xps.rs"]
mod xps;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
use for_macrdp::{
    boost_thread_qos, multi_monitor, permissions, shield, time_limits, AUDIO_STREAM_BUILDS, REBIND_AUDIO, RESYNC_AUDIO,
    RESYNC_VIDEO,
};

/// What the shared parts want of the rest of macrdp.
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod for_macrdp {
    use std::sync::atomic::{AtomicBool, AtomicU64};

    /// Of macrdp's shortcut that starts its picture and sound again.
    pub static RESYNC_VIDEO: AtomicBool = AtomicBool::new(false);
    pub static RESYNC_AUDIO: AtomicBool = AtomicBool::new(false);

    /// For a display that changes under the sound, which doesn't happen here before the picture is there.
    pub static REBIND_AUDIO: AtomicBool = AtomicBool::new(false);
    pub static AUDIO_STREAM_BUILDS: AtomicU64 = AtomicU64::new(0);

    pub fn boost_thread_qos() {}

    pub mod permissions {
        /// The picture is there already when the sound starts.
        pub fn screen_allowed() -> bool {
            true
        }
    }

    pub mod multi_monitor {
        /// The client's monitors and the display of each, if there are several.
        pub type ActiveMonitors = std::sync::Arc<std::sync::Mutex<Option<(crate::monitor_layout::Layout, Vec<u32>)>>>;
    }

    /// The Mac's own screens aren't covered.
    pub mod shield {
        pub fn show(_: &[u32]) -> anyhow::Result<u16> {
            anyhow::bail!("not used here")
        }

        pub fn hide() -> anyhow::Result<()> {
            Ok(())
        }
    }

    pub mod time_limits {
        pub fn note_input() {}
    }
}

/// Launchd can't give each person's agent a log of its own. It is made at the installation, in the folder MACRDP_LOGS.
/// An account that is newer has it in its own logs.
fn log_to_file() {
    use std::os::fd::AsRawFd as _;

    let Some(folder) = std::env::var_os("MACRDP_LOGS") else { return };
    // SAFETY: it can't fail.
    let name = format!("agent-{}.log", unsafe { libc::geteuid() });
    let own = || {
        let folder = PathBuf::from(std::env::var_os("HOME")?).join("Library/Logs");
        std::fs::OpenOptions::new().append(true).create(true).open(folder.join("macrdp-agent.log")).ok()
    };
    let file = std::fs::OpenOptions::new().append(true).open(Path::new(&folder).join(name)).ok().or_else(own);
    if let Some(file) = file {
        // SAFETY: both are open.
        unsafe { libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO) };
    }
}

/// The shared parts start this program for what macOS wants to be done in a process of its own.
#[cfg(target_os = "macos")]
fn helper() -> Option<i32> {
    let mut args = std::env::args().skip(1);
    let what = args.next()?;
    let mut next = || args.next().unwrap_or_default();
    match what.as_str() {
        input_source::NEXT_ARG => Some(input_source::run_next()),
        recorders::CAMERA_ARG => Some(recorders::run(link::Recorder::Camera)),
        recorders::MICROPHONE_ARG => Some(recorders::run(link::Recorder::Microphone)),
        virtual_display::SELECT_MODE_ARG => Some(virtual_display::run_select_mode_helper(&next())),
        virtual_display::ARRANGE_ARG => {
            Some(virtual_display::run_arrange_helper(&next(), next() == virtual_display::FOR_SESSION_ARG))
        }
        _ => None,
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    #[cfg(target_os = "macos")]
    if let Some(code) = helper() {
        std::process::exit(code);
    }
    log_to_file();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .init();
    let mut args = std::env::args().skip(1);
    let usage = "usage: agent <folder> <user ID> [option ...]";
    let folder = PathBuf::from(args.next().context(usage)?);
    let service: u32 = args.next().context(usage)?.parse().context(usage)?;
    let options: Vec<String> = args.collect();
    run(&folder, service, &options).await
}

#[cfg(target_os = "macos")]
async fn run(folder: &Path, service: u32, options: &[String]) -> Result<()> {
    const ROOT: u32 = 0;
    agent::serve::run(&Places::new(folder), ROOT, service, show::ThisDesktop::new(options)?).await;
    Ok(())
}

#[cfg(not(target_os = "macos"))]
async fn run(folder: &Path, _: u32, _: &[String]) -> Result<()> {
    anyhow::bail!("this only works on a Mac, not for {:?}", Places::new(folder))
}
