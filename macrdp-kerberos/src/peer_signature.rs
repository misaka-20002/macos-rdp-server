//! Which program is at the other end of a local socket, by its code signature.
//!
//! The WebAuthn socket lets its caller name the site that the Windows Hello
//! prompt shows, which is macOS's job. So beyond the user
//! ([`crate::local_socket::peer_allowed`]), the server accepts only the app's
//! passkey provider, which macOS starts. The virtual security key
//! (`--security-key`) is open to every program, like a real one.

use std::os::fd::AsRawFd as _;

use core_foundation::base::{CFType, TCFType as _};
use core_foundation::data::CFData;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};

type SecRef = *const std::ffi::c_void;

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecGuestAttributeAudit: CFStringRef;
    static kSecCodeInfoIdentifier: CFStringRef;
    static kSecCodeInfoTeamIdentifier: CFStringRef;
    fn SecCodeCopySelf(flags: u32, code: *mut SecRef) -> i32;
    fn SecCodeCopyGuestWithAttributes(
        host: SecRef,
        attributes: CFDictionaryRef,
        flags: u32,
        guest: *mut SecRef,
    ) -> i32;
    fn SecCodeCopySigningInformation(code: SecRef, flags: u32, info: *mut CFDictionaryRef) -> i32;
    fn SecRequirementCreateWithString(text: CFStringRef, flags: u32, requirement: *mut SecRef) -> i32;
    fn SecCodeCheckValidity(code: SecRef, flags: u32, requirement: SecRef) -> i32;
}

const SIGNING_INFORMATION: u32 = 1 << 1; // kSecCSSigningInformation
const LOCAL_PEERTOKEN: i32 = 6; // <sys/un.h>

/// Runs `call`, which returns an object that the caller owns.
fn owned(call: impl FnOnce(*mut SecRef) -> i32) -> Option<CFType> {
    let mut object: SecRef = std::ptr::null();
    if call(&mut object) != 0 || object.is_null() {
        return None;
    }
    // SAFETY: a Create or Copy function succeeded, so the object is valid and ours.
    Some(unsafe { CFType::wrap_under_create_rule(object) })
}

/// Whether the process with this audit token is signed as `requirement` says.
fn satisfies(token: &[u32; 8], requirement: &str) -> bool {
    let token: Vec<u8> = token.iter().flat_map(|word| word.to_ne_bytes()).collect();
    let text = CFString::new(requirement);
    // SAFETY: valid objects in, a constant of the framework, and out pointers that live through each call.
    unsafe {
        let attributes = CFDictionary::from_CFType_pairs(&[(
            CFString::wrap_under_get_rule(kSecGuestAttributeAudit),
            CFData::from_buffer(&token),
        )]);
        let code = owned(|out| {
            SecCodeCopyGuestWithAttributes(std::ptr::null(), attributes.as_concrete_TypeRef(), 0, out)
        });
        let requirement =
            owned(|out| SecRequirementCreateWithString(text.as_concrete_TypeRef(), 0, out));
        match (code, requirement) {
            (Some(code), Some(requirement)) => {
                SecCodeCheckValidity(code.as_CFTypeRef(), 0, requirement.as_CFTypeRef()) == 0
            }
            _ => false,
        }
    }
}

/// The identifier and the team in this program's signature.
fn this_program() -> Option<(String, String)> {
    // SAFETY: valid objects in, out pointers that live through each call, and constants of the framework.
    let (info, identifier, team) = unsafe {
        let code = owned(|out| SecCodeCopySelf(0, out))?;
        let info =
            owned(|out| SecCodeCopySigningInformation(code.as_CFTypeRef(), SIGNING_INFORMATION, out.cast()))?;
        (
            CFDictionary::<CFString, CFType>::wrap_under_get_rule(info.as_CFTypeRef().cast()),
            CFString::wrap_under_get_rule(kSecCodeInfoIdentifier),
            CFString::wrap_under_get_rule(kSecCodeInfoTeamIdentifier),
        )
    };
    let text = |key| Some(info.find(key)?.downcast::<CFString>()?.to_string());
    Some((text(&identifier)?, text(&team)?))
}

/// How the app's passkey provider is signed.
pub struct Provider(String);

impl Provider {
    /// `None` for a build without a team's signature, which nothing can be compared with.
    pub fn of_this_app() -> Option<Self> {
        let (identifier, team) = this_program()?;
        Some(Self::of_team(&team, &format!("{identifier}.passkeys")))
    }

    /// The program `identifier` of the team that signed this one.
    #[allow(dead_code)]
    pub fn of_this_team(identifier: &str) -> Option<Self> {
        Some(Self::of_team(&this_program()?.1, identifier))
    }

    fn of_team(team: &str, identifier: &str) -> Self {
        Self(format!(
            r#"anchor apple generic and certificate leaf[subject.OU] = "{team}" and identifier "{identifier}""#
        ))
    }

    pub fn is_peer(&self, socket: &tokio::net::UnixStream) -> bool {
        let mut token = [0u32; 8];
        let mut len = std::mem::size_of_val(&token) as libc::socklen_t;
        // SAFETY: the buffer is as large as stated.
        let got = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_LOCAL,
                LOCAL_PEERTOKEN,
                token.as_mut_ptr().cast(),
                &mut len,
            )
        };
        got == 0 && len as usize == std::mem::size_of_val(&token) && satisfies(&token, &self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tells_programs_apart_by_signature() {
        let path = std::env::temp_dir().join(format!("macrdp-peer-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let mut child = std::process::Command::new("/usr/bin/nc")
            .arg("-U")
            .arg(&path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        let is_peer = |requirement: &str| Provider(requirement.to_owned()).is_peer(&socket);
        assert!(is_peer("anchor apple and identifier \"com.apple.nc\""));
        assert!(!is_peer("anchor apple and identifier \"com.apple.sleep\""));
        assert!(!is_peer("not a requirement"));
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
