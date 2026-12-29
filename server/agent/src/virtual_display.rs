//! What `input.rs` of macrdp needs of its virtual display, which there is none of here.

#[allow(dead_code)]
#[path = "../../../macrdp-kerberos/src/virtual_display/private_api.rs"]
mod private_api;

/// For [`private_api`].
#[allow(dead_code)]
const VENDOR_ID: u32 = 0;

pub fn current_id(id: u32) -> u32 {
    id
}

pub fn activate_without_windows(pid: libc::pid_t) -> bool {
    private_api::activate_without_windows(pid)
}

pub fn screen_is_locked() -> Option<bool> {
    private_api::screen_is_locked()
}

/// Wakes the displays and waits up to `timeout` for the main one to come up.
pub fn wake_displays_and_wait(timeout: std::time::Duration) {
    let asleep = || core_graphics::display::CGDisplay::main().is_asleep();
    if !asleep() {
        return;
    }
    let _ = std::process::Command::new("/usr/bin/caffeinate").args(["-u", "-t", "1"]).status();
    let end = std::time::Instant::now() + timeout;
    while asleep() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
