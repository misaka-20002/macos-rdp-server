//! The client's keyboard, mouse and touch screen on this desktop. The work is done by the code of macrdp; this
//! translates for it.

use std::sync::atomic::Ordering;
use std::sync::PoisonError;

use anyhow::Result;
use ironrdp_pdu::input::fast_path::SynchronizeFlags;
use ironrdp_server::{
    CsReadyFlags, CsReadyPdu, KeyboardEvent, MouseButton, MouseEvent, RdpInputProtocolVersion, RdpServerInputHandler as _,
    RdpeiHandler, TouchContact, TouchContactDataFlags, TouchContactFields, TouchContactFlags, TouchEventPdu, TouchFrame,
};
use link::{Button, Finger, Keyboard, ToAgent};

use crate::capture::SharedDesktopSize;
use crate::for_macrdp::multi_monitor::ActiveMonitors;
use crate::input::{self, InputRelease, MacInputHandler, SharedKeyboardLayout};
use crate::monitor_layout::Layout;
use crate::touch;

pub struct Client {
    size: SharedDesktopSize,
    /// Empty with one monitor.
    monitors: ActiveMonitors,
    keyboard: SharedKeyboardLayout,
    input: MacInputHandler,
    release: InputRelease,
    /// The client's touch screen, and the displays that it is for.
    touch: Option<(Vec<u32>, Box<dyn RdpeiHandler>)>,
}

fn button(button: Button) -> MouseButton {
    match button {
        Button::Left => MouseButton::Left,
        Button::Right => MouseButton::Right,
        Button::Middle => MouseButton::Middle,
        Button::Back => MouseButton::X1,
        Button::Forward => MouseButton::X2,
    }
}

fn contact(finger: &Finger) -> TouchContact {
    let contact_flags = if finger.down {
        TouchContactFlags::INCONTACT
    } else if finger.canceled {
        TouchContactFlags::UP | TouchContactFlags::CANCELED
    } else {
        TouchContactFlags::UP
    };
    TouchContact {
        contact_id: finger.id,
        fields_present: TouchContactDataFlags::empty(),
        x: finger.x,
        y: finger.y,
        contact_flags,
        fields: TouchContactFields::default(),
    }
}

impl Client {
    /// `options` are those of macrdp with the same names.
    pub fn new(options: &[String]) -> Result<Self> {
        let on = |name: &str| options.iter().any(|option| option == name);
        input::set_map_ctrl_to_cmd(on("--map-ctrl-to-cmd"));
        input::set_windows_shortcuts(on("--windows-shortcuts"));
        input::set_unminimize_on_switch(on("--unminimize-on-switch"));
        input::set_alt_tab_switch(on("--alt-tab-switch"));
        input::set_alt_backtick_switch(on("--alt-backtick-switch"));
        input::set_alt_space_spotlight(on("--alt-space-spotlight"));
        input::set_alt_q_quit(on("--alt-q-quit"));
        input::set_reverse_scroll(on("--reverse-scroll"));
        input::init_focus_observer();
        input::bound_ax_calls();
        let size = SharedDesktopSize::new(1, 1);
        let keyboard = SharedKeyboardLayout::default();
        let input = MacInputHandler::new(size.clone(), None, None, None, Some(keyboard.clone()))?;
        let monitors = ActiveMonitors::default();
        let input = input.with_active_monitors(monitors.clone());
        Ok(Self { size, monitors, keyboard, release: input.release_handle(), input, touch: None })
    }

    /// The desktop is shown to a client: these displays, one for each of its monitors. If there is only one, it is the
    /// main one, and `size` is that of its pictures.
    pub fn start(&mut self, layout: &Layout, displays: &[u32], size: (u16, u16), keyboard: Keyboard, fingers: u16) {
        self.size.set(size);
        *self.monitors.lock().unwrap_or_else(PoisonError::into_inner) =
            (displays.len() > 1).then(|| (layout.clone(), displays.to_vec()));
        self.keyboard.klid.store(keyboard.layout, Ordering::Relaxed);
        self.keyboard.mac_client.store(keyboard.mac, Ordering::Relaxed);
        input::modifier_reset_handle().store(true, Ordering::Relaxed);
        // It stays plugged in as long as it can: macOS needs a moment for a new one.
        if fingers > 0 && self.touch.as_ref().is_none_or(|(on, _)| on != displays) {
            self.touch = None;
            let mut touch = touch::handler(self.input.touch_input());
            touch.cs_ready(CsReadyPdu::new(CsReadyFlags::empty(), RdpInputProtocolVersion::V100, fingers));
            self.touch = Some((displays.to_vec(), Box::new(touch)));
        }
    }

    /// Lets go of everything that is held.
    pub fn stop(&mut self) {
        if let Some((_, touch)) = &mut self.touch {
            touch.close();
        }
        self.release.release_all("the desktop isn't shown any more");
    }

    /// The client is gone, and its touch screen with it.
    pub fn left(&mut self) {
        self.touch = None;
    }

    pub fn post(&mut self, message: &ToAgent) {
        match *message {
            ToAgent::Key { code, extended, down } => self.input.keyboard(if down {
                KeyboardEvent::Pressed { code, extended }
            } else {
                KeyboardEvent::Released { code, extended }
            }),
            ToAgent::Unicode { unit, down } => self.input.keyboard(if down {
                KeyboardEvent::UnicodePressed(unit)
            } else {
                KeyboardEvent::UnicodeReleased(unit)
            }),
            ToAgent::Locks { flags } => {
                self.input.keyboard(KeyboardEvent::Synchronize(SynchronizeFlags::from_bits_truncate(flags)));
            }
            ToAgent::Move { x, y } => self.input.mouse(MouseEvent::Move { x, y }),
            ToAgent::Click { x, y, button: which, down } => {
                self.input.mouse(MouseEvent::Button { x, y, button: button(which), pressed: down });
            }
            ToAgent::Nudge { x, y, button: None } => self.input.mouse(MouseEvent::RelMove { x, y }),
            ToAgent::Nudge { x, y, button: Some((which, pressed)) } => {
                self.input.mouse(MouseEvent::ButtonRel { x, y, button: button(which), pressed });
            }
            ToAgent::Wheel { x, y } => {
                if y != 0 {
                    self.input.mouse(MouseEvent::VerticalScroll { value: y });
                }
                if x != 0 {
                    self.input.mouse(MouseEvent::HorizontalScroll { value: x });
                }
            }
            ToAgent::Fingers(ref fingers) => {
                if let Some((_, touch)) = &mut self.touch {
                    let frame = TouchFrame::new(0, fingers.iter().map(contact).collect());
                    touch.touch(TouchEventPdu::new(0, vec![frame]));
                }
            }
            ToAgent::Show { .. } | ToAgent::Hide | ToAgent::Seen { .. } | ToAgent::Bitrate { .. } | ToAgent::Sound | ToAgent::Clipboard(_) | ToAgent::Microphone { .. } | ToAgent::Camera { .. } | ToAgent::Drives | ToAgent::Printers | ToAgent::Worked { .. } | ToAgent::Authenticator | ToAgent::Authenticated { .. } => {}
        }
    }
}
