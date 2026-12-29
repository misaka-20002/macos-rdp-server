//! The client's touch screen (MS-RDPEI).

use ironrdp_server::{
    CsReadyPdu, RdpeiHandler, RdpeiServer, RdpeiServerFactory, ServerEvent, ServerEventSender, TouchContactFlags,
    TouchEventPdu,
};
use link::Finger;
use tokio::sync::mpsc::UnboundedSender;

use crate::hub::FromClient;
use crate::ToHub;

pub struct Factory(pub ToHub);

impl ServerEventSender for Factory {
    fn set_sender(&mut self, _sender: UnboundedSender<ServerEvent>) {}
}

impl RdpeiServerFactory for Factory {
    fn build_server(&self) -> RdpeiServer {
        RdpeiServer::new(Box::new(Handler(self.0.clone())))
    }
}

struct Handler(ToHub);

impl RdpeiHandler for Handler {
    fn cs_ready(&mut self, pdu: CsReadyPdu) {
        self.0.send(FromClient::TouchScreen { fingers: pdu.max_touch_contacts });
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
            self.0.send(FromClient::Touch(fingers.collect()));
        }
    }
}
