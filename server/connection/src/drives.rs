//! The client's drives (MS-RDPEFS). The desktop that the client sees shows them as volumes; this does in them what its
//! agent asks for.

use ironrdp_rdpdr::pdu::efs::{DeviceType, NtStatus};
use ironrdp_server::{
    AnnouncedDevice, RdpdrBackendFactory, RdpdrDriveServerFactory, RdpdrHandle, RdpdrServerHandler, RdpdrStatus,
    ServerEvent, ServerEventSender,
};
use link::drive::{Drive, Entry, Refusal, Work};
use link::ToAgent;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{debug, info};

use crate::devices::{Agent, Event};
use crate::hub::FromClient;
use crate::ToHub;

/// Makes the device channel of a connection.
pub struct Factory(pub ToHub);

impl ServerEventSender for Factory {
    fn set_sender(&mut self, _sender: UnboundedSender<ServerEvent>) {}
}

impl RdpdrBackendFactory for Factory {
    fn build_backend(&self) -> Box<dyn RdpdrServerHandler> {
        Box::new(Channel { events: self.0.clone(), handle: None })
    }

    /// Only for the log.
    fn computer_name(&self) -> String {
        "Mac".to_owned()
    }
}

impl RdpdrDriveServerFactory for Factory {}

struct Channel {
    events: ToHub,
    handle: Option<RdpdrHandle>,
}

impl core::fmt::Debug for Channel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Channel")
    }
}

impl RdpdrServerHandler for Channel {
    fn set_handle(&mut self, handle: RdpdrHandle) {
        self.handle = Some(handle);
    }

    fn on_devices_announced(&mut self, devices: &[AnnouncedDevice]) {
        let drives = devices.iter().filter(|device| device.device_type == DeviceType::Filesystem);
        let drives: Vec<_> = drives.map(|device| Drive { id: device.device_id, name: device.name.clone() }).collect();
        if let (Some(handle), false) = (&self.handle, drives.is_empty()) {
            self.events.send(FromClient::Device(Event::HasDrives(handle.clone(), drives)));
        }
    }
}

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

    pub fn desktop_comes(&self, desktop: &Agent) {
        if !self.drives.is_empty() {
            let _ = desktop.send((ToAgent::Drives, serde_json::to_vec(&self.drives).unwrap_or_default()));
        }
    }

    /// The answer goes to the desktop that asked, also if the client sees another one by then.
    pub fn desktop_asks(&self, ask: u32, drive: u32, work: Work, bytes: Vec<u8>, desktop: &Agent) {
        let client = self.client.clone().filter(|_| self.drives.iter().any(|known| known.id == drive));
        let desktop = desktop.clone();
        tokio::spawn(async move {
            let done = match client {
                Some(client) => does(&client, drive, work, bytes).await.map_err(|error| {
                    debug!(error = format!("{error:#}"), "the client refused something in a drive");
                    refusal(error.downcast_ref::<RdpdrStatus>().map(|refused| refused.status))
                }),
                None => Err(Refusal::Missing),
            };
            let (refused, bytes) = match done {
                Ok(bytes) => (None, bytes),
                Err(refusal) => (Some(refusal), Vec::new()),
            };
            let _ = desktop.send((ToAgent::Worked { ask, refused }, bytes));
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

fn refusal(status: Option<NtStatus>) -> Refusal {
    match status {
        Some(NtStatus::ACCESS_DENIED) => Refusal::Denied,
        Some(NtStatus::OBJECT_NAME_COLLISION) => Refusal::Exists,
        Some(NtStatus::NO_SUCH_FILE) => Refusal::Missing,
        Some(NtStatus::NOT_A_DIRECTORY) => Refusal::NotAFolder,
        Some(NtStatus::DIRECTORY_NOT_EMPTY) => Refusal::NotEmpty,
        Some(NtStatus::NOT_SUPPORTED) => Refusal::NotPossible,
        _ => Refusal::Failed,
    }
}
