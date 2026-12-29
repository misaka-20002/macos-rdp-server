//! Files that only their owner may read.

use std::fs::File;
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use anyhow::{ensure, Context as _, Result};
use zeroize::Zeroizing;

/// Reads a small secret file, such as a keytab. `what` names it in errors.
pub fn read_private_file(path: &Path, what: &str) -> Result<Zeroizing<Vec<u8>>> {
    let mut file = File::open(path).with_context(|| format!("opening {what} {}", path.display()))?;
    let info = file.metadata()?;
    // SAFETY: it can't fail.
    let me = unsafe { libc::geteuid() };
    ensure!(info.is_file() && info.uid() == me && info.mode() & 0o077 == 0, "{what}: only its owner may read it");
    let mut bytes = Zeroizing::new(Vec::with_capacity(64 * 1024));
    file.by_ref().take(64 * 1024).read_to_end(&mut bytes)?;
    Ok(bytes)
}
