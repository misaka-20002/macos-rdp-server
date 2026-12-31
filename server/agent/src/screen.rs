//! The display that the client's window is for this desktop: macOS draws the desktop in the window's size. A client that
//! uses several monitors gets one for each. They are there only while a client sees the desktop, and until the login
//! window is on the screen after that.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use core_graphics::display::CGDisplay;
use tracing::{info, warn};

use crate::monitor_layout::Layout;
use crate::virtual_display::{fit_scale, VirtualDisplay};
use crate::{input, main_display};

/// macOS gives displays with the same product the same mode, and refuses a second one with the same serial too. So both
/// differ from those of macrdp ("macr", "macH").
const PRODUCT: u32 = u32::from_be_bytes(*b"macS");
const SERIAL: u32 = 0x0020_0000;
/// Of the first display beside the main one.
const NEXT_PRODUCT: u32 = u32::from_be_bytes(*b"mcS1");
const REFRESH_HZ: u32 = 60;
/// How long macOS may take to let go of the last display.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long it may take to change the main one. After a change of person, other displays still come and go, and what
/// was arranged can be lost.
const ARRANGES: Duration = Duration::from_secs(6);
const ARRANGE_AGAIN: Duration = Duration::from_millis(500);
/// Orders come in pairs: the one after "withdraw" may need the display still.
const STAYS: Duration = Duration::from_millis(500);
/// macOS has room for so few points at least on its own displays. With less, some windows don't fit.
const FEWEST_POINTS: (f64, f64) = (1024.0, 640.0);
/// How wide macOS draws what is on a display, in pixels, at most: two for each point. Until it is found to draw less,
/// that is the largest that a display can be created with.
static DRAWS: AtomicU32 = AtomicU32::new(8192);
/// What macOS 26 drew.
const DRAWS_LESS: u32 = 4096;
/// For a login window that no client sees yet.
const ANY_SIZE: (u16, u16) = (1920, 1080);

/// What a display is to be.
#[derive(Clone, Copy, Debug)]
pub struct Place {
    /// In pixels. Even numbers.
    pub size: (u16, u16),
    /// Pixels per point.
    pub scale: f64,
    /// In points, from the corner of the main one.
    pub at: (i32, i32),
}

impl Place {
    pub fn main(size: (u16, u16)) -> Self {
        Self { size, scale: scale(size, None, DRAWS_LESS), at: (0, 0) }
    }
}

/// Things are as large as Windows draws them there. But macOS draws two pixels for each point: with a larger scale they
/// would have to be blown up. If the client doesn't say how large they are, it depends on the size.
fn scale((width, height): (u16, u16), percent: Option<u16>, draws: u32) -> f64 {
    let Some(percent) = percent else { return fit_scale(width.into(), height.into(), false) };
    let (width, height) = (f64::from(width), f64::from(height));
    let most = (width / FEWEST_POINTS.0).min(height / FEWEST_POINTS.1).min(2.0);
    let least = (2.0 * width / f64::from(draws)).max(1.0);
    (f64::from(percent) / 100.0).min(most).max(least)
}

/// The displays for a client's monitors, whose pictures have these sizes.
pub fn places(layout: &Layout, sizes: &[(u16, u16)]) -> Vec<Place> {
    let draws = DRAWS.load(Ordering::Relaxed);
    let scales: Vec<_> = sizes.iter().zip(layout.scales()).map(|(size, percent)| scale(*size, *percent, draws)).collect();
    // If they can't touch as the client's monitors do, everything is equally large on all of them.
    let (scales, places) = match layout.origins_in_points(&scales) {
        Some(places) => (scales, places),
        None => {
            // The largest one, which every display can have.
            let scale = scales.iter().copied().fold(1.0, f64::max);
            (vec![scale; scales.len()], layout.uniform_origins(scale))
        }
    };
    sizes.iter().zip(scales).zip(places).map(|((size, scale), at)| Place { size: *size, scale, at }).collect()
}

#[derive(Clone, Default)]
pub struct Screen {
    /// The main one is the first.
    displays: Arc<Mutex<Vec<VirtualDisplay>>>,
    /// Counts what was asked for: only the last one matters.
    newest: Arc<AtomicU32>,
}

