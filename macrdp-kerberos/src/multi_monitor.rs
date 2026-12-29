//! Multi-monitor sessions (`--multi-monitor`, docs/multi-monitor-design.md).
//!
//! The main virtual display serves the client's primary monitor; this module
//! owns one more virtual display per other monitor and keeps them sized and
//! arranged like the client's monitors. The layout comes from the connection
//! (`ConnectionInfo::monitor_layout`, filled by `conn_hooks::MonitorLayoutHook`).

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};

use crate::monitor_layout::Layout;
use crate::virtual_display::{HidpiPolicy, VirtualDisplay};

/// The current connection's adopted monitor layout, `None` for a
/// single-monitor client. Written when a client connects, read when its
/// display updates start.
pub type SessionLayout = Arc<Mutex<Option<Layout>>>;

/// The monitors being served and the virtual display behind each (in the
/// layout's order), for input to send a pointer event to the monitor it lands
/// on. Set when a multi-monitor capture starts, cleared for a single-monitor
/// session.
pub type ActiveMonitors = Arc<Mutex<Option<(Layout, Vec<u32>)>>>;

/// The descriptor serial for extra display `index`: the main display's serial
/// with the index (from 1) in the top byte, so it never equals the main
/// display's or another extra's, and is as stable as the main display's (see
/// [`crate::virtual_display::stable_serial`]). Main serials are below 2^24.
pub fn extra_serial(index: usize) -> u32 {
    let index = u32::try_from(index).unwrap_or(0).saturating_add(1) & 0xFF;
    (crate::virtual_display::display_serial() & 0x00FF_FFFF) | (index << 24)
}

/// The descriptor product id for extra display `index`: "mac1", "mac2", ...
/// Different from the main display's ("macr"/"macH"), since macOS remembers
/// modes per vendor/product and refused the main display a mode an extra
/// display had used (seen live 2026-11-25).
pub fn extra_product(index: usize) -> u32 {
    0x6D61_6331 + u32::try_from(index).unwrap_or(0).min(0x4E)
}

/// Pixels per point on each monitor, and where its display goes (points,
/// relative to the primary's). With [`HidpiPolicy::Fit`] each monitor gets its
/// own scale, or all of them the smallest one if the displays can't be arranged
/// like the monitors otherwise. The other policies serve every monitor 1:1.
pub fn arrangement(layout: &Layout, policy: &HidpiPolicy) -> (Vec<f64>, Vec<(i32, i32)>) {
    let scales: Vec<f64> = layout
        .monitors()
        .iter()
        .map(|m| match policy {
            HidpiPolicy::Fit => policy.scale_for(u32::from(m.width), u32::from(m.height), false),
            _ => 1.0,
        })
        .collect();
    if let Some(origins) = layout.origins_in_points(&scales) {
        return (scales, origins);
    }
    let scale = scales.iter().copied().fold(2.0, f64::min);
    (vec![scale; scales.len()], layout.uniform_origins(scale))
}

/// The scale of the primary monitor in [`arrangement`].
pub fn primary_scale(layout: &Layout, policy: &HidpiPolicy) -> f64 {
    arrangement(layout, policy).0[layout.primary()]
}

/// The non-primary monitors' rectangles and scales, in the layout's order.
fn others(layout: &Layout, scales: &[f64]) -> Vec<(crate::monitor_layout::SessionMonitor, f64)> {
    let primary = layout.primary();
    layout
        .monitors()
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != primary)
        .map(|(i, m)| (*m, scales[i]))
        .collect()
}

/// The extra virtual displays of a multi-monitor session, one per
/// non-primary monitor. They live as long as macrdp, like the main display,
/// and are resized, added or released when a client brings a different
/// layout.
pub struct ExtraDisplays {
    displays: Vec<VirtualDisplay>,
    /// --main-display-while-connected: arrange with the session's primary at
    /// (0,0), the Mac's own displays aside (src/main_display.rs).
    main_while_connected: bool,
    policy: HidpiPolicy,
    refresh_hz: u32,
}

