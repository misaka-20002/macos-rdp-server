//! What `input.rs` of macrdp asks its picture.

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
