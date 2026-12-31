//! The client's monitors: one as large as its window, or several if it uses all of its monitors.

use ironrdp_displaycontrol::pdu::MonitorLayoutEntry;
use ironrdp_pdu::gcc::{Monitor, MonitorFlags};

use crate::monitor_layout::Layout;
use crate::LARGEST;

fn monitor((left, top): (i32, i32), (width, height): (i32, i32)) -> Monitor {
    // The main one is at the origin.
    let flags = if (left, top) == (0, 0) { MonitorFlags::PRIMARY } else { MonitorFlags::empty() };
    Monitor { left, top, right: left + width - 1, bottom: top + height - 1, flags }
}

pub fn one((width, height): (u16, u16)) -> Layout {
    let monitor = monitor((0, 0), (width.max(1).into(), height.max(1).into()));
    Layout::from_client(&[monitor]).expect("one monitor always has a layout")
}

/// The size that a client gives after its monitors. If it uses several, that isn't the size around them: mstsc gives the
/// main one's.
pub fn starts_with(window: &mut Layout, size: (u16, u16)) {
    if window.monitors().len() == 1 {
        *window = one(size).with_scales(window.scales().to_vec());
    }
}

/// In percent. Others than these aren't valid.
pub fn scale(percent: Option<u32>) -> Option<u16> {
    percent.and_then(|percent| u16::try_from(percent).ok()).filter(|percent| (100..=500).contains(percent))
}

/// What a client changes to while it is connected. If its monitors can't be used, only the main one is.
pub fn asked_for(entries: &[MonitorLayoutEntry]) -> Option<Layout> {
    // MS-RDPEDISP: one counts only together with a valid one for the device.
    let scale = |entry: &MonitorLayoutEntry| scale(entry.device_scale_factor().and(entry.desktop_scale_factor()));
    if let Some(layout) = several(entries) {
        return Some(layout.with_scales(entries.iter().map(scale)));
    }
    {
        let entry = entries.iter().find(|entry| entry.is_primary()).or(entries.first())?;
        let (width, height) = entry.dimensions();
        // H.264 takes even sizes only.
        let part = |pixels: u32, most: u16| u16::try_from(pixels).unwrap_or(most).clamp(200, most) & !1;
        Some(one((part(width, LARGEST.width), part(height, LARGEST.height))).with_scales([scale(entry)]))
    }
}

fn several(entries: &[MonitorLayoutEntry]) -> Option<Layout> {
    let monitors: Option<Vec<_>> = entries
        .iter()
        .map(|entry| {
            // Nothing larger is taken, and the edges are calculated from it.
            let side = |pixels: u32| u16::try_from(pixels).ok().map(i32::from);
            let place = |at: i32| (-0xFFFF..=0xFFFF).contains(&at).then_some(at);
            let (left, top) = if entry.is_primary() { (0, 0) } else { entry.position()? };
            let (width, height) = entry.dimensions();
            Some(monitor((place(left)?, place(top)?), (side(width)?, side(height)?)))
        })
        .collect();
    Layout::from_mid_session(&monitors?, (LARGEST.width, LARGEST.height))
}

/// As an agent is told of them.
pub fn for_agent(layout: &Layout) -> Vec<link::Monitor> {
    let places = layout.client_monitors().iter().zip(layout.monitors()).zip(layout.scales());
    places
        .map(|((client, monitor), scale)| link::Monitor {
            left: client.left,
            top: client.top,
            width: monitor.width,
            height: monitor.height,
            scale: *scale,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use ironrdp_displaycontrol::pdu::DeviceScaleFactor;

    use super::*;

    fn entry(primary: bool, at: (i32, i32), (width, height): (u32, u32)) -> MonitorLayoutEntry {
        if primary {
            return MonitorLayoutEntry::new_primary(width, height).unwrap();
        }
        MonitorLayoutEntry::new_secondary(width, height).unwrap().with_position(at.0, at.1).unwrap()
    }

    fn scaled(entry: MonitorLayoutEntry, percent: u32) -> MonitorLayoutEntry {
        let device = DeviceScaleFactor::from_desktop_scale_factor(percent);
        entry.with_desktop_scale_factor(percent).unwrap().with_device_scale_factor(device)
    }

    #[test]
    fn the_client_s_monitors_keep_their_places() {
        let main = scaled(entry(true, (0, 0), (3840, 2160)), 150);
        let layout = asked_for(&[entry(false, (-1920, 100), (1920, 1080)), main]).unwrap();
        assert_eq!((layout.desktop(), layout.primary()), ((5760, 2160), 1));
        let monitor = |left, top, width, height, scale| link::Monitor { left, top, width, height, scale };
        assert_eq!(for_agent(&layout), [monitor(-1920, 100, 1920, 1080, None), monitor(0, 0, 3840, 2160, Some(150))]);
    }

    #[test]
    fn the_size_of_the_main_monitor_doesn_t_take_the_others_away() {
        let mut window = one((1024, 768));
        starts_with(&mut window, (2880, 1920));
        assert_eq!(window, one((2880, 1920)));
        window = one((1024, 768)).with_scales([Some(200)]);
        starts_with(&mut window, (2880, 1920));
        assert_eq!(window.scales(), [Some(200)]);
        let both = asked_for(&[entry(true, (0, 0), (2880, 1920)), entry(false, (2880, 0), (3840, 2160))]).unwrap();
        window = both.clone();
        starts_with(&mut window, (2880, 1920));
        assert_eq!(window, both);
    }

    #[test]
    fn of_monitors_that_can_t_be_used_the_main_one_is() {
        for other in [(1000, 0), (70_000, 0)] {
            let layout = asked_for(&[entry(false, other, (1920, 1080)), entry(true, (0, 0), (1600, 901))]).unwrap();
            assert_eq!(layout, one((1600, 900)));
        }
        assert_eq!(asked_for(&[entry(true, (0, 0), (8192, 8192))]), Some(one((4096, 2304))));
        assert_eq!(asked_for(&[]), None);
    }

    #[test]
    fn a_window_on_another_monitor_has_its_scale() {
        let window = |percent| asked_for(&[scaled(entry(true, (0, 0), (1600, 900)), percent)]).unwrap();
        assert_eq!(window(125).scales(), [Some(125)]);
        // The same size, but it has to be shown again.
        assert_ne!(window(125), window(150));
        assert_eq!([Some(99), Some(501), None].map(scale), [None; 3]);
    }
}