impl ExtraDisplays {
    pub fn new(main_while_connected: bool, policy: HidpiPolicy, refresh_hz: u32) -> Self {
        Self {
            displays: Vec::new(),
            main_while_connected,
            policy,
            refresh_hz,
        }
    }

    pub fn policy(&self) -> &HidpiPolicy {
        &self.policy
    }

    /// The extra displays' ids, in the order of the layout's non-primary
    /// monitors.
    pub fn ids(&self) -> Vec<u32> {
        self.displays
            .iter()
            .map(VirtualDisplay::display_id)
            .collect()
    }

    /// Releases every extra display (a single-monitor client).
    pub fn release_all(&mut self) {
        if !self.displays.is_empty() {
            tracing::info!(
                count = self.displays.len(),
                "multi-monitor: releasing the extra displays"
            );
            self.displays.clear();
        }
    }

    /// Makes the extra displays match `layout`'s non-primary monitors, then
    /// arranges all the session's displays as the client's monitors are.
    pub fn sync(&mut self, layout: &Layout, primary: &mut VirtualDisplay) -> Result<()> {
        // They would go to the desktop on the screen. The server is about to start again (console::moved).
        anyhow::ensure!(
            crate::console::on_console(),
            "this desktop isn't on the Mac's screen any more"
        );
        let (scales, origins) = arrangement(layout, &self.policy);
        let wanted = others(layout, &scales);
        if self.displays.len() > wanted.len() {
            tracing::info!(
                from = self.displays.len(),
                to = wanted.len(),
                "multi-monitor: releasing extra displays the layout doesn't use"
            );
            self.displays.truncate(wanted.len());
        }
        for (i, (m, scale)) in wanted.iter().enumerate() {
            let size = (u32::from(m.width), u32::from(m.height));
            if let Some(vd) = self.displays.get_mut(i) {
                if vd.mode_px() != size || vd.ui_scale() != *scale {
                    vd.resize(size.0, size.1, *scale)
                        .with_context(|| format!("re-moding extra display {i}"))?;
                }
            } else {
                let create = |rate| {
                    VirtualDisplay::new_with_identity(
                        size.0,
                        size.1,
                        rate,
                        matches!(self.policy, HidpiPolicy::Fit),
                        *scale,
                        extra_serial(i),
                        Some(extra_product(i)),
                    )
                };
                let vd = create(self.refresh_hz)
                    .or_else(|_| create(crate::client_display::DEFAULT_VIRTUAL_RATE))
                    .with_context(|| format!("creating extra display {i}"))?;
                tracing::info!(
                    index = i,
                    display_id = vd.display_id(),
                    width = size.0,
                    height = size.1,
                    scale,
                    "multi-monitor: extra display attached"
                );
                self.displays.push(vd);
            }
        }
        self.arrange(layout, &origins, primary)
    }

    /// Arranges every display of the session (the main one included) like
    /// the client's monitors, with the layout's top-left just right of every
    /// display that isn't ours, so none of them overlaps the Mac's own panels.
    fn arrange(
        &mut self,
        layout: &Layout,
        origins: &[(i32, i32)],
        primary: &mut VirtualDisplay,
    ) -> Result<()> {
        if self.displays.is_empty() {
            return Ok(());
        }
        if self.main_while_connected {
            return self.arrange_as_main(layout, origins, primary);
        }
        let primary_index = layout.primary();
        let mut ours = self.ids();
        ours.push(primary.display_id());
        let left = crate::virtual_display::right_edge_excluding(&ours).round() as i32
            - origins.iter().map(|o| o.0).min().unwrap_or(0);
        let top = -origins.iter().map(|o| o.1).min().unwrap_or(0);
        let mut extras = self.displays.iter();
        let placements: Vec<(u32, i32, i32)> = origins
            .iter()
            .enumerate()
            .filter_map(|(i, &(x, y))| {
                let vd = if i == primary_index {
                    &*primary
                } else {
                    extras.next()?
                };
                let target = (left + x, top + y);
                let (cx, cy) = vd.origin_pts();
                // Only displays not already in place, so the main display
                // isn't reconfigured when it doesn't move.
                (target != (cx.round() as i32, cy.round() as i32)).then_some((
                    vd.display_id(),
                    target.0,
                    target.1,
                ))
            })
            .collect();
        if placements.is_empty() {
            return Ok(());
        }
        crate::virtual_display::arrange_displays(&placements)?;
        primary.refresh_bounds();
        for vd in &mut self.displays {
            vd.refresh_bounds();
        }
        tracing::info!(
            ?placements,
            "multi-monitor: arranged the session's displays"
        );
        Ok(())
    }
}

