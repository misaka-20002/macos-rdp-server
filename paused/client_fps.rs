//! `--client-fps`: the client picks the frame rate for its connection.
//!
//! RDP has no field for a display's refresh rate, so the client puts it in the
//! "start this program" text it sends at logon (`alternate shell:s:fps=160` in
//! an .rdp file), which macrdp otherwise ignores. A connection without it gets
//! the `--fps` rate.

use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU32, Ordering};

/// Frame rates a client may ask for; others are moved to the nearer end.
const ALLOWED: RangeInclusive<u32> = 10..=240;

/// The live connection's frame rate, or 0 to use `--fps`.
static CLIENT_FPS: AtomicU32 = AtomicU32::new(0);

/// The rate in `alternate_shell`, if it is exactly `fps=N`.
pub fn parse(alternate_shell: &str) -> Option<u32> {
    let n: u32 = alternate_shell.trim().strip_prefix("fps=")?.parse().ok()?;
    (n > 0).then(|| n.clamp(*ALLOWED.start(), *ALLOWED.end()))
}

/// Sets the live connection's rate; `None` goes back to `--fps`.
pub fn set(fps: Option<u32>) {
    CLIENT_FPS.store(fps.unwrap_or(0), Ordering::Relaxed);
}

/// The frame rate to use now: the client's, or else `configured`.
pub fn effective(configured: u32) -> u32 {
    match CLIENT_FPS.load(Ordering::Relaxed) {
        0 => configured,
        fps => fps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_fps_text_is_a_rate() {
        assert_eq!(parse("fps=160"), Some(160));
        assert_eq!(parse(" fps=60 "), Some(60));
        assert_eq!(parse("fps=1"), Some(10));
        assert_eq!(parse("fps=4000"), Some(240));
        for other in [
            "",
            "fps=",
            "fps=0",
            "fps=-5",
            "fps=60 x",
            "notepad.exe",
            "160",
        ] {
            assert_eq!(parse(other), None, "{other:?}");
        }
    }
}
