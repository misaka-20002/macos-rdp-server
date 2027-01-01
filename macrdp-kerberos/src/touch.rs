//! The client's touch screen (`--touch`, MS-RDPEI).
//!
//! From macOS 27 each display of the session gets a virtual touch screen (`virtual_hid`), so apps
//! see real fingers. Where macOS doesn't allow that, `Gestures` turns fingers into the mouse: a tap
//! clicks, a held finger right-clicks, one finger drags and two scroll.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ironrdp_server::{
    CsReadyPdu, MouseButton, MouseEvent, RdpeiHandler, RdpeiServer, RdpeiServerFactory,
    ServerEvent, ServerEventSender, TouchContactFlags, TouchEventPdu,
};
use tokio::sync::mpsc;

use crate::input::TouchInput;
use crate::side_thread::{Side, SideThread};
use crate::virtual_hid::{Description, Device};

pub struct Touch(pub TouchInput);

impl ServerEventSender for Touch {
    fn set_sender(&mut self, _sender: mpsc::UnboundedSender<ServerEvent>) {}
}

impl RdpeiServerFactory for Touch {
    fn build_server(&self) -> RdpeiServer {
        RdpeiServer::new(Box::new(handler(self.0.clone())))
    }
}

/// What takes the fingers of one client.
pub fn handler(input: TouchInput) -> impl RdpeiHandler {
    let handler = Handler {
        input,
        screens: BTreeMap::new(),
        fingers: BTreeMap::new(),
        gestures: Gestures::default(),
        native: false,
    };
    Side::new(SideThread::new("touch", 1000), handler)
}

impl RdpeiHandler for Side<Handler> {
    fn cs_ready(&mut self, pdu: CsReadyPdu) {
        self.call(|h| h.cs_ready(pdu));
    }

    fn touch(&mut self, pdu: TouchEventPdu) {
        crate::time_limits::note_input();
        self.call(|h| h.touch(pdu));
    }

    fn close(&mut self) {
        self.call(Handler::close);
    }
}

/// Where a display is on the client's desktop, in its pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Area {
    /// `(x, y)` across the display, from 0 to 65535. A point off it goes to its nearest edge.
    fn across(&self, x: i32, y: i32) -> (u16, u16) {
        let part = |p: i32, start: f64, length: f64| {
            (((f64::from(p) - start) / length.max(1.0)).clamp(0.0, 1.0) * 65535.0).round() as u16
        };
        (part(x, self.x, self.width), part(y, self.y, self.height))
    }
}

/// How many fingers a virtual touch screen has room for.
const FINGERS: usize = 5;
/// The report ID, 6 bytes for each finger, and how many there are.
const REPORT: usize = 1 + 6 * FINGERS + 1;

/// A finger on a display, which it stays on until it lifts.
struct Finger {
    display: u32,
    area: Area,
    slot: u8,
    at: (u16, u16),
}

struct Handler {
    input: TouchInput,
    screens: BTreeMap<u32, Device>,
    /// By the client's contact ID.
    fingers: BTreeMap<u8, Finger>,
    gestures: Gestures,
    /// Whether macOS takes virtual touch screens. Known once the client is ready.
    native: bool,
}

impl RdpeiHandler for Handler {
    fn cs_ready(&mut self, pdu: CsReadyPdu) {
        // Now, not at the first touch: macOS drops reports until it has set the screen up.
        self.native = crate::input::has_direct_touch()
            && self.input.displays().into_iter().all(|d| self.plug_in(d));
        tracing::info!(
            native = self.native,
            fingers = pdu.max_touch_contacts,
            "touch: the client has a touch screen"
        );
    }

    fn touch(&mut self, pdu: TouchEventPdu) {
        // Fingers count from the main monitor's corner, the mouse from the desktop's.
        let (left, top) = self.input.main_corner();
        for mut frame in pdu.frames {
            tracing::trace!(?frame, "touch");
            for c in &mut frame.contacts {
                c.x = c.x.saturating_add(left);
                c.y = c.y.saturating_add(top);
            }
            if self.native {
                self.native_frame(&frame.contacts);
                continue;
            }
            let points: Vec<Point> = frame
                .contacts
                .iter()
                .map(|c| Point {
                    id: c.contact_id,
                    x: c.x,
                    y: c.y,
                    down: is_down(c.contact_flags),
                    canceled: c.contact_flags.contains(TouchContactFlags::CANCELED),
                })
                .collect();
            for event in self.gestures.frame(&points, Instant::now()) {
                self.input.mouse(event);
            }
        }
    }

