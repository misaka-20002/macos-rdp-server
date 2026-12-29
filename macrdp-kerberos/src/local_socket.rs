//! Private Unix sockets for macrdp's local endpoints (the stats endpoint and
//! the smart-card bridge), in place of 127.0.0.1 TCP ports that every account
//! on the Mac can reach.
//!
//! A socket is created mode 0600 next to config.env, and each connection's
//! peer user is checked ([`peer_allowed`]), so another account can neither
//! connect nor take the endpoint first.

use std::path::{Path, PathBuf};

/// `$HOME/Library/Application Support/macrdp/<name>`, where config.env lives.
pub fn app_support_path(name: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(app_support_path_in(Path::new(&home), name))
}

/// The same in someone's home folder.
pub fn app_support_path_in(home: &Path, name: &str) -> PathBuf {
    home.join("Library/Application Support/macrdp").join(name)
}

/// The user ID and home folder of the account called `name`, if there is one.
pub fn account(name: &str) -> std::io::Result<Option<(u32, PathBuf)>> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(name)?;
    let mut buffer = vec![0; 16 * 1024];
    let mut found = std::ptr::null_mut();
    // SAFETY: passwd is plain data that getpwnam_r fills in. Its strings are in `buffer`, which outlives their use.
    unsafe {
        let mut entry: libc::passwd = std::mem::zeroed();
        let rc = libc::getpwnam_r(name.as_ptr(), &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found);
        if rc != 0 {
            return Err(std::io::Error::from_raw_os_error(rc));
        }
        if found.is_null() {
            return Ok(None);
        }
        let home = std::ffi::CStr::from_ptr(entry.pw_dir);
        Ok(Some((entry.pw_uid, PathBuf::from(std::ffi::OsStr::from_bytes(home.to_bytes())))))
    }
}

/// Bind `path`, mode 0600. A socket file left by a server that is gone is
/// replaced; one a running server still answers on is left alone, with
/// `AddrInUse` (two servers of the same user, such as the installed agent and
/// a dev build).
pub fn bind_private(path: &Path) -> std::io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                "another process is serving on this socket",
            ));
        }
        std::fs::remove_file(path)?;
    }
    let listener = tokio::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Whether a connection's peer may use the endpoint: the user macrdp runs as,
/// or root when `allow_root` (the smart-card daemon runs as root).
pub fn peer_allowed(stream: &tokio::net::UnixStream, allow_root: bool) -> bool {
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    match stream.peer_cred() {
        Ok(cred) => uid_allowed(cred.uid(), me, allow_root),
        Err(_) => false,
    }
}

fn uid_allowed(peer: u32, me: u32, allow_root: bool) -> bool {
    peer == me || (allow_root && peer == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_user_or_root_when_allowed() {
        assert!(uid_allowed(501, 501, false));
        assert!(!uid_allowed(502, 501, false));
        assert!(!uid_allowed(0, 501, false));
        assert!(uid_allowed(0, 501, true));
        assert!(!uid_allowed(502, 501, true));
    }

    #[tokio::test]
    async fn a_connection_from_this_user_is_allowed() {
        let path = PathBuf::from(format!("/tmp/macrdp-ls-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = bind_private(&path).unwrap();
        let _client = tokio::net::UnixStream::connect(&path).await.unwrap();
        let (server, _) = listener.accept().await.unwrap();
        assert!(peer_allowed(&server, false));
        let _ = std::fs::remove_file(&path);
    }
}
