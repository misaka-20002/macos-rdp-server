//! The client's drives as volumes on this desktop. The volumes are macrdp's; what happens in them goes to the client
//! through the connection service.

use std::collections::HashMap;

use anyhow::Result;
use link::drive::{Drive, Refusal, Work};
use link::FromAgent;
use nfsserve::nfs::nfsstat3;
use tokio::runtime::Runtime;
use tracing::info;

use crate::asks::{Client, Refused};

#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/rdpdr/surface.rs"]
mod surface;

/// The names that the shared part knows them by.
use link::drive::Entry as DirEntry;
use Client as RdpdrHandle;

fn nfs_status(error: &anyhow::Error) -> nfsstat3 {
    match error.downcast_ref::<Refused>().map(|refused| refused.0) {
        Some(Refusal::Denied) => nfsstat3::NFS3ERR_ACCES,
        Some(Refusal::Exists) => nfsstat3::NFS3ERR_EXIST,
        Some(Refusal::Missing) => nfsstat3::NFS3ERR_NOENT,
        Some(Refusal::NotAFolder) => nfsstat3::NFS3ERR_NOTDIR,
        Some(Refusal::NotEmpty) => nfsstat3::NFS3ERR_NOTEMPTY,
        Some(Refusal::NotPossible) => nfsstat3::NFS3ERR_NOTSUPP,
        Some(Refusal::Failed) | None => nfsstat3::NFS3ERR_IO,
    }
}

impl Client {
    async fn does(&self, drive: u32, work: Work, bytes: Vec<u8>) -> Result<Vec<u8>> {
        self.asks(|permit, ask| FromAgent::Work { permit, ask, drive, work }, bytes).await
    }

    async fn list_dir(&self, drive: u32, folder: &str) -> Result<Vec<DirEntry>> {
        Ok(serde_json::from_slice(&self.does(drive, Work::List { folder: folder.into() }, Vec::new()).await?)?)
    }

    async fn read_file(&self, drive: u32, file: &str, position: u64, length: u32) -> Result<Vec<u8>> {
        self.does(drive, Work::Read { file: file.into(), position, length }, Vec::new()).await
    }

    async fn write_file(&self, drive: u32, file: &str, position: u64, bytes: &[u8]) -> Result<()> {
        self.does(drive, Work::Write { file: file.into(), position }, bytes.to_vec()).await.map(drop)
    }

    async fn create_file(&self, drive: u32, file: &str, new: bool) -> Result<()> {
        self.does(drive, Work::CreateFile { file: file.into(), new }, Vec::new()).await.map(drop)
    }

    async fn create_dir(&self, drive: u32, folder: &str) -> Result<()> {
        self.does(drive, Work::CreateFolder { folder: folder.into() }, Vec::new()).await.map(drop)
    }

    async fn remove(&self, drive: u32, path: &str, is_dir: bool) -> Result<()> {
        self.does(drive, Work::Remove { path: path.into(), is_dir }, Vec::new()).await.map(drop)
    }

    async fn rename(&self, drive: u32, from: &str, to: &str, replace: bool) -> Result<()> {
        self.does(drive, Work::Rename { from: from.into(), to: to.into(), replace }, Vec::new()).await.map(drop)
    }

    async fn set_len(&self, drive: u32, file: &str, size: u64) -> Result<()> {
        self.does(drive, Work::Resize { file: file.into(), size }, Vec::new()).await.map(drop)
    }
}

pub struct Drives {
    threads: Runtime,
    /// By the client's number.
    volumes: HashMap<u32, surface::Surface>,
}

impl Drives {
    pub fn new() -> std::io::Result<Self> {
        // What an agent that was killed left behind.
        std::thread::spawn(surface::reap_stale);
        let threads =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("drives").enable_all().build()?;
        Ok(Self { threads, volumes: HashMap::new() })
    }

    /// All that it has now. The volumes of those that are gone go too.
    pub fn client_has(&mut self, drives: Vec<Drive>, client: &Client) {
        let _inside = self.threads.enter();
        self.volumes.retain(|id, _| drives.iter().any(|drive| drive.id == *id));
        for drive in drives {
            self.volumes.entry(drive.id).or_insert_with(|| {
                info!(id = drive.id, name = drive.name, "a drive of the client");
                surface::Surface::start(client.clone(), drive.id, &drive.name)
            });
        }
    }

    pub fn client_goes(&mut self) {
        self.volumes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_app_hears_why_the_client_refused() {
        let as_macos_has_it = |refusal| nfs_status(&anyhow::Error::new(Refused(refusal)));
        assert!(matches!(as_macos_has_it(Refusal::Denied), nfsstat3::NFS3ERR_ACCES));
        assert!(matches!(as_macos_has_it(Refusal::Exists), nfsstat3::NFS3ERR_EXIST));
        assert!(matches!(as_macos_has_it(Refusal::Missing), nfsstat3::NFS3ERR_NOENT));
        assert!(matches!(as_macos_has_it(Refusal::NotAFolder), nfsstat3::NFS3ERR_NOTDIR));
        assert!(matches!(as_macos_has_it(Refusal::NotEmpty), nfsstat3::NFS3ERR_NOTEMPTY));
        assert!(matches!(as_macos_has_it(Refusal::NotPossible), nfsstat3::NFS3ERR_NOTSUPP));
        assert!(matches!(as_macos_has_it(Refusal::Failed), nfsstat3::NFS3ERR_IO));
        assert!(matches!(nfs_status(&anyhow::anyhow!("something else")), nfsstat3::NFS3ERR_IO));
    }
}
