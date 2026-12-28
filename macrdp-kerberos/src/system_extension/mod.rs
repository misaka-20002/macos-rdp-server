//! Installing and removing the system extensions that are inside the app: the virtual
//! security key and microphone drivers, and the camera. The user has to allow each one once in
//! System Settings.

/// An extension of the app.
#[derive(Clone, Copy, Debug)]
pub enum Extension {
    SecurityKey,
    Camera,
    Microphone,
}

/// The settings app runs this program with `<this> install|remove <name>`.
#[cfg(target_os = "macos")]
pub const MANAGE_ARG: &str = "--system-extension";

/// Ask macOS to install the extension, or to update it. `false` when this
/// program has none. The outcome goes to the log.
#[cfg(not(target_os = "macos"))]
pub fn install(_extension: Extension) -> bool {
    false
}

#[cfg(target_os = "macos")]
pub use macos::{install, manage};

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_int, CStr};
    use std::sync::mpsc::{channel, Sender};
    use std::sync::OnceLock;
    use std::time::Duration;

    use super::Extension;

    type Report = extern "C" fn(c_int, *const c_char);

    extern "C" {
        fn macrdp_request_system_extension(
            name: *const c_char,
            install: bool,
            report: Report,
        ) -> bool;
    }

    pub fn install(extension: Extension) -> bool {
        let (name, report): (&CStr, Report) = match extension {
            Extension::SecurityKey => (c"security-key", security_key),
            Extension::Camera => (c"camera", camera),
            Extension::Microphone => (c"microphone", microphone),
        };
        // SAFETY: the name is a C string, and the reports are plain functions,
        // callable from any thread.
        unsafe { macrdp_request_system_extension(name.as_ptr(), true, report) }
    }

    static OUTCOME: OnceLock<Sender<(c_int, String)>> = OnceLock::new();

    extern "C" fn outcome(status: c_int, detail: *const c_char) {
        // SAFETY: a C string that lives for this call.
        let detail = unsafe { CStr::from_ptr(detail) }.to_string_lossy();
        if let Some(sender) = OUTCOME.get() {
            let _ = sender.send((status, detail.into_owned()));
        }
    }

    /// Install or remove one extension and wait for the outcome, which can take
    /// as long as the user takes to allow it. The exit code: 0 done, 2 after a
    /// restart of the Mac, 1 failed, with the reason on standard output.
    pub fn manage(action: &str, name: &str) -> i32 {
        let install = match action {
            "install" => true,
            "remove" => false,
            _ => return 64,
        };
        let name = match name {
            "security-key" => c"security-key",
            "camera" => c"camera",
            "microphone" => c"microphone",
            _ => return 64,
        };
        let (sender, outcomes) = channel();
        let _ = OUTCOME.set(sender);
        // SAFETY: as in `install`.
        if !unsafe { macrdp_request_system_extension(name.as_ptr(), install, outcome) } {
            println!("this app has no such extension");
            return 1;
        }
        loop {
            match outcomes.recv_timeout(Duration::from_secs(600)) {
                Ok((0, _)) => return 0,
                Ok((1, _)) => {} // the user is being asked
                Ok((2, _)) => return 2,
                Ok((_, detail)) => {
                    println!("{detail}");
                    return 1;
                }
                Err(_) => {
                    println!("nobody allowed it");
                    return 1;
                }
            }
        }
    }

    extern "C" fn security_key(status: c_int, detail: *const c_char) {
        log("security key driver", "Driver Extensions", status, detail);
    }

    extern "C" fn camera(status: c_int, detail: *const c_char) {
        log("camera", "Camera Extensions", status, detail);
    }

    extern "C" fn microphone(status: c_int, detail: *const c_char) {
        log("microphone driver", "Driver Extensions", status, detail);
    }

    fn log(extension: &str, section: &str, status: c_int, detail: *const c_char) {
        match status {
            0 => tracing::info!(extension, "system extension: installed"),
            1 => tracing::warn!(
                extension,
                "system extension: allow it in System Settings > General > Login Items & \
                 Extensions > {section}"
            ),
            2 => tracing::warn!(extension, "system extension: works after this Mac restarts"),
            _ => {
                // SAFETY: a C string that lives for this call.
                let detail = unsafe { CStr::from_ptr(detail) }.to_string_lossy();
                tracing::warn!(extension, %detail, "system extension: macOS didn't install it");
            }
        }
    }
}
