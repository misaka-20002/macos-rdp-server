//! `--client-display`: the frame rate and the pointer size follow the
//! connected client instead of fixed settings. (Its resolution does already.)
//!
//! RDP carries the client's display scale, but no refresh rate. A client can
//! state one in the "start this program" text of its .rdp file
//! (`alternate shell:s:fps=144`), which macrdp otherwise ignores. For the
//! others the rate is as high as the Mac's display and the encoder allow.

use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// Frame rates in use; others are moved to the nearer end.
const RATES: RangeInclusive<u32> = 10..=240;
/// What the Mac's H.264 encoder keeps up with: 4K at 90 frames a second
/// (measured about 91).
const ENCODER_PIXELS_PER_SECOND: u64 = 3840 * 2160 * 90;
/// Phone clients get bitmaps, which cost far more CPU per frame than H.264.
const PHONE_RATE: u32 = 60;
/// For a display that doesn't report its refresh rate.
const UNKNOWN_DISPLAY_RATE: u32 = 60;

static ON: AtomicBool = AtomicBool::new(false);
/// An explicit `--fps`, the most any client gets; 0 for none.
static LIMIT: AtomicU32 = AtomicU32::new(0);
/// The live connection: the rate it stated (0: none), its display scale in
/// percent (0: unknown), and whether it is a phone.
static CLIENT_RATE: AtomicU32 = AtomicU32::new(0);
static CLIENT_SCALE: AtomicU32 = AtomicU32::new(0);
static CLIENT_IS_PHONE: AtomicBool = AtomicBool::new(false);

pub fn enable(limit: Option<u32>) {
    LIMIT.store(limit.unwrap_or(0), Ordering::Relaxed);
    ON.store(true, Ordering::Relaxed);
}

/// Records what the client now connecting reported.
pub fn set_client(alternate_shell: &str, scale_percent: Option<u32>, phone: bool) {
    let rate = parse_rate(alternate_shell);
    CLIENT_RATE.store(rate.unwrap_or(0), Ordering::Relaxed);
    CLIENT_SCALE.store(scale_percent.unwrap_or(0), Ordering::Relaxed);
    CLIENT_IS_PHONE.store(phone, Ordering::Relaxed);
    tracing::info!(
        stated_fps = ?rate,
        ?scale_percent,
        phone,
        "the client's display (--client-display)"
    );
}

/// The frame rate for a `width` x `height` session; `configured` without
/// `--client-display`.
pub fn frame_rate(configured: u32, width: u16, height: u16) -> u32 {
    if !ON.load(Ordering::Relaxed) {
        return configured;
    }
    let some = |v: u32| (v > 0).then_some(v);
    choose_rate(
        some(CLIENT_RATE.load(Ordering::Relaxed)),
        CLIENT_IS_PHONE.load(Ordering::Relaxed),
        some(LIMIT.load(Ordering::Relaxed)),
        main_display_rate(),
        u64::from(width) * u64::from(height),
    )
}

/// Whether the client now connected is a phone.
pub fn is_phone() -> bool {
    CLIENT_IS_PHONE.load(Ordering::Relaxed)
}

/// The refresh rate to give the virtual display: with `--client-display`, the
/// Mac's own display's, so sessions on it aren't held to 60 frames a second.
/// Call it before the virtual display exists.
pub fn virtual_display_rate(client_display: bool) -> u32 {
    virtual_rate(client_display, main_display_rate())
}

fn virtual_rate(client_display: bool, mac_display: Option<u32>) -> u32 {
    match mac_display {
        Some(rate) if client_display => rate.clamp(DEFAULT_VIRTUAL_RATE, *RATES.end()),
        _ => DEFAULT_VIRTUAL_RATE,
    }
}

