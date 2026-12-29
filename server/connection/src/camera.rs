//! The client's camera (MS-RDPECAM). The desktop that the client sees gets the pictures; while the client sees a page,
//! nobody does.

use std::sync::atomic::{AtomicU32, Ordering};

use ironrdp_server::{CameraSampleSink, RdCameraServer, RdCameraServerFactory, ServerEvent, ServerEventSender};
use link::ToAgent;
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

use crate::devices::{Agent, Event};
use crate::hub::FromClient;
use crate::ToHub;

/// Makes the camera's channels of a connection.
pub struct Factory {
    pub events: ToHub,
    /// The channel of each camera is opened through it.
    pub to_client: Option<UnboundedSender<ServerEvent>>,
}

impl ServerEventSender for Factory {
    fn set_sender(&mut self, sender: UnboundedSender<ServerEvent>) {
        self.to_client = Some(sender);
    }
}

impl RdCameraServerFactory for Factory {
    fn build_processor(&self) -> RdCameraServer {
        RdCameraServer::with_sender(self.to_client.clone())
    }

    fn build_sample_sink(&self) -> Option<Box<dyn CameraSampleSink>> {
        static CAMERAS: AtomicU32 = AtomicU32::new(1);
        let camera = CAMERAS.fetch_add(1, Ordering::Relaxed);
        Some(Box::new(Pictures { events: self.events.clone(), camera, size: None }))
    }
}

struct Pictures {
    events: ToHub,
    /// Higher for each that comes.
    camera: u32,
    /// None if they aren't H.264.
    size: Option<(u32, u32)>,
}

impl CameraSampleSink for Pictures {
    fn on_media_type(&mut self, format: u8, width: u32, height: u32) {
        const H264: u8 = 1;
        self.size = (format == H264).then_some((width, height));
        if self.size.is_some() {
            info!(width, height, "the client shares a camera");
        } else {
            warn!(format, "the client's camera has no H.264, and isn't used");
        }
    }

    fn on_sample(&mut self, picture: &[u8]) {
        if let Some((width, height)) = self.size {
            self.events.send(FromClient::Device(Event::Camera { camera: self.camera, width, height, picture: picture.to_vec() }));
        }
    }
}

type Picture = (u32, u32, Vec<u8>);

#[derive(Default)]
pub struct Camera {
    /// The Mac has only one: of several of the client, the one that came last.
    camera: u32,
    /// The last one that needs none before it. The camera runs all the time, and a desktop that comes later can't
    /// show anything without it.
    start: Option<Picture>,
}

impl Camera {
    pub fn desktop_comes(&self, desktop: &Agent) {
        if let Some((width, height, picture)) = &self.start {
            let _ = desktop.send((ToAgent::Camera { width: *width, height: *height }, picture.clone()));
        }
    }

    pub fn sees(&mut self, camera: u32, (width, height): (u32, u32), picture: Vec<u8>, desktop: Option<&Agent>) {
        if camera < self.camera {
            return;
        }
        self.camera = camera;
        if starts(&picture) {
            self.start = Some((width, height, picture.clone()));
        }
        if let Some(desktop) = desktop {
            let _ = desktop.send((ToAgent::Camera { width, height }, picture));
        }
    }
}

/// Whether it has the parameters of H.264, which come with a picture that needs none before it.
fn starts(picture: &[u8]) -> bool {
    picture.windows(4).any(|part| part[..3] == [0, 0, 1] && part[3] & 0x1f == 7)
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;

    #[test]
    fn a_desktop_that_comes_later_gets_a_picture_to_start_with() {
        const START: [u8; 7] = [0, 0, 0, 1, 0x67, 1, 2];
        const NEXT: [u8; 6] = [0, 0, 0, 1, 0x41, 3];
        let (desktop, mut gets) = unbounded_channel();
        let mut camera = Camera::default();
        camera.desktop_comes(&desktop);
        camera.sees(2, (640, 480), START.to_vec(), None);
        camera.sees(2, (640, 480), NEXT.to_vec(), None);
        assert!(gets.try_recv().is_err());
        camera.desktop_comes(&desktop);
        camera.sees(1, (320, 240), START.to_vec(), Some(&desktop));
        camera.sees(2, (640, 480), NEXT.to_vec(), Some(&desktop));
        for picture in [START.to_vec(), NEXT.to_vec()] {
            assert_eq!(gets.try_recv().unwrap(), (ToAgent::Camera { width: 640, height: 480 }, picture));
        }
    }
}
