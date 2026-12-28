//! Which program is at the other end of a local socket, by its code signature.
//!
//! The WebAuthn socket lets its caller name the site that the Windows Hello
//! prompt shows, which is the browser's job. So beyond the user
//! ([`crate::local_socket::peer_allowed`]), the server accepts only the app's
//! passkey provider, and its own program when Edge runs it for the extension.
//! This keeps other programs of the user from asking here. It can't keep them
//! from driving the browser, or from using the virtual security key
//! (`--security-key`), which is open to every program like a real one.

use std::os::fd::AsRawFd as _;

use core_foundation::base::{CFType, TCFType as _};
use core_foundation::data::CFData;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};

type SecRef = *const std::ffi::c_void;

#[link(name = "Security", kind = "framework")]
extern "C" {
    static kSecGuestAttributeAudit: CFStringRef;
    static kSecGuestAttributePid: CFStringRef;
    static kSecCodeInfoUnique: CFStringRef;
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

/// Edge and its preview channels, the browsers that the extension is for.
const BROWSER: &str = r#"anchor apple generic and certificate leaf[subject.OU] = UBF8T346G9 and (identifier "com.microsoft.edgemac" or identifier "com.microsoft.edgemac.Beta" or identifier "com.microsoft.edgemac.Dev" or identifier "com.microsoft.edgemac.Canary")"#;

/// Runs `call`, which returns an object that the caller owns.
fn owned(call: impl FnOnce(*mut SecRef) -> i32) -> Option<CFType> {
    let mut object: SecRef = std::ptr::null();
    if call(&mut object) != 0 || object.is_null() {
        return None;
    }
    // SAFETY: a Create or Copy function succeeded, so the object is valid and ours.
    Some(unsafe { CFType::wrap_under_create_rule(object) })
}

fn satisfies(attribute: CFString, value: CFType, requirement: &str) -> bool {
    let attributes = CFDictionary::from_CFType_pairs(&[(attribute, value)]);
    let text = CFString::new(requirement);
    // SAFETY: valid objects in, and out pointers that live through each call.
    unsafe {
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

fn token_satisfies(token: &[u32; 8], requirement: &str) -> bool {
    let bytes: Vec<u8> = token.iter().flat_map(|word| word.to_ne_bytes()).collect();
    // SAFETY: a constant of the framework.
    let attribute = unsafe { CFString::wrap_under_get_rule(kSecGuestAttributeAudit) };
    satisfies(attribute, CFData::from_buffer(&bytes).as_CFType(), requirement)
}

fn pid_satisfies(pid: i32, requirement: &str) -> bool {
    // SAFETY: a constant of the framework.
    let attribute = unsafe { CFString::wrap_under_get_rule(kSecGuestAttributePid) };
    satisfies(attribute, CFNumber::from(pid).as_CFType(), requirement)
}

fn parent(pid: i32) -> Option<i32> {
    // SAFETY: plain data, for which zeroes are valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    // SAFETY: the buffer is as large as stated.
    let got = unsafe {
        libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size)
    };
    (got == size).then_some(info.pbi_ppid as i32)
}

/// The programs that may use the WebAuthn socket.
pub struct Callers {
    provider: String,
    ourselves: String,
}

impl Callers {
    /// `None` for a build without a team's signature, which nothing can be compared with.
    pub fn of_this_app() -> Option<Self> {
        // SAFETY: valid objects in, out pointers that live through each call, and constants of the framework.
        let (info, unique, identifier, team) = unsafe {
            let code = owned(|out| SecCodeCopySelf(0, out))?;
            let info = owned(|out| {
                SecCodeCopySigningInformation(code.as_CFTypeRef(), SIGNING_INFORMATION, out.cast())
            })?;
            (
                CFDictionary::<CFString, CFType>::wrap_under_get_rule(info.as_CFTypeRef().cast()),
                CFString::wrap_under_get_rule(kSecCodeInfoUnique),
                CFString::wrap_under_get_rule(kSecCodeInfoIdentifier),
                CFString::wrap_under_get_rule(kSecCodeInfoTeamIdentifier),
            )
        };
        let text = |key| Some(info.find(key)?.downcast::<CFString>()?.to_string());
        let (identifier, team) = (text(&identifier)?, text(&team)?);
        let hash = info.find(&unique)?.downcast::<CFData>()?;
        let hash: String = hash.bytes().iter().map(|b| format!("{b:02x}")).collect();
        Some(Self {
            provider: format!(
                r#"anchor apple generic and certificate leaf[subject.OU] = "{team}" and identifier "{identifier}.passkeys""#
            ),
            // Not by name: an older build may let other code be loaded into it.
            ourselves: format!(r#"cdhash H"{hash}""#),
        })
    }

    pub fn allow(&self, socket: &tokio::net::UnixStream) -> bool {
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
        if got != 0 || len as usize != std::mem::size_of_val(&token) {
            return false;
        }
        token_satisfies(&token, &self.provider)
            || (token_satisfies(&token, &self.ourselves)
                && parent(token[5] as i32).is_some_and(|pid| pid_satisfies(pid, BROWSER)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_programs_apart_by_signature() {
        let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        let pid = child.id() as i32;
        assert!(pid_satisfies(pid, r#"anchor apple and identifier "com.apple.sleep""#));
        assert!(!pid_satisfies(pid, BROWSER));
        assert!(!pid_satisfies(pid, "not a requirement"));
        assert_eq!(parent(pid), Some(std::process::id() as i32));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!pid_satisfies(pid, "anchor apple"));
    }

    #[tokio::test]
    async fn refuses_a_program_that_no_browser_started() {
        let (ours, _theirs) = tokio::net::UnixStream::pair().unwrap();
        let anyone = r#"identifier "x" or !identifier "x""#.to_owned();
        let nobody = r#"identifier "x" and !identifier "x""#.to_owned();
        // This test's parent is cargo.
        let callers = Callers { provider: nobody.clone(), ourselves: anyone.clone() };
        assert!(!callers.allow(&ours));
        let callers = Callers { provider: anyone, ourselves: nobody };
        assert!(callers.allow(&ours));
    }
}
