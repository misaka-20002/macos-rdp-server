//! Who may log on at the front door, decided as Windows does it: the ticket says who the client is, that person gets
//! the account that is theirs, and the account needs the right to log on remotely. Members of the group
//! [`GROUP`] have it, as those of "Remote Desktop Users" do on Windows, and so do administrators. An account that is
//! turned off doesn't log on.
//!
//! macOS knows whose account it is once Platform SSO is set up for it. A list ([`Users`]) can name the account of a
//! person whose name in Active Directory is another one; the link of that account doesn't count then. It doesn't give
//! anyone the right.

use anyhow::{bail, Context as _, Result};

use crate::allowed_user::AllowedUser;

/// The Mac's group for people who may log on remotely.
pub const GROUP: &str = "macrdp_remote_users";

/// The accounts that are named by hand.
#[derive(Debug, Default)]
pub struct Users(pub Vec<(AllowedUser, String)>);

impl Users {
    pub fn parse(text: &str) -> Result<Self> {
        let mut users: Vec<(AllowedUser, String)> = Vec::new();
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let entry = || -> Result<_> {
                let (user, account) = line.split_once('=').context("not of the form user@REALM = mac-account")?;
                let (user, account) = (AllowedUser::parse(user.trim())?, account.trim());
                if account.is_empty() || account.contains(|c: char| c.is_whitespace() || c == '/' || c == '=') {
                    bail!("{account:?} is not a Mac account name");
                }
                if users.iter().any(|(other, _)| other.is(&user)) {
                    bail!("{user} is there twice");
                }
                Ok((user, account.to_owned()))
            };
            users.push(entry().with_context(|| format!("line {}", number + 1))?);
        }
        Ok(Self(users))
    }

    /// The accounts that Platform SSO linked, from `dscl . -list /Users AltSecurityIdentities`.
    pub fn linked(dscl_output: &str) -> Self {
        let mut users = Vec::new();
        for line in dscl_output.lines() {
            let mut words = line.split_whitespace();
            let Some(account) = words.next() else { continue };
            for user in words.filter_map(|word| word.strip_prefix("PlatformSSO:")) {
                if let Ok(user) = AllowedUser::parse(user) {
                    users.push((user, account.to_owned()));
                }
            }
        }
        Self(users)
    }

    /// The account of `client`. None also if several are: then nobody can tell which is meant.
    fn account(&self, name: &[String], realm: &str) -> Option<&str> {
        let mut accounts =
            self.0.iter().filter(|(user, _)| user.matches(name, realm)).map(|(_, account)| account);
        let first = accounts.next()?;
        accounts.all(|other| other == first).then_some(first)
    }

    /// Whether the list says who `account` belongs to. Then a link of Platform SSO doesn't: its name may be nobody's in
    /// Active Directory, and whoever makes an account with it there would get this one.
    pub fn names(&self, account: &str) -> bool {
        // As macOS compares them.
        self.0.iter().any(|(_, named)| named.eq_ignore_ascii_case(account))
    }
}

/// What the Mac knows about its accounts. The real one is [`ThisMac`].
pub trait Accounts {
    fn linked(&self) -> Result<Users>;
    /// Whether the account may log on remotely.
    fn may_log_on(&self, account: &str) -> Result<bool>;
}

/// The Mac account of the Kerberos client `name`@`realm`, if it may log on.
pub fn account_of(name: &[String], realm: &str, named: &Users, mac: &impl Accounts) -> Result<String> {
    let account = match named.account(name, realm) {
        Some(account) => account.to_owned(),
        None => {
            let linked = mac.linked().context("reading the accounts that Platform SSO linked")?;
            let account = linked.account(name, realm).context("no Mac account, or more than one, is linked to this user")?;
            if named.names(account) {
                bail!("{account} is linked to this user, but the list of users names another one for it");
            }
            account.to_owned()
        }
    };
    if !mac.may_log_on(&account).with_context(|| format!("reading the rights of {account}"))? {
        bail!("{account} is turned off, or neither an administrator nor in the group {GROUP}");
    }
    Ok(account)
}

pub struct ThisMac;

#[cfg(not(target_os = "macos"))]
impl Accounts for ThisMac {
    fn linked(&self) -> Result<Users> {
        Ok(Users::default())
    }

    fn may_log_on(&self, _account: &str) -> Result<bool> {
        Ok(false)
    }
}

#[cfg(target_os = "macos")]
impl Accounts for ThisMac {
    fn linked(&self) -> Result<Users> {
        Ok(Users::linked(&dscl(&["-list", "/Users", "AltSecurityIdentities"])?))
    }

    fn may_log_on(&self, account: &str) -> Result<bool> {
        let (uid, _) = crate::local_socket::account(account)?.context("there is no such account")?;
        // As getpwnam above, also in the directory of a network. Without an answer nobody logs on.
        let authority = dscl_in("/Search", &["-read", &format!("/Users/{account}"), "AuthenticationAuthority"])?;
        Ok(!turned_off(&authority) && (macos::is_member(uid, "admin")? || macos::is_member(uid, GROUP)?))
    }
}

/// Whether the user looks after this Mac.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
pub fn is_administrator(uid: u32) -> bool {
    uid == 0 || macos::is_member(uid, "admin").unwrap_or(false)
}

#[cfg(target_os = "macos")]
pub fn dscl(arguments: &[&str]) -> Result<String> {
    dscl_in(".", arguments)
}

