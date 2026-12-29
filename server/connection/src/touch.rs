//! The client's touch screen (MS-RDPEI).

use ironrdp_server::{
    CsReadyPdu, RdpeiHandler, RdpeiServer, RdpeiServerFactory, ServerEvent, ServerEventSender, TouchContactFlags,
    TouchEventPdu,
};
use link::Finger;
use tokio::sync::mpsc::UnboundedSender;

use crate::Event;

pub struct Factory(pub UnboundedSender<Event>);

impl ServerEventSender for Factory {
    fn set_sender(&mut self, _sender: UnboundedSender<ServerEvent>) {}
}

impl RdpeiServerFactory for Factory {
    fn build_server(&self) -> RdpeiServer {
        RdpeiServer::new(Box::new(Handler(self.0.clone())))
    }
}

struct Handler(UnboundedSender<Event>);

impl RdpeiHandler for Handler {
    fn cs_ready(&mut self, pdu: CsReadyPdu) {
        let _ = self.0.send(Event::TouchScreen { fingers: pdu.max_touch_contacts });
    }

    fn touch(&mut self, pdu: TouchEventPdu) {
        for frame in pdu.frames {
            let fingers = frame.contacts.iter().map(|contact| Finger {
                id: contact.contact_id,
                x: contact.x,
                y: contact.y,
                down: contact.contact_flags.contains(TouchContactFlags::INCONTACT),
                canceled: contact.contact_flags.contains(TouchContactFlags::CANCELED),
            });
            let _ = self.0.send(Event::Touch(fingers.collect()));
        }
    }
}
