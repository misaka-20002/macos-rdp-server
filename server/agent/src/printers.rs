//! The client's printers as print queues of this Mac. The queues are macrdp's; their jobs go to the client through the
//! connection service.

use std::collections::HashMap;

use anyhow::{ensure, Result};
use link::printer::Printer;
use link::FromAgent;
use tokio::runtime::Runtime;

use crate::asks::Client;

#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/rdpdr/pdf.rs"]
mod pdf;
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/rdpdr/printer.rs"]
mod printer;
#[allow(dead_code, unused_imports)]
#[path = "../../../macrdp-kerberos/src/rdpdr/xps.rs"]
mod xps;

/// The name that the shared part knows it by.
use Client as RdpdrHandle;

impl Client {
    fn use_xps(&self, printer: u32) -> Result<()> {
        self.tells(|permit| FromAgent::UseXps { permit, printer });
        Ok(())
    }

    async fn print(&self, printer: u32, job: &[u8]) -> Result<()> {
        ensure!(job.len() <= link::MAX_BYTES, "the job is too big");
        self.asks(|permit, ask| FromAgent::Print { permit, ask, printer }, job.to_vec()).await.map(drop)
    }
}

pub struct Printers {
    threads: Runtime,
    /// By the client's number. None for one that can't be used.
    queues: HashMap<u32, Option<printer::Printer>>,
}

impl Printers {
    pub fn new() -> std::io::Result<Self> {
        // What an agent that was killed left behind.
        std::thread::spawn(printer::reap_stale);
        let threads =
            tokio::runtime::Builder::new_multi_thread().worker_threads(1).thread_name("printers").enable_all().build()?;
        Ok(Self { threads, queues: HashMap::new() })
    }

    /// All that it has now. The queues of those that are gone go too.
    pub fn client_has(&mut self, printers: Vec<Printer>, client: &Client) {
        let _inside = self.threads.enter();
        self.queues.retain(|id, _| printers.iter().any(|printer| printer.id == *id));
        for printer in printers {
            self.queues.entry(printer.id).or_insert_with(|| {
                let Printer { id, name, driver, is_default, accepts_xps } = printer;
                let announced = printer::Announced { name, driver, is_default, accepts_xps };
                printer::Printer::start(client.clone(), id, &announced)
            });
        }
    }

    pub fn client_goes(&mut self) {
        self.queues.clear();
    }
}
