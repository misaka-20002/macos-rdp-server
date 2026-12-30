//! The display that the client's window is for this desktop: macOS draws the desktop in the window's size. It is there
//! only while a client sees the desktop, and until the login window is on the screen after that.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use core_graphics::display::CGDisplay;
use tracing::{info, warn};

use crate::virtual_display::{fit_scale, VirtualDisplay};
use crate::{input, main_display, old_server};

/// macOS gives displays with the same product the same mode, and refuses a second one with the same serial too. So both
/// differ from those of macrdp ("macr", "macH").
const PRODUCT: u32 = u32::from_be_bytes(*b"macS");
const SERIAL: u32 = 0x0020_0000;
const REFRESH_HZ: u32 = 60;
/// How long macOS may take to let go of the last display.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long it may take to change the main one. After a change of person, other displays still come and go, and what
/// was arranged can be lost.
const ARRANGES: Duration = Duration::from_secs(6);
const ARRANGE_AGAIN: Duration = Duration::from_millis(500);
/// Orders come in pairs: the one after "withdraw" may need the display still.
const STAYS: Duration = Duration::from_millis(500);
/// For a login window that no client sees yet.
const ANY_SIZE: (u16, u16) = (1920, 1080);

#[derive(Clone, Default)]
pub struct Screen {
    display: Arc<Mutex<Option<VirtualDisplay>>>,
    /// Counts what was asked for: only the last one matters.
    newest: Arc<AtomicU32>,
}

/// True if anything moved.
fn make_main(id: u32) -> Result<bool> {
    let since = Instant::now();
    let mut moved = main_display::arrange_as_main(&[(id, 0, 0)])?;
    let mut arranged = Instant::now();
    while CGDisplay::main().id != id {
        anyhow::ensure!(since.elapsed() < ARRANGES, "macOS doesn't make it the main display");
        if arranged.elapsed() > ARRANGE_AGAIN {
            moved |= main_display::arrange_as_main(&[(id, 0, 0)])?;
            arranged = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(moved)
}

fn create((width, height): (u16, u16)) -> Result<VirtualDisplay> {
    let (width, height) = (u32::from(width), u32::from(height));
    let scale = fit_scale(width, height, false);
    // SAFETY: it can't fail.
    let serial = SERIAL | (unsafe { libc::geteuid() } & 0x000F_FFFF);
    let since = Instant::now();
    let mut display = loop {
        match VirtualDisplay::new_with_identity(width, height, REFRESH_HZ, true, scale, serial, Some(PRODUCT)) {
            Ok(display) => break display,
            // The last one may not be gone yet.
            Err(_) if since.elapsed() < PATIENCE => std::thread::sleep(Duration::from_millis(100)),
            Err(error) => return Err(error),
        }
    };
    // macOS may have remembered another size for it.
    let points = display.size_pts();
    if (points.0 * scale - f64::from(width)).abs() > scale || (points.1 * scale - f64::from(height)).abs() > scale {
        display.resize(width, height, scale)?;
    }
    Ok(display)
}

impl Screen {
    /// Before [`Screen::fit`]. What was asked for earlier isn't wanted any more.
    pub fn ask(&self) -> u32 {
        self.newest.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn still_wanted(&self, asked: u32) -> Result<()> {
        anyhow::ensure!(asked == self.newest.load(Ordering::Relaxed), "something else is wanted now");
        Ok(())
    }

    fn display(&self) -> MutexGuard<'_, Option<VirtualDisplay>> {
        self.display.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the display, or changes its size, and makes it the main one. Gives its ID. May take seconds.
    pub fn fit(&self, asked: u32, size: (u16, u16), windows: bool) -> Result<u32> {
        let since = Instant::now();
        let mut display = self.display();
        self.still_wanted(asked)?;
        // One that is gone, or that macOS has given another number, is made again.
        if display.as_mut().is_some_and(|display| display.refresh_id().is_none()) {
            *display = None;
        }
        let made = display.is_none();
        let (width, height) = (u32::from(size.0), u32::from(size.1));
        let changed = match &mut *display {
            Some(display) if display.mode_px() == (width, height) => false,
            Some(display) => {
                display.resize(width, height, fit_scale(width, height, false))?;
                true
            }
            none => {
                // The login window has none.
                if windows {
                    old_server::end();
                }
                *none = Some(create(size)?);
                true
            }
        };
        let screen = display.as_ref().context("no display")?;
        let id = screen.display_id();
        let moved = make_main(id)?;
        if made || changed || moved {
            info!(id, ?size, points = ?screen.size_pts(), made, moved, ms = since.elapsed().as_millis(), "the display is ready");
        }
        if windows && (made || moved) {
            // They may be on another display, which the client doesn't see.
            std::thread::spawn(move || {
                let windows = input::gather_windows_onto_display(id);
                info!(windows, "brought the windows to the client's display");
            });
        }
        Ok(id)
    }

    /// The windows go to another display.
    pub fn remove(&self) {
        let (asked, screen) = (self.ask(), self.clone());
        std::thread::spawn(move || {
            std::thread::sleep(STAYS);
            screen.remove_now(asked);
        });
    }

    fn remove_now(&self, asked: u32) {
        let mut display = self.display();
        if self.still_wanted(asked).is_ok() && display.take().is_some() {
            info!("the display is gone");
        }
    }

    /// Does something for which macOS needs a display, whatever its size. May take seconds.
    pub fn with_any<T>(&self, asked: u32, work: impl FnOnce() -> T) -> T {
        {
            let mut display = self.display();
            if self.still_wanted(asked).is_ok() && display.is_none() {
                match create(ANY_SIZE) {
                    Ok(made) => *display = Some(made),
                    Err(error) => warn!(error = format!("{error:#}"), "no display for the login window"),
                }
            }
        }
        let done = work();
        self.remove_now(asked);
        done
    }
}

/// The display to show: one of the client's own if it works.
pub fn fit_or_main(screen: &Screen, asked: u32, size: (u16, u16), windows: bool) -> Result<u32> {
    screen.fit(asked, size, windows).or_else(|error| {
        screen.still_wanted(asked)?;
        warn!(error = format!("{error:#}"), "no display of the client's own; showing the main one");
        Ok(CGDisplay::main().id)
    })
}
