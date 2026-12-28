//! Installing the system extensions that are inside the app: the virtual
//! security key driver and the camera. The user has to allow each one once in
//! System Settings.

/// An extension of the app.
#[derive(Clone, Copy, Debug)]
pub enum Extension {
    SecurityKey,
    Camera,
}

/// Ask macOS to install the extension, or to update it. `false` when this
/// program has none. The outcome goes to the log.
#[cfg(not(target_os = "macos"))]
pub fn install(_extension: Extension) -> bool {
    false
}

#[cfg(target_os = "macos")]
pub use macos::install;

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_int, CStr};

    use super::Extension;

    type Report = extern "C" fn(c_int, *const c_char);

    extern "C" {
        fn macrdp_install_system_extension(name: *const c_char, report: Report) -> bool;
    }

    pub fn install(extension: Extension) -> bool {
        let (name, report): (&CStr, Report) = match extension {
            Extension::SecurityKey => (c"security-key", security_key),
            Extension::Camera => (c"camera", camera),
        };
        // SAFETY: the name is a C string, and the reports are plain functions,
        // callable from any thread.
        unsafe { macrdp_install_system_extension(name.as_ptr(), report) }
    }

    extern "C" fn security_key(status: c_int, detail: *const c_char) {
        log("security key driver", "Driver Extensions", status, detail);
    }

    extern "C" fn camera(status: c_int, detail: *const c_char) {
        log("camera", "Camera Extensions", status, detail);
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
