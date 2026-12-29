//! The client's keyboard and mouse, as events of this Mac. The trial's own, simpler than `input.rs` of macrdp: no
//! shortcuts are changed.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use core_graphics::display::CGDisplay;
use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField, ScrollEventUnit,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;
use link::{Button, ToAgent};
use tracing::warn;

use crate::scancodes::scancode_to_cgkeycode;

const TAP: CGEventTapLocation = CGEventTapLocation::HID;
const DOUBLE_CLICK: Duration = Duration::from_millis(500);

pub struct Input {
    source: Option<CGEventSource>,
    /// Of the pictures.
    size: (u16, u16),
    keys: BTreeSet<u16>,
    buttons: Vec<Button>,
    at: CGPoint,
    /// The last press, and how many came one after the other.
    clicked: Option<(Instant, CGPoint, Button)>,
    clicks: i64,
}

/// The flag of a modifier key.
fn modifier(key: u16) -> Option<CGEventFlags> {
    Some(match key {
        0x38 | 0x3C => CGEventFlags::CGEventFlagShift,
        0x3B | 0x3E => CGEventFlags::CGEventFlagControl,
        0x3A | 0x3D => CGEventFlags::CGEventFlagAlternate,
        0x37 | 0x36 => CGEventFlags::CGEventFlagCommand,
        _ => return None,
    })
}

/// Where a pixel of a picture is on a display of these bounds, which fills the picture except for bars.
fn on_display((x, y): (u16, u16), (width, height): (u16, u16), (left, top, w, h): (f64, f64, f64, f64)) -> CGPoint {
    let (width, height) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let scale = (width / w).min(height / h);
    let place = |at: u16, whole: f64, part: f64| {
        ((f64::from(at) - (whole - part * scale) / 2.0) / scale).clamp(0.0, part - 1.0)
    };
    CGPoint::new(left + place(x, width, w), top + place(y, height, h))
}

impl Input {
    pub fn new() -> Self {
        Self {
            source: CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok(),
            size: (1, 1),
            keys: BTreeSet::new(),
            buttons: Vec::new(),
            at: CGPoint::new(0.0, 0.0),
            clicked: None,
            clicks: 0,
        }
    }

    pub fn set_size(&mut self, size: (u16, u16)) {
        self.size = size;
    }

    pub fn post(&mut self, message: &ToAgent) {
        match *message {
            ToAgent::Key { code, extended, down } => match scancode_to_cgkeycode(code, extended) {
                Some(key) => self.key(key, down),
                None => warn!("a key that Macs don't have"),
            },
            ToAgent::Unicode { unit, down } => {
                if let Some(event) = self.source.clone().and_then(|source| CGEvent::new_keyboard_event(source, 0, down).ok()) {
                    event.set_string_from_utf16_unchecked(&[unit]);
                    event.post(TAP);
                }
            }
            ToAgent::Move { x, y } => {
                self.go((x, y));
                let (kind, button) = match self.buttons.last() {
                    None => (CGEventType::MouseMoved, CGMouseButton::Left),
                    Some(Button::Left) => (CGEventType::LeftMouseDragged, CGMouseButton::Left),
                    Some(Button::Right) => (CGEventType::RightMouseDragged, CGMouseButton::Right),
                    Some(Button::Middle) => (CGEventType::OtherMouseDragged, CGMouseButton::Center),
                };
                self.mouse(kind, button);
            }
            ToAgent::Click { x, y, button, down } => {
                self.go((x, y));
                self.click(button, down);
            }
            ToAgent::Wheel { x, y } => {
                let lines = |value: i16| {
                    let lines = i32::from(value) * 3 / 120;
                    if lines == 0 { i32::from(value.signum()) } else { lines }
                };
                let event = self
                    .source
                    .clone()
                    .and_then(|source| CGEvent::new_scroll_event(source, ScrollEventUnit::LINE, 2, lines(y), -lines(x), 0).ok());
                if let Some(event) = event {
                    event.post(TAP);
                }
            }
            _ => {}
        }
    }

    fn flags(&self) -> CGEventFlags {
        self.keys.iter().filter_map(|key| modifier(*key)).fold(CGEventFlags::CGEventFlagNull, |all, flag| all | flag)
    }

    fn key(&mut self, key: u16, down: bool) {
        if down {
            self.keys.insert(key);
        } else {
            self.keys.remove(&key);
        }
        let Some(event) = self.source.clone().and_then(|source| CGEvent::new_keyboard_event(source, key, down).ok()) else {
            return;
        };
        event.set_flags(self.flags());
        if modifier(key).is_some() {
            event.set_type(CGEventType::FlagsChanged);
        }
        event.post(TAP);
    }

    fn go(&mut self, at: (u16, u16)) {
        let bounds = CGDisplay::main().bounds();
        let bounds = (bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height);
        self.at = on_display(at, self.size, bounds);
    }

    fn click(&mut self, button: Button, down: bool) {
        self.buttons.retain(|held| *held != button);
        if down {
            self.buttons.push(button);
            let again = self.clicked.is_some_and(|(when, at, last)| {
                last == button
                    && when.elapsed() < DOUBLE_CLICK
                    && (at.x - self.at.x).abs() < 4.0
                    && (at.y - self.at.y).abs() < 4.0
            });
            self.clicks = if again { self.clicks + 1 } else { 1 };
            self.clicked = Some((Instant::now(), self.at, button));
        }
        let (kind, button) = match (button, down) {
            (Button::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left),
            (Button::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left),
            (Button::Right, true) => (CGEventType::RightMouseDown, CGMouseButton::Right),
            (Button::Right, false) => (CGEventType::RightMouseUp, CGMouseButton::Right),
            (Button::Middle, true) => (CGEventType::OtherMouseDown, CGMouseButton::Center),
            (Button::Middle, false) => (CGEventType::OtherMouseUp, CGMouseButton::Center),
        };
        self.mouse(kind, button);
    }

    fn mouse(&self, kind: CGEventType, button: CGMouseButton) {
        let event = self.source.clone().and_then(|source| CGEvent::new_mouse_event(source, kind, self.at, button).ok());
        let Some(event) = event else { return };
        event.set_flags(self.flags());
        if !matches!(kind, CGEventType::MouseMoved) {
            event.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, self.clicks.max(1));
        }
        event.post(TAP);
    }

    /// Lets go of everything that is held.
    pub fn release_all(&mut self) {
        for key in self.keys.clone() {
            self.key(key, false);
        }
        for button in self.buttons.clone() {
            self.click(button, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_lands_where_the_picture_shows_it() {
        let bounds = (0.0, 0.0, 1920.0, 1080.0);
        let at = |point: (u16, u16), size| {
            let point = on_display(point, size, bounds);
            (point.x.round(), point.y.round())
        };
        assert_eq!(at((1920, 1080), (3840, 2160)), (960.0, 540.0));
        // Bars above and below.
        assert_eq!(at((960, 600), (1920, 1200)), (960.0, 540.0));
        assert_eq!(at((0, 60), (1920, 1200)), (0.0, 0.0));
        assert_eq!(at((0, 0), (1920, 1200)), (0.0, 0.0));
    }
}
