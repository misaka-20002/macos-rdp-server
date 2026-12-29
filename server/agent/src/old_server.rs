//! The installed server of the same person (`../../../macrdp-kerberos`), which keeps a display of its own on this
//! desktop. A display that is made beside it doesn't work: the client saw an empty desktop, while its input went to the
//! right one (macOS 27.3.1). So it ends first. The front door starts it again for someone who connects to it.

use std::process::Command;
use std::time::{Duration, Instant};

use tracing::{info, warn};

/// As `start.sh` of that server finds it. Its settings app and the front door are other programs.
const PROGRAM: &str = r"^/Applications/macOS RDP Server\.app/Contents/MacOS/macrdp --bind ";
/// It takes away the drives and printers of a client that is there.
const PATIENCE: Duration = Duration::from_secs(8);

fn find(tool: &str, options: &[&str]) -> bool {
    // SAFETY: it can't fail.
    let me = unsafe { libc::geteuid() }.to_string();
    let done = Command::new(tool).args(options).args(["-U", &me, "-f", PROGRAM]).output();
    done.is_ok_and(|done| done.status.success())
}

/// Returns when it is gone, with its display. May take seconds.
pub fn end() {
    if !find("/usr/bin/pkill", &["-TERM"]) {
        return;
    }
    let since = Instant::now();
    while find("/usr/bin/pgrep", &["-q"]) {
        if since.elapsed() > PATIENCE {
            warn!("the installed server didn't stop in time and is ended");
            find("/usr/bin/pkill", &["-KILL"]);
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    info!(ms = since.elapsed().as_millis(), "ended the installed server on this desktop");
}
