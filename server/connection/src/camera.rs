//! The client's cameras (MS-RDPECAM). The desktop that the client sees gets the pictures, and only while an app there uses
//! the camera: its channel is open just as long, as with a Windows host.

use ironrdp_server::{
    CameraSampleSink, RdCameraDeviceProcessor, RdCameraDevices, RdCameraServer, RdCameraServerFactory, ServerEvent,
    ServerEventSender,
};
use link::{Recorder, ToAgent};
use tokio::sync::mpsc::UnboundedSender;
use tracing::{info, warn};

use crate::channel::{Client, Open};
use crate::devices::{Agent, Event};
use crate::hub::FromClient;
use crate::ToHub;

/// Makes the channel on which a client lists its cameras.
pub struct Factory(pub ToHub);

impl ServerEventSender for Factory {
    fn set_sender(&mut self, _: UnboundedSender<ServerEvent>) {}
}

impl RdCameraServerFactory for Factory {
    fn build_processor(&self) -> RdCameraServer {
        RdCameraServer::with_devices(Box::new(List(self.0.clone())))
    }
}

struct List(ToHub);

impl RdCameraDevices for List {
    fn added(&mut self, channel_name: String, version: u8) {
        self.0.send(FromClient::Device(Event::HasCamera(channel_name, version)));
    }

    fn removed(&mut self, channel_name: String) {
        self.0.send(FromClient::Device(Event::CameraGoes(channel_name)));
    }
}

/// The pictures of a camera while it is on.
struct Pictures {
    events: ToHub,
    camera: u32,
    size: (u32, u32),
}

impl CameraSampleSink for Pictures {
    fn on_media_type(&mut self, format: u8, width: u32, height: u32) {
        const H264: u8 = 1;
        if format == H264 {
            info!(width, height, "the client's camera is on");
            self.size = (width, height);
        } else {
            warn!(format, "the client's camera has no H.264, and isn't used");
            self.events.send(FromClient::Device(Event::CameraFails { camera: self.camera }));
        }
    }

    fn on_sample(&mut self, picture: &[u8]) {
        let (width, height) = self.size;
        let picture = Event::Camera { camera: self.camera, width, height, picture: picture.to_vec() };
        self.events.send(FromClient::Device(picture));
    }
}

#[derive(Default)]
pub struct Camera {
    client: Option<(Client, ToHub)>,
    /// The channel of each, and the version of the protocol. The Mac has only one: the last of these.
    cameras: Vec<(String, u8)>,
    used: bool,
    /// The name of the one that is on.
    open: Option<(String, Open)>,
    /// Of the one that was turned on last.
    number: u32,
}

impl Camera {
    pub fn opens(&mut self, client: Client, events: ToHub) {
        self.client = Some((client, events));
    }

    pub fn comes(&mut self, name: String, version: u8, desktop: Option<&Agent>) {
        self.cameras.retain(|(other, _)| *other != name);
        self.cameras.push((name, version));
        if let (1, Some(desktop)) = (self.cameras.len(), desktop) {
            self.desktop_comes(desktop);
        }
        // One that is on stays on, unless the client has closed it.
        if self.open.as_ref().is_none_or(|(_, open)| open.is_over()) {
            self.turn();
        }
    }

    pub fn goes(&mut self, name: &str) {
        self.cameras.retain(|(other, _)| other != name);
        if self.open.as_ref().is_some_and(|(open, _)| open == name) {
            self.turn();
        }
    }

    pub fn fails(&mut self, camera: u32) {
        if let Some((name, _)) = self.open.take_if(|_| self.number == camera) {
            self.cameras.retain(|(other, _)| *other != name);
            self.turn();
        }
    }

    pub fn desktop_comes(&self, desktop: &Agent) {
        if !self.cameras.is_empty() {
            let _ = desktop.send((ToAgent::Watch(Recorder::Camera), Vec::new()));
        }
    }

    pub fn is_used(&mut self, used: bool) {
        if used != self.used {
            info!(used, "an app on the Mac uses the camera");
            self.used = used;
            self.turn();
        }
    }

    pub fn sees(&mut self, camera: u32, (width, height): (u32, u32), picture: Vec<u8>, desktop: Option<&Agent>) {
        // The last pictures of one that is off may still be on their way.
        if let Some(desktop) = desktop.filter(|_| self.open.is_some() && camera == self.number) {
            let _ = desktop.send((ToAgent::Camera { width, height }, picture));
        }
    }

    /// Turns off what is on, and the last camera on if one is wanted.
    fn turn(&mut self) {
        self.open = None;
        let (Some((client, events)), Some((name, version)), true) = (&self.client, self.cameras.last(), self.used) else {
            return;
        };
        self.number += 1;
        let pictures = Pictures { events: events.clone(), camera: self.number, size: (0, 0) };
        let processor = RdCameraDeviceProcessor::new(name.clone(), *version, Some(Box::new(pictures)));
        self.open = Some((name.clone(), Open::new(client, processor)));
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    use super::*;

    /// The channel that the server is asked to open, or None for one to close.
    fn next(server: &mut UnboundedReceiver<ServerEvent>, id: u32) -> Option<Box<dyn ironrdp_dvc::DvcServerProcessor>> {
        match server.try_recv().unwrap() {
            ServerEvent::CreateDynamicChannel(make) => Some(make(id)),
            ServerEvent::CloseDynamicChannel { channel_id, is_current } => {
                assert!(channel_id == id && is_current());
                None
            }
            other => panic!("not expected: {other:?}"),
        }
    }

    #[test]
    fn a_camera_is_on_only_while_an_app_uses_it() {
        let ((client, mut server), (events, _hub)) = (unbounded_channel(), unbounded_channel());
        let (desktop, mut gets) = unbounded_channel();
        let mut camera = Camera::default();
        camera.opens(client, ToHub { client: 1, events });
        camera.desktop_comes(&desktop);
        assert!(gets.try_recv().is_err());
        camera.comes("one".into(), 2, Some(&desktop));
        camera.comes("two".into(), 2, Some(&desktop));
        assert_eq!(gets.try_recv().unwrap().0, ToAgent::Watch(Recorder::Camera));
        assert!(gets.try_recv().is_err() && server.try_recv().is_err());

        camera.is_used(true);
        let two = next(&mut server, 5).unwrap();
        assert_eq!(two.channel_name(), "two");
        camera.sees(1, (640, 480), vec![1], Some(&desktop));
        assert_eq!(gets.try_recv().unwrap(), (ToAgent::Camera { width: 640, height: 480 }, vec![1]));

        camera.is_used(false);
        camera.sees(1, (640, 480), vec![2], Some(&desktop));
        assert!(gets.try_recv().is_err());
        assert!(next(&mut server, 5).is_none());
        drop(two);

        // The other one, if the last can't be used or is unplugged.
        camera.is_used(true);
        let _two = next(&mut server, 6).unwrap();
        camera.fails(2);
        assert_eq!(next(&mut server, 7).unwrap_or_else(|| next(&mut server, 7).unwrap()).channel_name(), "one");
    }
}