    fn close(&mut self) {
        self.lift_all();
    }
}

impl Drop for Handler {
    fn drop(&mut self) {
        self.lift_all();
    }
}

fn is_down(flags: TouchContactFlags) -> bool {
    flags.contains(TouchContactFlags::INCONTACT)
}

impl Handler {
    fn plug_in(&mut self, display: u32) -> bool {
        if self.screens.contains_key(&display) {
            return true;
        }
        let Some(uuid) = self.input.display_uuid(display) else {
            tracing::debug!("touch: the display has no UUID");
            return false;
        };
        let description = Description {
            name: "Remote client's touch screen",
            product: 0x0002,
            report_descriptor: &descriptor(),
            usage: (0x0D, 0x04),
            display_uuid: Some(&uuid),
        };
        let Some(device) = Device::new(&description, |_| {}, drop) else {
            tracing::warn!(
                "touch: macOS refused a virtual touch screen, so fingers act as the mouse. The app \
                 needs the com.apple.developer.hid.virtual.device entitlement and Accessibility"
            );
            return false;
        };
        self.screens.insert(display, device);
        true
    }

    fn native_frame(&mut self, contacts: &[ironrdp_server::TouchContact]) {
        // The displays that something changed on, and the fingers that lifted.
        let mut changed: Vec<u32> = Vec::new();
        let mut lifted: Vec<u8> = Vec::new();
        for c in contacts {
            if !is_down(c.contact_flags) {
                if let Some(f) = self.fingers.get(&c.contact_id) {
                    changed.push(f.display);
                    lifted.push(c.contact_id);
                }
                continue;
            }
            if let Some(f) = self.fingers.get_mut(&c.contact_id) {
                f.at = f.area.across(c.x, c.y);
                changed.push(f.display);
                continue;
            }
            let Some((display, area)) = self.input.touch_area(c.x, c.y) else {
                continue;
            };
            let Some(slot) = free_slot(&self.fingers, display) else {
                continue;
            };
            // The displays may have changed since the client was ready.
            if self.plug_in(display) {
                let at = area.across(c.x, c.y);
                let finger = Finger {
                    display,
                    area,
                    slot,
                    at,
                };
                self.fingers.insert(c.contact_id, finger);
                changed.push(display);
            }
        }
        changed.sort_unstable();
        changed.dedup();
        for display in changed {
            self.send(display, &lifted);
        }
        for id in lifted {
            self.fingers.remove(&id);
        }
    }

    fn send(&self, display: u32, lifted: &[u8]) {
        let fingers = self
            .fingers
            .iter()
            .filter(|(_, f)| f.display == display)
            .map(|(id, f)| (f.slot, f.at, !lifted.contains(id)));
        if let Some(screen) = self.screens.get(&display) {
            screen.send(&report(fingers));
        }
    }

    fn lift_all(&mut self) {
        let lifted: Vec<u8> = self.fingers.keys().copied().collect();
        for display in self.screens.keys() {
            if self.fingers.values().any(|f| f.display == *display) {
                self.send(*display, &lifted);
            }
        }
        self.fingers.clear();
        if let Some(event) = self.gestures.release() {
            self.input.mouse(event);
        }
    }
}

fn free_slot(fingers: &BTreeMap<u8, Finger>, display: u32) -> Option<u8> {
    (0..FINGERS as u8).find(|slot| {
        !fingers
            .values()
            .any(|f| f.display == display && f.slot == *slot)
    })
}

/// Fingers as (slot, position, on the screen). One that lifts is reported once more.
fn report(fingers: impl Iterator<Item = (u8, (u16, u16), bool)>) -> [u8; REPORT] {
    let mut report = [0; REPORT];
    report[0] = 1;
    for (slot, (x, y), down) in fingers.take(FINGERS) {
        let start = 1 + 6 * usize::from(report[REPORT - 1]);
        report[start] = if down { 0b11 } else { 0 };
        report[start + 1] = slot;
        report[start + 2..start + 4].copy_from_slice(&x.to_le_bytes());
        report[start + 4..start + 6].copy_from_slice(&y.to_le_bytes());
        report[REPORT - 1] += 1;
    }
    report
}