#[cfg(target_os = "macos")]
fn dscl_in(directory: &str, arguments: &[&str]) -> Result<String> {
    let output = std::process::Command::new("/usr/bin/dscl").arg(directory).args(arguments).output().context("running dscl")?;
    if !output.status.success() {
        bail!("dscl {}: {}", arguments[0], output.status);
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn turned_off(authority: &str) -> bool {
    authority.contains(";DisabledUser;")
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::CString;

    use anyhow::{bail, Result};

    extern "C" {
        fn mbr_uid_to_uuid(uid: libc::uid_t, uuid: *mut u8) -> i32;
        fn mbr_gid_to_uuid(gid: libc::gid_t, uuid: *mut u8) -> i32;
        fn mbr_check_membership(user: *const u8, group: *const u8, member: *mut i32) -> i32;
    }

    /// Whether the user is in the group, also through a group in it. False if there is no such group.
    pub fn is_member(uid: u32, group: &str) -> Result<bool> {
        let name = CString::new(group)?;
        let mut buffer = vec![0; 64 * 1024];
        let mut found = std::ptr::null_mut();
        // SAFETY: group is plain data that getgrnam_r fills in, with its strings in `buffer`.
        let mut entry: libc::group = unsafe { std::mem::zeroed() };
        // SAFETY: every pointer is valid for the call.
        let error =
            unsafe { libc::getgrnam_r(name.as_ptr(), &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found) };
        if error != 0 {
            return Err(std::io::Error::from_raw_os_error(error).into());
        }
        if found.is_null() {
            return Ok(false);
        }
        let (mut user, mut id, mut member) = ([0u8; 16], [0u8; 16], 0);
        // SAFETY: a uuid has 16 bytes, and `member` is writable.
        let error = unsafe {
            match (mbr_uid_to_uuid(uid, user.as_mut_ptr()), mbr_gid_to_uuid(entry.gr_gid, id.as_mut_ptr())) {
                (0, 0) => mbr_check_membership(user.as_ptr(), id.as_ptr(), &mut member),
                (0, error) | (error, _) => error,
            }
        };
        if error != 0 {
            bail!("macOS can't tell whether the user is in {group}: {}", std::io::Error::from_raw_os_error(error));
        }
        Ok(member != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake;

    impl Accounts for Fake {
        fn linked(&self) -> Result<Users> {
            Ok(Users::linked(
                "_spotlight\nalice    X509:<T>CN=x PlatformSSO:alice@example.com\ncarol PlatformSSO:carol@example.com\n\
                 dave PlatformSSO:dave@example.com\ndave2 PlatformSSO:dave@example.com\n",
            ))
        }

        fn may_log_on(&self, account: &str) -> Result<bool> {
            Ok(account != "carol")
        }
    }

    #[test]
    fn a_person_gets_their_own_account_if_it_has_the_right() {
        let named = Users::parse("bob.b@EXAMPLE.COM = bob\n").unwrap();
        let account = |user: &str, realm: &str| account_of(&[user.to_owned()], realm, &named, &Fake);
        assert_eq!(account("Alice", "EXAMPLE.COM").unwrap(), "alice");
        assert_eq!(account("bob.b", "EXAMPLE.COM").unwrap(), "bob");
        // Without the right, linked or named.
        assert!(account("carol", "EXAMPLE.COM").unwrap_err().to_string().contains(GROUP));
        let named = Users::parse("carol@OTHER.COM = carol\n").unwrap();
        let error = account_of(&["carol".to_owned()], "OTHER.COM", &named, &Fake).unwrap_err();
        assert!(error.to_string().contains(GROUP));
        // Unknown, of another domain, and linked to two accounts.
        assert!(account("mallory", "EXAMPLE.COM").is_err());
        assert!(account("alice", "OTHER.COM").is_err());
        assert!(account("dave", "EXAMPLE.COM").is_err());
        assert!(turned_off("AuthenticationAuthority: ;ShadowHash;HASHLIST:<x> ;DisabledUser;;"));
        assert!(!turned_off("AuthenticationAuthority: ;ShadowHash;HASHLIST:<x>"));
    }

    #[test]
    fn a_link_does_not_count_for_an_account_in_the_list() {
        let account = |named: &str, user: &str| {
            account_of(&[user.to_owned()], "EXAMPLE.COM", &Users::parse(named).unwrap(), &Fake).ok()
        };
        // macOS doesn't tell the letters apart either.
        for named in ["asmith@EXAMPLE.COM = alice", "asmith@EXAMPLE.COM = Alice"] {
            assert!(account(named, "asmith").is_some());
            assert_eq!(account(named, "alice"), None, "{named}");
        }
        // Both, if the list says so. Other accounts keep their links.
        assert_eq!(account("asmith@EXAMPLE.COM = alice\nalice@EXAMPLE.COM = alice", "alice").as_deref(), Some("alice"));
        assert_eq!(account("bob.b@EXAMPLE.COM = bob", "alice").as_deref(), Some("alice"));
    }

    #[test]
    fn users_are_one_per_line() {
        let users = Users::parse("# staff\n\nalice@EXAMPLE.COM = alice\nbob@EXAMPLE.COM=bob.b\n").unwrap();
        let accounts: Vec<_> = users.0.iter().map(|(user, account)| (user.to_string(), account.as_str())).collect();
        assert_eq!(accounts, [("alice@EXAMPLE.COM".to_owned(), "alice"), ("bob@EXAMPLE.COM".to_owned(), "bob.b")]);
    }

    #[test]
    fn a_line_that_is_not_understood_is_refused() {
        for text in [
            "alice@EXAMPLE.COM",
            "alice = alice",
            "alice@EXAMPLE.COM =",
            "alice@EXAMPLE.COM = al ice",
            "alice@EXAMPLE.COM = ../alice",
            "alice@EXAMPLE.COM = alice\nALICE@example.com = bob",
        ] {
            let error = format!("{:#}", Users::parse(text).unwrap_err());
            assert!(error.starts_with("line "), "{text:?}: {error}");
        }
    }
}