/// The pointer's enlargement for the client's display scale: 2.0 at 200 %.
/// 1.0 without `--client-display` or a reported scale.
pub fn pointer_scale() -> f64 {
    match CLIENT_SCALE.load(Ordering::Relaxed) {
        percent if percent > 0 && ON.load(Ordering::Relaxed) => f64::from(percent) / 100.0,
        _ => 1.0,
    }
}

/// The rate in `alternate_shell`, if it is exactly `fps=N`.
fn parse_rate(alternate_shell: &str) -> Option<u32> {
    let n: u32 = alternate_shell.trim().strip_prefix("fps=")?.parse().ok()?;
    (n > 0).then(|| n.clamp(*RATES.start(), *RATES.end()))
}

fn choose_rate(
    stated: Option<u32>,
    phone: bool,
    limit: Option<u32>,
    mac_display: Option<u32>,
    pixels: u64,
) -> u32 {
    let wanted = stated.unwrap_or(if phone { PHONE_RATE } else { *RATES.end() });
    // More frames than the Mac draws or can encode only add load.
    let encoder = u32::try_from(ENCODER_PIXELS_PER_SECOND / pixels.max(1)).unwrap_or(u32::MAX);
    wanted
        .min(mac_display.unwrap_or(UNKNOWN_DISPLAY_RATE))
        .min(encoder)
        .min(limit.unwrap_or(u32::MAX))
        .clamp(*RATES.start(), *RATES.end())
}

/// The refresh rate of the Mac's main display, if it reports one.
fn main_display_rate() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let hz = core_graphics::display::CGDisplay::main()
            .display_mode()?
            .refresh_rate();
        (hz >= 1.0).then(|| hz.round() as u32)
    }
    #[cfg(not(target_os = "macos"))]
    None
}

/// The virtual display's refresh rate otherwise, and if macOS refuses a higher one.
pub const DEFAULT_VIRTUAL_RATE: u32 = 60;

#[cfg(test)]
mod tests {
    use super::*;

    const UHD: u64 = 3840 * 2160;

    #[test]
    fn only_an_fps_text_is_a_rate() {
        assert_eq!(parse_rate("fps=160"), Some(160));
        assert_eq!(parse_rate(" fps=60 "), Some(60));
        assert_eq!(parse_rate("fps=1"), Some(10));
        assert_eq!(parse_rate("fps=4000"), Some(240));
        for other in [
            "",
            "fps=",
            "fps=0",
            "fps=-5",
            "fps=60 x",
            "notepad.exe",
            "160",
        ] {
            assert_eq!(parse_rate(other), None, "{other:?}");
        }
    }

    #[test]
    fn the_virtual_display_takes_the_macs_refresh_rate() {
        assert_eq!(virtual_rate(true, Some(160)), 160);
        assert_eq!(virtual_rate(true, Some(30)), 60);
        assert_eq!(virtual_rate(true, None), 60);
        assert_eq!(virtual_rate(false, Some(160)), 60);
    }

    #[test]
    fn the_rate_follows_the_client_within_what_the_mac_can_do() {
        // No stated rate: as much as the encoder, then the display, allows.
        assert_eq!(choose_rate(None, false, None, Some(160), UHD), 90);
        assert_eq!(choose_rate(None, false, None, Some(160), 2560 * 1440), 160);
        assert_eq!(choose_rate(None, false, None, Some(60), 1920 * 1080), 60);
        assert_eq!(choose_rate(None, false, None, None, 1920 * 1080), 60);
        // A stated rate counts, but not beyond those.
        assert_eq!(choose_rate(Some(60), false, None, Some(160), UHD), 60);
        assert_eq!(
            choose_rate(Some(144), false, None, Some(160), 2560 * 1440),
            144
        );
        assert_eq!(choose_rate(Some(144), false, None, Some(160), UHD), 90);
        assert_eq!(choose_rate(None, true, None, Some(160), 744 * 1389), 60);
        // --fps stays the upper limit.
        assert_eq!(choose_rate(Some(144), false, Some(30), Some(160), UHD), 30);
    }
}