/// Puts the displays in their places, with the first one as the main one. True if anything moved.
fn arrange(displays: &[(u32, i32, i32)]) -> Result<bool> {
    let id = displays.first().context("no display")?.0;
    let since = Instant::now();
    let mut moved = main_display::arrange_as_main(displays)?;
    let mut arranged = Instant::now();
    while CGDisplay::main().id != id {
        anyhow::ensure!(since.elapsed() < ARRANGES, "macOS doesn't make it the main display");
        if arranged.elapsed() > ARRANGE_AGAIN {
            moved |= main_display::arrange_as_main(displays)?;
            arranged = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(moved)
}

/// The first one is the main one.
fn create(number: usize, place: &Place) -> Result<VirtualDisplay> {
    let ((width, height), scale) = (pixels(place), place.scale);
    // A client has 16 monitors at most.
    let number = number as u32;
    // SAFETY: it can't fail.
    let serial = number << 24 | SERIAL | (unsafe { libc::geteuid() } & 0x000F_FFFF);
    let product = if number == 0 { PRODUCT } else { NEXT_PRODUCT + number - 1 };
    let since = Instant::now();
    let mut display = loop {
        match VirtualDisplay::new_with_identity(width, height, REFRESH_HZ, true, scale, serial, Some(product)) {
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

fn pixels(place: &Place) -> (u32, u32) {
    (place.size.0.into(), place.size.1.into())
}

/// An error if macOS doesn't draw as many pixels as such a scale takes. Then [`places`] uses larger ones.
fn draws_finely(display: &VirtualDisplay, place: &Place) -> Result<()> {
    let drawn = CGDisplay::new(display.display_id()).display_mode().map_or(0, |mode| mode.pixel_width());
    let needed = 2.0 * f64::from(place.size.0) / place.scale;
    if drawn == 0 || drawn >= u64::from(place.size.0) || needed <= f64::from(DRAWS_LESS) {
        return Ok(());
    }
    DRAWS.store(DRAWS_LESS, Ordering::Relaxed);
    anyhow::bail!("macOS draws only {drawn} pixels for {place:?}")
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

    fn displays(&self) -> MutexGuard<'_, Vec<VirtualDisplay>> {
        self.displays.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes the displays, or changes their sizes, and makes the first one the main one. Gives their IDs, with None for
    /// one beside the main one that doesn't work. May take seconds.
    pub fn fit(&self, asked: u32, places: &[Place], windows: bool) -> Result<Vec<Option<u32>>> {
        let since = Instant::now();
        let mut displays = self.displays();
        self.still_wanted(asked)?;
        // Those that are gone, or that macOS has given another number, are made again, and so are the ones after them,
        // which are known by their number here.
        let there = displays.iter_mut().map_while(VirtualDisplay::refresh_id).count();
        displays.truncate(there.min(places.len()));
        let (mut made, mut changed) = (false, false);
        for (number, place) in places.iter().enumerate() {
            let done = match displays.get_mut(number) {
                Some(display) if display.mode_px() == pixels(place) && display.ui_scale() == place.scale => continue,
                Some(display) => {
                    let (width, height) = pixels(place);
                    display.resize(width, height, place.scale)
                }
                None => create(number, place).map(|display| {
                    made = true;
                    displays.push(display);
                }),
            };
            changed = true;
            if let (Ok(()), Some(display)) = (&done, displays.get(number)) {
                draws_finely(display, place)?;
            }
            match done {
                Ok(()) => {}
                Err(error) if number == 0 => return Err(error),
                Err(error) => {
                    warn!(number, error = format!("{error:#}"), "no display for this monitor and those after it");
                    displays.truncate(number);
                    break;
                }
            }
        }
        let ids: Vec<u32> = displays.iter().map(VirtualDisplay::display_id).collect();
        let arranged: Vec<_> = ids.iter().zip(places).map(|(id, place)| (*id, place.at.0, place.at.1)).collect();
        let moved = arrange(&arranged)?;
        if made || changed || moved {
            info!(?ids, ?places, made, moved, ms = since.elapsed().as_millis(), "the displays are ready");
        }
        if windows && (made || moved) {
            // They may be on another display, which the client doesn't see.
            let ids = ids.clone();
            std::thread::spawn(move || {
                let windows = input::gather_windows_onto_displays(ids[0], &ids[1..]);
                info!(windows, "brought the windows to the client's displays");
            });
        }
        Ok((0..places.len()).map(|number| ids.get(number).copied()).collect())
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
        let mut displays = self.displays();
        if self.still_wanted(asked).is_ok() && !displays.is_empty() {
            displays.clear();
            info!("the client's displays are gone");
        }
    }

    /// Does something for which macOS needs a display, whatever its size. May take seconds.
    pub fn with_any<T>(&self, asked: u32, work: impl FnOnce() -> T) -> T {
        {
            let mut displays = self.displays();
            if self.still_wanted(asked).is_ok() && displays.is_empty() {
                match create(0, &Place::main(ANY_SIZE)) {
                    Ok(made) => displays.push(made),
                    Err(error) => warn!(error = format!("{error:#}"), "no display for the login window"),
                }
            }
        }
        let done = work();
        self.remove_now(asked);
        done
    }
}

/// The displays to show: the client's own if they work.
pub fn fit_or_main(
    screen: &Screen,
    asked: u32,
    places: impl Fn() -> Vec<Place>,
    windows: bool,
) -> Result<Vec<Option<u32>>> {
    let drew = DRAWS.load(Ordering::Relaxed);
    let mut done = screen.fit(asked, &places(), windows);
    if let (Err(error), true) = (&done, DRAWS.load(Ordering::Relaxed) != drew) {
        info!(error = format!("{error:#}"), "using larger scales");
        done = screen.fit(asked, &places(), windows);
    }
    done.or_else(|error| {
        screen.still_wanted(asked)?;
        warn!(error = format!("{error:#}"), "no display of the client's own; showing the main one");
        Ok(vec![Some(CGDisplay::main().id)])
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn things_are_as_large_as_windows_draws_them() {
        let scale = |size, percent| scale(size, Some(percent), 8192);
        assert_eq!(scale((2880, 1920), 200), 2.0);
        assert_eq!(scale((3840, 2160), 150), 1.5);
        assert_eq!(scale((2560, 1440), 100), 1.0);
        // macOS draws no more pixels for a point.
        assert_eq!(scale((3840, 2160), 300), 2.0);
        // A small window still has room for the windows of macOS.
        assert_eq!(scale((1280, 800), 200), 1.25);
        assert_eq!(scale((800, 600), 200), 1.0);
    }

    #[test]
    fn it_depends_on_the_size_if_the_client_doesn_t_say() {
        assert_eq!(scale((3840, 2160), None, 8192), 2.0);
        assert_eq!(scale((1920, 1080), None, 8192), 1.0);
    }

    #[test]
    fn a_macos_that_draws_less_gets_a_larger_scale() {
        assert_eq!(scale((3840, 2160), Some(150), DRAWS_LESS), 1.875);
        assert_eq!(scale((2880, 1920), Some(150), DRAWS_LESS), 1.5);
    }
}
