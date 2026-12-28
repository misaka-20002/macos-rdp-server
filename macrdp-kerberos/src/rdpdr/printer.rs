//! Printer redirection (`--enable-printer-redirection`): the client's printers in the Mac's print dialog.
//!
//! Each printer gets a print queue of its own while the client is connected. Adding one takes an
//! administrator of the Mac but no root. The queue sends its jobs to a port of this process on
//! 127.0.0.1, and they go on to the client over MS-RDPEPC. As with any printer of a Mac, other
//! accounts on it could print there too; the queue itself refuses them.
//!
//! A Windows host prints XPS on a client that accepts it ("Easy Print"), so that it needs no driver
//! for the printer. macOS prints PDF, and each page of it becomes a picture in an XPS document.

use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use ironrdp_rdpdr::pdu::epc::PrinterAnnounce;
use ironrdp_server::RdpdrHandle;
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

use crate::command::run_with_timeout;

const PREFIX: &str = "macrdp_";
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// The biggest job in the queue's format.
const MAX_JOB: u64 = 512 * 1024 * 1024;

/// What the client's printer takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Xps,
    Pdf,
    PostScript,
}

/// `None` for a printer that only takes what its own Windows driver makes.
fn format_for(printer: &PrinterAnnounce) -> Option<Format> {
    let driver = printer.driver_name.to_lowercase();
    if printer.accepts_xps() {
        Some(Format::Xps)
    } else if driver.contains("print to pdf") {
        Some(Format::Pdf)
    } else if driver == "ms publisher imagesetter" || driver.contains("postscript") {
        // What clients on the Mac and Linux ask for.
        Some(Format::PostScript)
    } else {
        None
    }
}

/// Paper sizes in points.
const PAPERS: [(&str, &str, u32, u32); 6] = [
    ("Letter", "US Letter", 612, 792),
    ("Legal", "US Legal", 612, 1008),
    ("Tabloid", "Tabloid", 792, 1224),
    ("A3", "A3", 842, 1191),
    ("A4", "A4", 595, 842),
    ("A5", "A5", 420, 595),
];

/// What a printer usually can't print on, in points: 4 mm.
const MARGIN: u32 = 12;

/// The printer description that tells macOS about the paper sizes and the format to send.
fn ppd(format: Format, paper: &str) -> String {
    use std::fmt::Write as _;
    let mut ppd = include_str!("printer.ppd").replace(
        "@FORMAT@",
        match format {
            Format::Xps | Format::Pdf => "application/pdf application/pdf",
            Format::PostScript => "application/vnd.cups-postscript application/postscript",
        },
    );
    for option in ["PageSize", "PageRegion"] {
        let _ = write!(
            ppd,
            "*OpenUI *{option}: PickOne\n*OrderDependency: 10 AnySetup *{option}\n*Default{option}: {paper}\n"
        );
        for (name, title, w, h) in PAPERS {
            let _ = writeln!(
                ppd,
                r#"*{option} {name}/{title}: "<</PageSize[{w} {h}]>>setpagedevice""#
            );
        }
        let _ = writeln!(ppd, "*CloseUI: *{option}");
    }
    let _ = writeln!(ppd, "*DefaultImageableArea: {paper}\n*DefaultPaperDimension: {paper}");
    for (name, title, w, h) in PAPERS {
        let _ = writeln!(
            ppd,
            "*ImageableArea {name}/{title}: \"{MARGIN} {MARGIN} {} {}\"\n*PaperDimension {name}/{title}: \"{w} {h}\"",
            w - MARGIN,
            h - MARGIN
        );
    }
    ppd
}

/// The paper of a region such as `en_US` or `zh-Hans_CN@calendar=gregorian`.
fn paper_for(locale: &str) -> &'static str {
    const LETTER: [&str; 8] = ["US", "CA", "MX", "PH", "PR", "CL", "CO", "VE"];
    let region = locale.split('@').next().unwrap_or_default();
    let region = region.rsplit(['_', '-']).next().unwrap_or_default();
    if LETTER.contains(&region) {
        "Letter"
    } else {
        "A4"
    }
}

/// The name that people see, as Windows forms it.
fn title(printer: &PrinterAnnounce) -> String {
    let name: String = printer
        .printer_name
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    let name = name.trim();
    let name = if name.is_empty() { "Printer" } else { name };
    format!("{name} (redirected)")
}

/// A queue of the Mac for a printer of the client. It goes away when this is dropped.
#[derive(Debug)]
pub struct Printer {
    _stop: oneshot::Sender<()>,
}

