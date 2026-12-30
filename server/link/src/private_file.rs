//! Files that only their owner may read.

use std::fs::File;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use anyhow::{ensure, Context as _, Result};
use zeroize::Zeroizing;

const LARGEST: usize = 1024 * 1024;

/// Reads a small secret file, such as the computer account's password. `what` names it in errors.
pub fn read_private_file(path: &Path, what: &str) -> Result<Zeroizing<Vec<u8>>> {
    let mut file = File::open(path).with_context(|| format!("opening {what} {}", path.display()))?;
    let info = file.metadata()?;
    // SAFETY: it can't fail.
    let me = unsafe { libc::geteuid() };
    ensure!(info.is_file() && info.uid() == me && info.mode() & 0o077 == 0, "{what}: only its owner may read it");
    // With room for all of it, so that no copy stays behind.
    let mut bytes = Zeroizing::new(Vec::with_capacity(LARGEST + 1));
    file.by_ref().take(LARGEST as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LARGEST, "{what}: larger than {} KiB", LARGEST / 1024);
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    #[test]
    fn a_file_is_read_whole_or_not_at_all() {
        let path = std::env::temp_dir().join(format!("private-file-test-{}", std::process::id()));
        for (size, good) in [(LARGEST, true), (LARGEST + 1, false)] {
            std::fs::write(&path, vec![b'x'; size]).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(read_private_file(&path, "list").ok().map(|bytes| bytes.len()), good.then_some(size));
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_private_file(&path, "list").is_err());
        std::fs::remove_file(path).unwrap();
    }
}