/// A touch screen whose reports are `REPORT` long.
fn descriptor() -> Vec<u8> {
    let mut d = vec![0x05, 0x0D, 0x09, 0x04, 0xA1, 0x01, 0x85, 0x01]; // touch screen, report 1
    for _ in 0..FINGERS {
        d.extend_from_slice(&[
            0x05, 0x0D, 0x09, 0x22, 0xA1, 0x02, // digitizer: finger
            0x09, 0x42, 0x09, 0x32, 0x15, 0x00, 0x25, 0x01, // touching, in range
            0x75, 0x01, 0x95, 0x02, 0x81, 0x02, 0x95, 0x06, 0x81, 0x03, // a bit each, 6 spare
            0x09, 0x51, 0x25, 0x1F, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02, // contact identifier
            0x05, 0x01, 0x27, 0xFF, 0xFF, 0x00, 0x00, // position, to 65535
            0x35, 0x00, 0x46, 0xB8, 0x0B, 0x55, 0x0E, 0x65, 0x11, // on 30 cm
            0x75, 0x10, 0x09, 0x30, 0x81, 0x02, // x
            0x46, 0xD0, 0x07, 0x09, 0x31, 0x81, 0x02, // y, on 20 cm
            0x45, 0x00, 0x55, 0x00, 0x65, 0x00, 0xC0,
        ]);
    }
    d.extend_from_slice(&[
        0x05, 0x0D, 0x09, 0x54, 0x25, 0x05, 0x75, 0x08, 0x95, 0x01, 0x81, 0x02, // how many
        0xC0,
    ]);
    d
}

// ---------------------------------------------------------------------------
// Without virtual touch screens: fingers as the mouse
// ---------------------------------------------------------------------------

/// How far a finger may wander and still tap, in the client's pixels.
const SLOP: i32 = 12;
const HOLD: Duration = Duration::from_millis(500);
/// Wheel units for each pixel that two fingers move: a notch is 120.
const WHEEL_PER_PIXEL: i32 = 3;

#[derive(Clone, Copy, Debug)]
struct Point {
    id: u8,
    x: i32,
    y: i32,
    down: bool,
    canceled: bool,
}

#[derive(Debug, Default)]
enum Gesture {
    #[default]
    None,
    /// One finger that hasn't moved yet.
    Press {
        id: u8,
        start: (i32, i32),
        since: Instant,
    },
    Drag {
        id: u8,
        last: (i32, i32),
    },
    /// Two fingers; where the middle between them was.
    Scroll {
        middle: (i32, i32),
    },
    /// Over, until every finger has lifted.
    Done,
}

#[derive(Debug, Default)]
struct Gestures {
    fingers: BTreeMap<u8, (i32, i32)>,
    gesture: Gesture,
}

fn on_desktop((x, y): (i32, i32)) -> (u16, u16) {
    let clamp = |p: i32| p.clamp(0, i32::from(u16::MAX)) as u16;
    (clamp(x), clamp(y))
}

fn button(at: (i32, i32), button: MouseButton, pressed: bool) -> MouseEvent {
    let (x, y) = on_desktop(at);
    MouseEvent::Button {
        x,
        y,
        button,
        pressed,
    }
}

fn move_to(at: (i32, i32)) -> MouseEvent {
    let (x, y) = on_desktop(at);
    MouseEvent::Move { x, y }
}