impl Printer {
    pub fn start(handle: RdpdrHandle, device_id: u32, printer: &PrinterAnnounce) -> Option<Self> {
        let title = title(printer);
        let Some(format) = format_for(printer) else {
            warn!(
                device_id,
                name = title,
                driver = printer.driver_name,
                "printer: the client only takes its own driver's data for it, so it is left out"
            );
            return None;
        };
        let default = printer.is_default();
        let (stop, stopped) = oneshot::channel();
        tokio::spawn(async move {
            let queue = format!("{PREFIX}{}_{device_id}", std::process::id());
            match open(&queue, &title, format, default).await {
                Ok(listener) => {
                    info!(device_id, queue, name = title, ?format, "printer: ready");
                    tokio::select! {
                        _ = stopped => {}
                        e = serve(&listener, &handle, device_id, format) => {
                            warn!(device_id, error = %e, "printer: stopped");
                        }
                    }
                }
                Err(e) => warn!(device_id, name = title, error = %e, "printer: not available"),
            }
            // The Mac's print system may take a while, so not on the server's thread.
            let _ = tokio::task::spawn_blocking(move || remove(&queue)).await;
        });
        Some(Self { _stop: stop })
    }
}

/// Adds the queue. The listener has its jobs.
async fn open(queue: &str, title: &str, format: Format, default: bool) -> Result<TcpListener> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    let (queue, title) = (queue.to_owned(), title.to_owned());
    tokio::task::spawn_blocking(move || add(&queue, &title, format, port, default)).await??;
    Ok(listener)
}

/// Prints the jobs one after another. A job waits in the Mac's queue meanwhile.
async fn serve(
    listener: &TcpListener,
    handle: &RdpdrHandle,
    device_id: u32,
    format: Format,
) -> anyhow::Error {
    if format == Format::Xps {
        if let Err(e) = handle.use_xps(device_id) {
            return e;
        }
    }
    loop {
        let (mut stream, _) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(e) => return e.into(),
        };
        let printed = async {
            let mut job = Vec::new();
            (&mut stream).take(MAX_JOB + 1).read_to_end(&mut job).await?;
            if job.len() as u64 > MAX_JOB {
                bail!("the job is too big");
            }
            if job.is_empty() {
                debug!(device_id, "printer: an empty job");
                return Ok(());
            }
            if format == Format::Xps {
                job = tokio::task::spawn_blocking(move || super::pdf::to_xps(&job)).await??;
            }
            info!(device_id, bytes = job.len(), "printer: sending a job to the client");
            handle.print(device_id, &job).await?;
            info!(device_id, "printer: the client has the job");
            Ok(())
        };
        if let Err(e) = printed.await {
            warn!(device_id, error = %e, "printer: a job wasn't printed");
        }
        // The stream closes only now, so the job shows as printing until then.
    }
}

/// Queues to remove when the process ends without dropping them.
static QUEUES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn queues() -> std::sync::MutexGuard<'static, Vec<String>> {
    QUEUES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs a command of the print system. Its messages are in English for what reads them here.
