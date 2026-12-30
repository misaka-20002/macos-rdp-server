//! The client's drives (MS-RDPEFS). The desktop that the client sees shows them as volumes; this does in them what its
//! agent asks for.

use ironrdp_server::RdpdrHandle;
use link::drive::{Drive, Entry, Work};
use link::ToAgent;
use tracing::info;

use crate::devices::Agent;
use crate::rdpdr::answer;

#[derive(Default)]
pub struct Drives {
    client: Option<RdpdrHandle>,
    drives: Vec<Drive>,
}

impl Drives {
    /// A client may say again what it has, and add some later.
    pub fn opens(&mut self, client: RdpdrHandle, drives: Vec<Drive>, desktop: Option<&Agent>) {
        info!(drives = drives.len(), "the client shares drives");
        self.client = Some(client);
        self.drives.retain(|known| drives.iter().all(|drive| drive.id != known.id));
        self.drives.extend(drives);
        if let Some(desktop) = desktop {
            self.desktop_comes(desktop);
        }
    }

    pub fn removed(&mut self, devices: &[u32], desktop: Option<&Agent>) {
        let before = self.drives.len();
        self.drives.retain(|known| !devices.contains(&known.id));
        if let Some(desktop) = desktop.filter(|_| self.drives.len() < before) {
            self.tell(desktop);
        }
    }

    pub fn desktop_comes(&self, desktop: &Agent) {
        if !self.drives.is_empty() {
            self.tell(desktop);
        }
    }

    /// Always all of them, so that the agent sees which are gone.
    fn tell(&self, desktop: &Agent) {
        let _ = desktop.send((ToAgent::Drives, serde_json::to_vec(&self.drives).unwrap_or_default()));
    }

    /// The answer goes to the desktop that asked, also if the client sees another one by then.
    pub fn desktop_asks(&self, ask: u32, drive: u32, work: Work, bytes: Vec<u8>, desktop: &Agent) {
        let client = self.client.clone().filter(|_| self.drives.iter().any(|known| known.id == drive));
        let desktop = desktop.clone();
        tokio::spawn(async move {
            let done = match client {
                Some(client) => Some(does(&client, drive, work, bytes).await),
                None => None,
            };
            answer(&desktop, ask, done);
        });
    }
}

async fn does(client: &RdpdrHandle, drive: u32, work: Work, bytes: Vec<u8>) -> anyhow::Result<Vec<u8>> {
    match work {
        Work::List { folder } => {
            let entries = client.list_dir(drive, &folder).await?.into_iter();
            let entries = entries.map(|entry| Entry { name: entry.name, size: entry.size, is_dir: entry.is_dir });
            return Ok(serde_json::to_vec(&entries.collect::<Vec<_>>())?);
        }
        Work::Read { file, position, length } => return client.read_file(drive, &file, position, length).await,
        Work::Write { file, position } => {
            let written = client.write_file(drive, &file, position, &bytes).await?;
            anyhow::ensure!(written == bytes.len() as u64, "it wrote only {written} of {} bytes", bytes.len());
        }
        Work::CreateFile { file, new } => client.create_file(drive, &file, new).await?,
        Work::CreateFolder { folder } => client.create_dir(drive, &folder).await?,
        Work::Remove { path, is_dir } => client.remove(drive, &path, is_dir).await?,
        Work::Rename { from, to, replace } => client.rename(drive, &from, &to, replace).await?,
        Work::Resize { file, size } => client.set_len(drive, &file, size).await?,
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    #[test]
    fn a_desktop_hears_of_a_drive_that_is_gone() {
        let (desktop, mut told) = unbounded_channel();
        let stick = Drive { id: 7, name: "E".into() };
        let mut drives = Drives { client: None, drives: vec![stick] };
        drives.removed(&[8], Some(&desktop));
        assert!(told.try_recv().is_err(), "nothing changed");
        drives.removed(&[7, 8], Some(&desktop));
        assert_eq!(told.try_recv().unwrap(), (ToAgent::Drives, b"[]".to_vec()));
        drives.desktop_comes(&desktop);
        assert!(told.try_recv().is_err(), "it has none to begin with");
    }
}