impl Gestures {
    fn frame(&mut self, points: &[Point], now: Instant) -> Vec<MouseEvent> {
        let mut events = Vec::new();
        for p in points {
            if p.down {
                self.fingers.insert(p.id, (p.x, p.y));
            } else if self.fingers.remove(&p.id).is_some() {
                self.lifted(p, now, &mut events);
            }
        }
        self.gesture = match std::mem::take(&mut self.gesture) {
            _ if self.fingers.is_empty() => Gesture::None,
            Gesture::None => match (self.fingers.len(), self.fingers.first_key_value()) {
                (1, Some((&id, &start))) => {
                    events.push(move_to(start));
                    Gesture::Press {
                        id,
                        start,
                        since: now,
                    }
                }
                (2, _) => self.scroll(&mut events),
                _ => Gesture::Done,
            },
            Gesture::Press { .. } if self.fingers.len() == 2 => self.scroll(&mut events),
            Gesture::Press { .. } if self.fingers.len() > 2 => Gesture::Done,
            Gesture::Press { id, start, since } => match self.fingers.get(&id) {
                Some(&at) if (at.0 - start.0).abs().max((at.1 - start.1).abs()) > SLOP => {
                    events.push(button(start, MouseButton::Left, true));
                    events.push(move_to(at));
                    Gesture::Drag { id, last: at }
                }
                Some(_) => Gesture::Press { id, start, since },
                None => Gesture::Done,
            },
            Gesture::Drag { id, last } => match self.fingers.get(&id) {
                Some(&at) => {
                    if at != last {
                        events.push(move_to(at));
                    }
                    Gesture::Drag { id, last: at }
                }
                None => Gesture::Done,
            },
            Gesture::Scroll { middle } if self.fingers.len() == 2 => {
                let now = self.middle();
                let wheel = |to: i32, from: i32| {
                    ((to - from) * WHEEL_PER_PIXEL).clamp(-i32::from(i16::MAX), i32::from(i16::MAX))
                        as i16
                };
                let (h, v) = (wheel(now.0, middle.0), wheel(now.1, middle.1));
                // The content follows the fingers.
                if v != 0 {
                    events.push(MouseEvent::VerticalScroll { value: v });
                }
                if h != 0 {
                    events.push(MouseEvent::HorizontalScroll { value: -h });
                }
                Gesture::Scroll { middle: now }
            }
            Gesture::Scroll { .. } | Gesture::Done => Gesture::Done,
        };
        events
    }

    fn lifted(&mut self, p: &Point, now: Instant, events: &mut Vec<MouseEvent>) {
        match self.gesture {
            Gesture::Press { id, start, since } if id == p.id => {
                if !p.canceled && self.fingers.is_empty() {
                    let which = if now.duration_since(since) >= HOLD {
                        MouseButton::Right
                    } else {
                        MouseButton::Left
                    };
                    events.push(button(start, which, true));
                    events.push(button(start, which, false));
                }
                self.gesture = Gesture::Done;
            }
            Gesture::Drag { id, last } if id == p.id => {
                events.push(button(last, MouseButton::Left, false));
                self.gesture = Gesture::Done;
            }
            _ => {}
        }
    }

    fn scroll(&self, events: &mut Vec<MouseEvent>) -> Gesture {
        let middle = self.middle();
        // Scrolling goes to what is under the pointer.
        events.push(move_to(middle));
        Gesture::Scroll { middle }
    }

    fn middle(&self) -> (i32, i32) {
        let n = self.fingers.len().max(1) as i32;
        let sum = self
            .fingers
            .values()
            .fold((0, 0), |s, f| (s.0 + f.0, s.1 + f.1));
        (sum.0 / n, sum.1 / n)
    }

