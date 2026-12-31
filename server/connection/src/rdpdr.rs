//! The channel for the client's drives and printers (MS-RDPEFS).

use ironrdp_rdpdr::pdu::efs::{DeviceType, NtStatus};
use ironrdp_server::{
    AnnouncedDevice, RdpdrBackendFactory, RdpdrDriveServerFactory, RdpdrHandle, RdpdrServerHandler, RdpdrStatus,
    ServerEvent, ServerEventSender,
};
use link::drive::{Drive, Refusal};
use link::printer::Printer;
use link::ToAgent;
use tokio::sync::mpsc::UnboundedSender;
use tracing::debug;

use crate::devices::{Agent, Event};
use crate::hub::FromClient;
use crate::ToHub;

/// Makes the channel of a connection.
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

    fn wants_printers(&self) -> bool {
        true
    }

    fn on_devices_announced(&mut self, devices: &[AnnouncedDevice]) {
        let Some(client) = &self.handle else { return };
        let drives = devices.iter().filter(|device| device.device_type == DeviceType::Filesystem);
        let drives: Vec<_> = drives.map(|device| Drive { id: device.device_id, name: device.name.clone() }).collect();
        if !drives.is_empty() {
            self.events.send(FromClient::Device(Event::HasDrives(client.clone(), drives)));
        }
        let printers = devices.iter().filter_map(|device| {
            let printer = device.printer.as_ref()?;
            Some(Printer {
                id: device.device_id,
                name: printer.printer_name.clone(),
                driver: printer.driver_name.clone(),
                is_default: printer.is_default(),
                accepts_xps: printer.accepts_xps(),
            })
        });
        let printers: Vec<_> = printers.collect();
        if !printers.is_empty() {
            self.events.send(FromClient::Device(Event::HasPrinters(client.clone(), printers)));
        }
    }

    fn on_devices_removed(&mut self, devices: &[u32]) {
        if let Some(client) = &self.handle {
            devices.iter().for_each(|device| client.forget_device(*device));
        }
        self.events.send(FromClient::Device(Event::Removed(devices.to_vec())));
    }
}

/// Tells the desktop that asked how it went, also if the client sees another one by then.
pub fn answer(desktop: &Agent, ask: u32, done: Option<anyhow::Result<Vec<u8>>>) {
    let (refused, bytes) = match done {
        Some(Ok(bytes)) => (None, bytes),
        Some(Err(error)) => {
            debug!(error = format!("{error:#}"), "the client refused something");
            (Some(refusal(error.downcast_ref::<RdpdrStatus>().map(|refused| refused.status))), Vec::new())
        }
        // The client has no such device.
        None => (Some(Refusal::Missing), Vec::new()),
    };
    let _ = desktop.send((ToAgent::Worked { ask, refused }, bytes));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_hears_why_the_client_refused() {
        let known = [
            (NtStatus::ACCESS_DENIED, Refusal::Denied),
            (NtStatus::OBJECT_NAME_COLLISION, Refusal::Exists),
            (NtStatus::NO_SUCH_FILE, Refusal::Missing),
            (NtStatus::NOT_A_DIRECTORY, Refusal::NotAFolder),
            (NtStatus::DIRECTORY_NOT_EMPTY, Refusal::NotEmpty),
            (NtStatus::NOT_SUPPORTED, Refusal::NotPossible),
            (NtStatus::UNSUCCESSFUL, Refusal::Failed),
        ];
        for (status, reason) in known {
            assert_eq!(refusal(Some(status)), reason);
        }
        assert_eq!(refusal(None), Refusal::Failed);
    }
}
