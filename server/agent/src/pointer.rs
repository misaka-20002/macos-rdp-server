//! The client draws the mouse pointer itself, and has to know its shape: an arrow, a beam in text, the cross of a
//! screenshot.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agent::serve::Outgoing;
use core_graphics::display::CGDisplay;
use ironrdp_server::DisplayUpdate;
use link::{FromAgent, PointerShape};
use tracing::{info, warn};

use crate::capture::SharedDesktopSize;
use crate::cursor::CursorState;

/// macOS doesn't tell when it changes.
const LOOK: Duration = Duration::from_millis(33);

/// Tells the client the shape until this is dropped.
pub struct Pointer(Arc<AtomicBool>);

impl Drop for Pointer {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl Pointer {
    /// For pictures of this size from this display. On a thread of its own: without it, the client has its own arrow.
    pub fn new(show: u32, display: u32, size: (u16, u16), to: Outgoing) -> Self {
        let ended = Arc::new(AtomicBool::new(false));
        let end = Arc::clone(&ended);
        // macOS gives the image for a display with one pixel per point.
        let scale = (f64::from(size.0) / CGDisplay::new(display).bounds().size.width.max(1.0)).clamp(1.0, 4.0);
        let watch = move || {
            let mut cursor = match CursorState::new(SharedDesktopSize::new(size.0, size.1), display, scale) {
                Ok(cursor) => cursor,
                Err(error) => return warn!(%error, "the client doesn't get the pointer's shape"),
            };
            let mut first = true;
            while !end.load(Ordering::Relaxed) {
                for update in objc2::rc::autoreleasepool(|_| cursor.poll()) {
                    let (shape, pixels) = match update {
                        DisplayUpdate::RGBAPointer(new) => {
                            let shape = PointerShape { width: new.width, height: new.height, hot: (new.hot_x, new.hot_y) };
                            (Some(shape), new.data)
                        }
                        DisplayUpdate::HidePointer => (None, Vec::new()),
                        _ => continue,
                    };
                    if std::mem::take(&mut first) {
                        info!(?shape, scale, "the client gets the pointer's shape");
                    }
                    if to.send((FromAgent::Pointer { show, shape }, pixels)).is_err() {
                        return;
                    }
                }
                std::thread::sleep(LOOK);
            }
        };
        if let Err(error) = std::thread::Builder::new().name("pointer".into()).spawn(watch) {
            warn!(%error, "the client doesn't get the pointer's shape");
        }
        Self(ended)
    }
}