    /// The connection ended: let go of a drag.
    fn release(&mut self) -> Option<MouseEvent> {
        self.fingers.clear();
        match std::mem::take(&mut self.gesture) {
            Gesture::Drag { last, .. } => Some(button(last, MouseButton::Left, false)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(id: u8, x: i32, y: i32) -> Point {
        Point {
            id,
            x,
            y,
            down: true,
            canceled: false,
        }
    }

    fn up(id: u8) -> Point {
        Point {
            down: false,
            ..at(id, 0, 0)
        }
    }

    /// The events of frames that are 10 ms apart, in short.
    fn play(frames: &[&[Point]]) -> Vec<String> {
        play_every(Duration::from_millis(10), frames)
    }

    fn play_every(step: Duration, frames: &[&[Point]]) -> Vec<String> {
        let mut gestures = Gestures::default();
        let mut now = Instant::now();
        let mut out = Vec::new();
        for frame in frames {
            for event in gestures.frame(frame, now) {
                out.push(match event {
                    MouseEvent::Move { x, y } => format!("move {x},{y}"),
                    MouseEvent::Button {
                        x,
                        y,
                        button,
                        pressed,
                    } => format!("{button:?} {} {x},{y}", if pressed { "down" } else { "up" }),
                    MouseEvent::VerticalScroll { value } => format!("wheel {value}"),
                    MouseEvent::HorizontalScroll { value } => format!("sideways {value}"),
                    _ => "other".to_owned(),
                });
            }
            now += step;
        }
        out
    }

    #[test]
    fn a_tap_clicks_and_a_held_finger_right_clicks() {
        let tap: &[&[Point]] = &[&[at(0, 50, 60)], &[at(0, 53, 60)], &[up(0)]];
        assert_eq!(
            play(tap),
            ["move 50,60", "Left down 50,60", "Left up 50,60"]
        );
        assert_eq!(
            play_every(HOLD, tap),
            ["move 50,60", "Right down 50,60", "Right up 50,60"]
        );
    }

    #[test]
    fn a_canceled_finger_does_not_click() {
        let canceled = Point {
            canceled: true,
            ..up(0)
        };
        assert_eq!(play(&[&[at(0, 5, 6)], &[canceled]]), ["move 5,6"]);
    }

    #[test]
    fn one_finger_drags_from_where_it_went_down() {
        assert_eq!(
            play(&[
                &[at(0, 10, 10)],
                &[at(0, 40, 10)],
                &[at(0, 60, 10)],
                &[up(0)]
            ]),
            [
                "move 10,10",
                "Left down 10,10",
                "move 40,10",
                "move 60,10",
                "Left up 60,10"
            ]
        );
    }

    #[test]
    fn two_fingers_scroll_and_never_click() {
        assert_eq!(
            play(&[
                &[at(0, 100, 100)],
                &[at(0, 100, 100), at(1, 200, 100)],
                &[at(0, 100, 120), at(1, 200, 120)],
                &[at(0, 110, 120), at(1, 210, 120)],
                &[up(0)],
                &[at(1, 300, 300)],
                &[up(1)],
            ]),
            ["move 100,100", "move 150,100", "wheel 60", "sideways -30"]
        );
    }

    #[test]
    fn three_fingers_do_nothing_even_when_two_land_at_once() {
        assert_eq!(
            play(&[
                &[at(0, 100, 100)],
                &[at(0, 100, 100), at(1, 200, 100), at(2, 300, 100)],
                &[at(0, 150, 100), at(1, 250, 100), at(2, 350, 100)],
                &[up(1), up(2)],
                &[at(0, 200, 100)],
                &[up(0)],
            ]),
            ["move 100,100"]
        );
    }

    #[test]
    fn a_dropped_connection_ends_a_drag() {
        let mut gestures = Gestures::default();
        let now = Instant::now();
        gestures.frame(&[at(0, 0, 0)], now);
        assert!(gestures.release().is_none());
        gestures.frame(&[at(0, 0, 0)], now);
        gestures.frame(&[at(0, 50, 0)], now);
        assert!(matches!(
            gestures.release(),
            Some(MouseEvent::Button {
                x: 50,
                pressed: false,
                ..
            })
        ));
    }

    #[test]
    fn a_report_lists_every_finger() {
        let r = report([(0, (1, 2), true), (3, (0x1234, 0xFFFF), false)].into_iter());
        assert_eq!(r[..7], [1, 0b11, 0, 1, 0, 2, 0]);
        assert_eq!(r[7..13], [0, 3, 0x34, 0x12, 0xFF, 0xFF]);
        assert_eq!(r[REPORT - 1], 2);
    }

    #[test]
    fn the_descriptor_describes_the_report() {
        // Adds up report size times count over the input items.
        let d = descriptor();
        let (mut i, mut bits, mut size, mut count) = (0, 0, 0, 0);
        while i < d.len() {
            let length = [0, 1, 2, 4][usize::from(d[i] & 3)];
            let value = d.get(i + 1).copied().map_or(0, usize::from);
            match d[i] & 0xFC {
                0x74 => size = value,
                0x94 => count = value,
                0x80 => bits += size * count,
                _ => {}
            }
            i += 1 + length;
        }
        assert_eq!(bits, (REPORT - 1) * 8);
    }

    #[test]
    fn a_point_goes_across_its_display() {
        let area = Area {
            x: 1920.0,
            y: 0.0,
            width: 1000.0,
            height: 500.0,
        };
        assert_eq!(area.across(1920, 0), (0, 0));
        assert_eq!(area.across(2920, 250), (65535, 32768));
        assert_eq!(area.across(0, 9999), (0, 65535));
    }
}
