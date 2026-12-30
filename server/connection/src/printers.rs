//! The client's printers (MS-RDPEPC). The desktop that the client sees has a print queue for each; this passes their
//! jobs on.

use std::collections::HashSet;

use ironrdp_server::RdpdrHandle;
use link::printer::Printer;
use link::ToAgent;
use tracing::{info, warn};

use crate::devices::Agent;
use crate::rdpdr::answer;

#[derive(Default)]
pub struct Printers {
    client: Option<RdpdrHandle>,
    printers: Vec<Printer>,
    /// Those that the client knows to get XPS. It stays that way for the whole connection.
    in_xps: HashSet<u32>,
}

impl Printers {
    /// A client may say again what it has, and add some later.
    pub fn opens(&mut self, client: RdpdrHandle, printers: Vec<Printer>, desktop: Option<&Agent>) {
        info!(printers = printers.len(), "the client shares printers");
        self.client = Some(client);
        let mut again = Vec::new();
        for printer in &printers {
            self.printers.retain(|known| known.id != printer.id);
            if self.in_xps.remove(&printer.id) {
                again.push(printer.id);
            }
        }
        self.printers.extend(printers);
        // The desktop says it only once, and goes on with XPS.
        for printer in again {
            self.use_xps(printer);
        }
        if let Some(desktop) = desktop {
            self.desktop_comes(desktop);
        }
    }

    pub fn removed(&mut self, devices: &[u32], desktop: Option<&Agent>) {
        let before = self.printers.len();
        self.printers.retain(|known| !devices.contains(&known.id));
        self.in_xps.retain(|known| !devices.contains(known));
        if let Some(desktop) = desktop.filter(|_| self.printers.len() < before) {
            self.tell(desktop);
        }
    }

    pub fn desktop_comes(&self, desktop: &Agent) {
        if !self.printers.is_empty() {
            self.tell(desktop);
        }
    }

    /// Always all of them, so that the agent sees which are gone.
    fn tell(&self, desktop: &Agent) {
        let _ = desktop.send((ToAgent::Printers, serde_json::to_vec(&self.printers).unwrap_or_default()));
    }

    /// Every desktop says it, and the client hears it once.
    pub fn use_xps(&mut self, printer: u32) {
        let Some(client) = &self.client else { return };
        let accepts = self.printers.iter().any(|known| known.id == printer && known.accepts_xps);
        if accepts && self.in_xps.insert(printer) {
            if let Err(error) = client.use_xps(printer) {
                warn!(error = format!("{error:#}"), "the client can't be told about XPS");
            }
            info!(printer, "jobs for this printer are XPS");
        }
    }

    pub fn desktop_prints(&self, ask: u32, printer: u32, job: Vec<u8>, desktop: &Agent) {
        let known = self.printers.iter().any(|known| known.id == printer);
        let Some(client) = self.client.clone().filter(|_| known) else {
            return answer(desktop, ask, None);
        };
        let desktop = desktop.clone();
        tokio::spawn(async move {
            info!(printer, bytes = job.len(), "a job for the client's printer");
            let printed = client.print(printer, &job).await;
            match &printed {
                Ok(()) => info!(printer, "the client has the job"),
                Err(error) => warn!(printer, error = format!("{error:#}"), "the client didn't take the job"),
            }
            answer(&desktop, ask, Some(printed.map(|()| Vec::new())));
        });
    }
}