fn run(program: &str, arguments: &[&str]) -> Result<String> {
    let mut command = Command::new(program);
    command.args(arguments).env("LC_ALL", "C");
    let output = run_with_timeout(command, COMMAND_TIMEOUT).map_err(|e| anyhow!("{program}: {e}"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("{program}: {}", error.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn add(queue: &str, title: &str, format: Format, port: u16, default: bool) -> Result<()> {
    let locale = run("/usr/bin/defaults", &["read", "-g", "AppleLocale"]).unwrap_or_default();
    let file = std::env::temp_dir().join(format!("{queue}.ppd"));
    std::fs::write(&file, ppd(format, paper_for(locale.trim())))
        .with_context(|| format!("write {}", file.display()))?;
    let user = format!("allow:{}", run("/usr/bin/id", &["-un"])?.trim());
    let uri = format!("socket://127.0.0.1:{port}/");
    let path = file.to_string_lossy().into_owned();
    queues().push(queue.to_owned());
    let added = run(
        "/usr/sbin/lpadmin",
        &[
            "-p", queue, "-D", title, "-v", &uri, "-P", &path, "-u", &user,
            "-o", "printer-is-shared=false",
            // Rather than stopping the queue.
            "-o", "printer-error-policy=abort-job",
            "-E",
        ],
    );
    let _ = std::fs::remove_file(&file);
    added.context("the Mac didn't add it; the Mac user has to be an administrator")?;
    // The client's default printer is the session's, unless the Mac has one.
    if default && !run("/usr/bin/lpstat", &["-d"]).is_ok_and(|d| d.contains(": ")) {
        if let Err(e) = run("/usr/sbin/lpadmin", &["-d", queue]) {
            debug!(error = %e, "printer: not made the default");
        }
    }
    Ok(())
}

fn remove(queue: &str) {
    match run("/usr/sbin/lpadmin", &["-x", queue]) {
        Ok(_) => info!(queue, "printer: removed"),
        Err(e) => debug!(queue, error = %e, "printer: not removed"),
    }
    queues().retain(|q| q != queue);
}

/// For a process that ends without dropping anything.
pub fn shutdown_cleanup() {
    let left = std::mem::take(&mut *queues());
    for queue in left {
        remove(&queue);
    }
}

/// Removes the queues of a server that was killed.
pub fn reap_stale() {
    let Ok(all) = run("/usr/bin/lpstat", &["-e"]) else {
        return; // No printers.
    };
    for queue in stale(&all, &crate::reaper::process_is_alive) {
        remove(queue);
    }
}

fn stale<'a>(queues: &'a str, is_alive: &dyn Fn(i32) -> bool) -> Vec<&'a str> {
    queues
        .lines()
        .filter(|queue| {
            queue
                .strip_prefix(PREFIX)
                .and_then(|rest| rest.split_once('_'))
                .and_then(|(pid, _)| pid.parse().ok())
                .is_some_and(|pid| !is_alive(pid))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announced(flags: u32, driver: &str, name: &str) -> PrinterAnnounce {
        PrinterAnnounce {
            flags,
            driver_name: driver.to_owned(),
            printer_name: name.to_owned(),
        }
    }

    #[test]
    fn the_format_follows_what_the_client_takes() {
        let format = |flags, driver| format_for(&announced(flags, driver, "x"));
        assert_eq!(format(0x12, "HP LaserJet"), Some(Format::Xps));
        assert_eq!(format(0, "Microsoft Print to PDF"), Some(Format::Pdf));
        assert_eq!(format(4, "MS Publisher Imagesetter"), Some(Format::PostScript));
        assert_eq!(format(0, "HP LaserJet"), None);
    }

    #[test]
    fn titles_are_safe_to_show() {
        assert_eq!(title(&announced(0, "", "Büro\n 2")), "Büro 2 (redirected)");
        assert_eq!(title(&announced(0, "", "\t")), "Printer (redirected)");
    }

    #[test]
    fn the_region_decides_the_paper() {
        assert_eq!(paper_for("en_US"), "Letter");
        assert_eq!(paper_for("en_US@calendar=gregorian"), "Letter");
        assert_eq!(paper_for("zh-Hans_CN"), "A4");
        assert_eq!(paper_for(""), "A4");
    }

    #[test]
    fn only_queues_of_dead_servers_are_stale() {
        let all = "macrdp_7_1\nmacrdp_8_1\nOffice\nmacrdp_x_1\nmacrdp_7_2\n";
        assert_eq!(stale(all, &|pid| pid == 8), ["macrdp_7_1", "macrdp_7_2"]);
    }

    /// The Mac's own checker for printer descriptions.
    #[test]
    fn the_printer_description_is_valid() {
        for (format, paper) in [(Format::Xps, "Letter"), (Format::PostScript, "A4")] {
            let file = std::env::temp_dir().join(format!("macrdp-{}-{format:?}.ppd", std::process::id()));
            std::fs::write(&file, ppd(format, paper)).unwrap();
            let checked = run("/usr/bin/cupstestppd", &["-q", &file.to_string_lossy()]);
            std::fs::remove_file(&file).unwrap();
            checked.unwrap();
        }
    }

    /// Adds a real queue, prints two pages of text to it, and removes it.
    /// Set `XPS_OUT` to keep what the client would get.
    #[tokio::test]
    #[ignore = "adds a printer to this Mac for a moment"]
    async fn a_queue_prints_to_its_port() {
        let queue = format!("{PREFIX}{}_1", std::process::id());
        let listener = open(&queue, "Test (redirected)", Format::Xps, false).await.unwrap();
        let text = std::env::temp_dir().join(format!("{queue}.txt"));
        std::fs::write(&text, "A line of text\n".repeat(80)).unwrap();
        let print = {
            let (queue, text) = (queue.clone(), text.to_string_lossy().into_owned());
            tokio::task::spawn_blocking(move || run("/usr/bin/lp", &["-d", &queue, &text]))
        };
        let job = tokio::time::timeout(Duration::from_secs(30), async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut job = Vec::new();
            stream.read_to_end(&mut job).await.unwrap();
            job
        })
        .await;
        print.await.unwrap().unwrap();
        let _ = std::fs::remove_file(&text);
        remove(&queue);
        assert!(!run("/usr/bin/lpstat", &["-e"]).unwrap_or_default().contains(&queue));
        let xps = super::super::pdf::to_xps(&job.expect("the job arrives")).unwrap();
        assert!(String::from_utf8_lossy(&xps).contains("/Pages/2.fpage"));
        if let Ok(path) = std::env::var("XPS_OUT") {
            std::fs::write(path, &xps).unwrap();
        }
    }
}
