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
