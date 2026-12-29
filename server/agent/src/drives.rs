//! The client's drives as volumes on this desktop. The volumes are macrdp's; what happens in them goes to the client
//! through the connection service.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context as _, Result};
use link::drive::{Drive, Refusal, Work};
use link::FromAgent;
use nfsserve::nfs::nfsstat3;
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tracing::info;

use agent::serve::Outgoing;

#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/rdpdr/surface.rs"]
mod surface;

/// The names that the shared part knows them by.
use link::drive::Entry as DirEntry;
use Client as RdpdrHandle;

#[derive(Debug)]
struct Refused(Refusal);

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the client refused it: {:?}", self.0)
    }
}

impl std::error::Error for Refused {}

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

type Answer = Result<Vec<u8>, Refusal>;
/// None once the client is gone.
type Waiting = Arc<Mutex<Option<HashMap<u32, oneshot::Sender<Answer>>>>>;

/// The client that is there.
#[derive(Clone)]
struct Client {
    permit: u32,
    to: Outgoing,
    waiting: Waiting,
}

impl Client {
    async fn does(&self, drive: u32, work: Work, bytes: Vec<u8>) -> Result<Vec<u8>> {
        // Never the same one again, so that a late answer to an earlier client finds nobody.
        static ASKS: AtomicU32 = AtomicU32::new(0);
        let ask = ASKS.fetch_add(1, Ordering::Relaxed);
        let (answer, answered) = oneshot::channel();
        {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.as_mut().context("the client is gone")?.insert(ask, answer);
        }
        let _ = self.to.send((FromAgent::Work { permit: self.permit, ask, drive, work }, bytes));
        answered.await.context("the client is gone")?.map_err(|refusal| Refused(refusal).into())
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
    waiting: Waiting,
    /// By the client's number.
    volumes: HashMap<u32, surface::Surface>,
}

impl Drives {
    pub fn new() -> std::io::Result<Self> {
        // What an agent that was killed left behind.
        std::thread::spawn(surface::reap_stale);
        let threads =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("drives").enable_all().build()?;
        Ok(Self { threads, waiting: Waiting::default(), volumes: HashMap::new() })
    }

    /// It may say again what it has, and add some later.
    pub fn client_has(&mut self, drives: Vec<Drive>, permit: u32, to: &Outgoing) {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_default();
        let client = Client { permit, to: to.clone(), waiting: Arc::clone(&self.waiting) };
        let _inside = self.threads.enter();
        for drive in drives {
            self.volumes.entry(drive.id).or_insert_with(|| {
                info!(id = drive.id, name = drive.name, "a drive of the client");
                surface::Surface::start(client.clone(), drive.id, &drive.name)
            });
        }
    }

    pub fn answer(&self, ask: u32, answer: Answer) {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(asked) = waiting.as_mut().and_then(|waiting| waiting.remove(&ask)) {
            let _ = asked.send(answer);
        }
    }

    pub fn client_goes(&mut self) {
        // A new one for the next client: what still runs for this one must not reach that one.
        let waiting = std::mem::take(&mut self.waiting);
        *waiting.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.volumes.clear();
    }
}
