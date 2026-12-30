//! The client draws the mouse pointer itself. This tells it which shape.

use ironrdp_server::{DisplayUpdate, RGBAPointer, RdpServerDisplayUpdates, ServerResult};
use link::PointerShape;
use tokio::sync::watch;

/// The shape for the client.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Pointer {
    /// The client's own arrow.
    #[default]
    Arrow,
    Hidden,
    /// With its pixels, as RDP has them.
    Shape(PointerShape, Vec<u8>),
}

impl Pointer {
    /// What an agent says. None if the pixels don't fit the shape.
    pub fn from_agent(shape: Option<PointerShape>, pixels: &[u8]) -> Option<Self> {
        let Some(shape) = shape else { return Some(Self::Hidden) };
        let size = usize::from(shape.width) * usize::from(shape.height) * 4;
        let inside = shape.hot.0 < shape.width && shape.hot.1 < shape.height;
        (inside && pixels.len() == size).then(|| Self::Shape(shape, pixels.to_vec()))
    }
}

/// All pictures go through [`crate::graphics`], and only the pointer this way.
pub struct Updates {
    shape: watch::Receiver<Pointer>,
}

impl Updates {
    pub fn new(mut shape: watch::Receiver<Pointer>) -> Self {
        // The client has none yet.
        shape.mark_changed();
        Self { shape }
    }
}

#[async_trait::async_trait]
impl RdpServerDisplayUpdates for Updates {
    /// Only the newest shape counts.
    async fn next_update(&mut self) -> ServerResult<Option<DisplayUpdate>> {
        if self.shape.changed().await.is_err() {
            return std::future::pending().await;
        }
        Ok(Some(match self.shape.borrow_and_update().clone() {
            Pointer::Arrow => DisplayUpdate::DefaultPointer,
            Pointer::Hidden => DisplayUpdate::HidePointer,
            Pointer::Shape(PointerShape { width, height, hot }, data) => {
                DisplayUpdate::RGBAPointer(RGBAPointer { cache_index: 0, width, height, hot_x: hot.0, hot_y: hot.1, data })
            }
        }))
    }
}