impl ExtraDisplays {
    /// The session's displays like the client's monitors, with the primary at
    /// (0,0) as the main display and the Mac's own displays aside.
    fn arrange_as_main(
        &mut self,
        layout: &Layout,
        origins: &[(i32, i32)],
        primary: &mut VirtualDisplay,
    ) -> Result<()> {
        let mut extras = self.displays.iter();
        let session: Vec<(u32, i32, i32)> = origins
            .iter()
            .enumerate()
            .filter_map(|(i, &(x, y))| {
                let id = if i == layout.primary() {
                    primary.display_id()
                } else {
                    extras.next()?.display_id()
                };
                Some((id, x, y))
            })
            .collect();
        if crate::main_display::arrange_as_main(&session)? {
            primary.refresh_bounds();
            for vd in &mut self.displays {
                vd.refresh_bounds();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_serials_differ_from_the_main_display_and_each_other() {
        let main = crate::virtual_display::display_serial();
        let serials: Vec<_> = (0..15).map(extra_serial).collect();
        assert!(serials.iter().all(|&s| s != main));
        let mut unique = serials.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), serials.len());
    }

    #[test]
    fn extra_products_differ_from_the_main_displays_and_each_other() {
        assert_eq!(&extra_product(0).to_be_bytes(), b"mac1");
        assert_eq!(&extra_product(1).to_be_bytes(), b"mac2");
        let main = [0x6D61_6372, 0x6D61_6348, 0x6D61_6354]; // "macr", "macH", "macT"
        let products: Vec<_> = (0..15).map(extra_product).collect();
        assert!(products.iter().all(|p| !main.contains(p)));
        let mut unique = products.clone();
        unique.dedup();
        assert_eq!(unique.len(), products.len());
    }

    #[test]
    fn the_extra_displays_follow_the_non_primary_monitors() {
        use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
        let m = |left, width, primary| Monitor {
            left,
            top: 0,
            right: left + width - 1,
            bottom: 767,
            flags: if primary {
                MonitorFlags::PRIMARY
            } else {
                MonitorFlags::empty()
            },
        };
        // Primary second in the client's list: the extras keep the others' order.
        let layout = Layout::from_client(&[
            m(-1366, 1366, false),
            m(0, 1920, true),
            m(1920, 1024, false),
        ])
        .unwrap();
        let (scales, _) = arrangement(&layout, &HidpiPolicy::Fit);
        let widths: Vec<_> = others(&layout, &scales)
            .iter()
            .map(|(m, _)| m.width)
            .collect();
        assert_eq!(widths, vec![1366, 1024]);
    }

    #[test]
    fn each_monitor_gets_the_scale_that_fits_it() {
        use ironrdp_pdu::gcc::{Monitor, MonitorFlags};
        let layout = Layout::from_client(&[
            Monitor {
                left: 0,
                top: 0,
                right: 2879,
                bottom: 1919,
                flags: MonitorFlags::PRIMARY,
            },
            Monitor {
                left: 2880,
                top: 0,
                right: 4799,
                bottom: 1079,
                flags: MonitorFlags::empty(),
            },
        ])
        .unwrap();
        let fit = (vec![2.0, 1.0], vec![(0, 0), (1440, 0)]);
        assert_eq!(arrangement(&layout, &HidpiPolicy::Fit), fit);
        assert_eq!(primary_scale(&layout, &HidpiPolicy::Fit), 2.0);
        let one = (vec![1.0, 1.0], vec![(0, 0), (2880, 0)]);
        assert_eq!(arrangement(&layout, &HidpiPolicy::On), one);
    }
}
