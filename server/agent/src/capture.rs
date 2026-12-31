//! What `input.rs` and `audio.rs` of macrdp ask its picture.

use std::sync::{Arc, Mutex, PoisonError};

/// The size of the pictures.
#[derive(Clone)]
pub struct SharedDesktopSize(Arc<Mutex<(u16, u16)>>);

impl SharedDesktopSize {
    pub fn new(width: u16, height: u16) -> Self {
        Self(Arc::new(Mutex::new((width, height))))
    }

    pub fn get(&self) -> (u16, u16) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set(&self, (width, height): (u16, u16)) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = (width, height);
    }

    /// The desktop keeps its shape, with bars beside it.
    pub fn letterbox(&self) -> bool {
        true
    }
}

/// Not used here.
pub struct ClickSignal;

impl ClickSignal {
    pub fn record_click(&self) {}
}

/// Not used here: the connection service knows whether the client is minimized.
#[derive(Clone, Debug)]
pub struct SuppressedFlag;

impl SuppressedFlag {
    pub fn load(&self) -> bool {
        false
    }
}

/// For the sound, which macOS only gives together with a display.
#[cfg(target_os = "macos")]
pub async fn shareable_content_for_displays(
) -> Result<screencapturekit::shareable_content::SCShareableContent, screencapturekit::error::SCError> {
    screencapturekit::async_api::AsyncSCShareableContent::create()
        .with_exclude_desktop_windows(true)
        .with_on_screen_windows_only(true)
        .get()
        .await
}

pub fn screen_recording_denied(error: anyhow::Error) -> anyhow::Error {
    error.context("is Screen Recording allowed?")
}
