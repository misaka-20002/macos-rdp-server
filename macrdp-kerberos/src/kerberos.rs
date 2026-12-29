//! Kerberos logon (`--kerberos-keytab`): the Mac is a service in Active Directory, and CredSSP accepts a client only
//! when a domain controller vouches for it with a ticket.
//!
//! The keytab holds the key of `TERMSRV/<host>`. mstsc asks for user-to-user authentication, so besides decrypting
//! tickets the key is used to get the Mac's own TGT from a domain controller.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use ironrdp_acceptor::KerberosAuth;
use ironrdp_server::{ConnectionHandler, ConnectionInfo};
use picky_krb::crypto::CipherSuite;
use sspi::credssp::KerberosAuthorizer;
use sspi::kerberos::{ClientPrincipal, ServerProperties};
use sspi::{CredentialsBuffers, KdcResolution, KerberosConfig, KerberosServerConfig, KeytabIdentity, Username};
use tracing::{info, warn};
use zeroize::Zeroizing;

/// `aes256-cts-hmac-sha1-96`, the only encryption type accepted from the keytab.
const ENCTYPE_AES256: u16 = 18;
const SERVICE: &str = "TERMSRV";
/// The skew that Active Directory allows by default.
const MAX_TIME_SKEW: Duration = Duration::from_secs(5 * 60);

/// An Active Directory user principal, `user@REALM`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedUser {
    user: String,
    realm: String,
}

impl AllowedUser {
    pub fn parse(principal: &str) -> Result<Self> {
        match principal.split_once('@') {
            Some((user, realm))
                if !user.is_empty()
                    && !realm.is_empty()
                    && !realm.contains('@')
                    && !principal.contains(['/', '\\'])
                    && !principal.contains(char::is_whitespace) =>
            {
                Ok(Self {
                    user: user.to_owned(),
                    realm: realm.to_owned(),
                })
            }
            _ => bail!("{principal:?} is not of the form user@REALM"),
        }
    }

    /// Active Directory account and realm names are not case-sensitive.
    pub fn matches(&self, components: &[String], realm: &str) -> bool {
        matches!(components, [user] if user.eq_ignore_ascii_case(&self.user)) && realm.eq_ignore_ascii_case(&self.realm)
    }
}

impl AllowedUser {
    /// Whether both name the same account.
    pub fn is(&self, other: &Self) -> bool {
        self.matches(std::slice::from_ref(&other.user), &other.realm)
    }
}

impl std::fmt::Display for AllowedUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.user, self.realm)
    }
}

/// The key of `TERMSRV/<host>` from a keytab.
pub struct ServiceKey {
    host: String,
    realm: String,
    key: Zeroizing<Vec<u8>>,
    kvno: u32,
}

impl ServiceKey {
    /// Picks the newest AES256 key of the one `TERMSRV` principal in the keytab.
    pub fn from_keytab(keytab: &[u8]) -> Result<Self> {
        let mut found: Option<Self> = None;
        for entry in parse_keytab(keytab)? {
            let [service, host] = entry.components.as_slice() else {
                continue;
            };
            if !service.eq_ignore_ascii_case(SERVICE) || entry.enctype != ENCTYPE_AES256 {
                continue;
            }
            if entry.key.len() != 32 {
                bail!("the AES256 key of {SERVICE}/{host} is {} bytes long, not 32", entry.key.len());
            }
            if let Some(previous) = &found {
                if !previous.host.eq_ignore_ascii_case(host) || !previous.realm.eq_ignore_ascii_case(&entry.realm) {
                    bail!(
                        "the keytab has keys for both {SERVICE}/{} and {SERVICE}/{host}; keep one",
                        previous.host
                    );
                }
                if previous.kvno >= entry.kvno {
                    continue;
                }
            }
            found = Some(Self {
                host: host.clone(),
                realm: entry.realm,
                key: entry.key,
                kvno: entry.kvno,
            });
        }
        found.ok_or_else(|| anyhow!("the keytab has no AES256 key for {SERVICE}/<host>"))
    }

    pub fn host(&self) -> &str {
        &self.host
    }
}

struct KeytabEntry {
    components: Vec<String>,
    realm: String,
    enctype: u16,
    key: Zeroizing<Vec<u8>>,
    kvno: u32,
}

/// Reads big-endian fields, failing instead of panicking on a truncated file.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        if len > self.0.len() {
            bail!("the keytab is truncated");
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(taken)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    fn counted(&mut self) -> Result<&'a [u8]> {
        let len = self.u16()?;
        self.take(usize::from(len))
    }

    fn string(&mut self) -> Result<String> {
        Ok(std::str::from_utf8(self.counted()?)
            .context("a name in the keytab is not UTF-8")?
            .to_owned())
    }
}

/// Parses the version 2 keytab format, which `ktpass`, MIT Kerberos and Heimdal write.
fn parse_keytab(keytab: &[u8]) -> Result<Vec<KeytabEntry>> {
    let mut file = Reader(keytab);
    if file.take(2)? != [5, 2] {
        bail!("not a version 2 keytab");
    }
    let mut entries = Vec::new();
    while !file.0.is_empty() {
        let len = i32::from_be_bytes(file.take(4)?.try_into()?);
        let record = file.take(usize::try_from(len.unsigned_abs())?)?;
        // A negative length marks a deleted entry. MIT Kerberos ends the file at a zero length.
        if len == 0 {
            break;
        }
        if len < 0 {
            continue;
        }
        let mut record = Reader(record);
        let count = record.u16()?;
        let realm = record.string()?;
        let components = (0..count).map(|_| record.string()).collect::<Result<Vec<_>>>()?;
        record.u32()?; // name type
        record.u32()?; // timestamp
        let short_kvno = record.u8()?;
        let enctype = record.u16()?;
        let key = Zeroizing::new(record.counted()?.to_vec());
        // The 32-bit version is optional, and zero means that only the short one is set.
        let kvno = match record.u32() {
            Ok(kvno) if kvno != 0 => kvno,
            _ => u32::from(short_kvno),
        };
        entries.push(KeytabEntry {
            components,
            realm,
            enctype,
            key,
            kvno,
        });
    }
    Ok(entries)
}

/// The account that Platform SSO has linked to this Mac user, from `dscl . -read /Users/<user> AltSecurityIdentities`.
fn platform_sso_account(dscl_output: &str) -> Result<AllowedUser> {
    let mut accounts = dscl_output
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("PlatformSSO:"));
    match (accounts.next(), accounts.next()) {
        (Some(account), None) => AllowedUser::parse(account),
        (None, _) => bail!("no Platform SSO account is linked to this Mac user; pass --kerberos-user user@REALM"),
        (Some(_), Some(_)) => bail!("several Platform SSO accounts are linked to this Mac user"),
    }
}

/// The Mac user whose desktop this process shares.
#[cfg(target_os = "macos")]
fn linked_account() -> Result<AllowedUser> {
    let id = std::process::Command::new("/usr/bin/id").arg("-un").output().context("running id")?;
    let user = String::from_utf8(id.stdout).context("the user name is not UTF-8")?;
    let output = std::process::Command::new("/usr/bin/dscl")
        .args([".", "-read", &format!("/Users/{}", user.trim()), "AltSecurityIdentities"])
        .output()
        .context("running dscl")?;
    platform_sso_account(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(not(target_os = "macos"))]
fn linked_account() -> Result<AllowedUser> {
    bail!("Platform SSO exists only on macOS")
}

/// Builds the CredSSP configuration. Without `user`, the account that Platform SSO linked to this Mac user is allowed.
fn load(keytab: &Path, user: Option<&str>) -> Result<(ServiceKey, AllowedUser)> {
    let bytes = crate::read_private_file(keytab, "keytab")?;
    let service = ServiceKey::from_keytab(&bytes).with_context(|| format!("keytab {}", keytab.display()))?;
    let allowed = match user {
        Some(user) => AllowedUser::parse(user).context("--kerberos-user")?,
        None => linked_account().context("no --kerberos-user given")?,
    };
    if !allowed.realm.eq_ignore_ascii_case(&service.realm) {
        bail!(
            "the allowed user {allowed} is not in the realm of the keytab, {}; pass their Active Directory account as \
             --kerberos-user user@{}",
            service.realm,
            service.realm
        );
    }
    Ok((service, allowed))
}

pub fn auth_from_keytab(
    keytab: &Path,
    user: Option<&str>,
    names: &[String],
    kdc: Option<&str>,
) -> Result<KerberosAuth> {
    let (service, allowed) = load(keytab, user)?;
    info!(
        service = %format!("{SERVICE}/{}@{}", service.host, service.realm),
        kvno = service.kvno,
        other_names = names.join(","),
        %allowed,
        "Kerberos logon enabled; password logons are refused"
    );
    build_auth(&service, allowed, names, kdc)
}

/// The client that Kerberos accepted last, until its session starts.
static ACCEPTED: Mutex<Option<String>> = Mutex::new(None);

/// Logs when the client that Kerberos accepted is through the rest of the logon, which can still fail. The settings
/// app keeps new sign-in settings only after this.
pub struct LogonHook;

impl ConnectionHandler for LogonHook {
    fn on_connection_info(&mut self, _info: &ConnectionInfo) {
        if let Some(client) = ACCEPTED.lock().unwrap_or_else(PoisonError::into_inner).take() {
            info!(client, "Kerberos logon complete");
        }
    }
}

/// The settings app runs this program with `<this> <keytab> <allowed user or ""> <domain controller or "">
/// <other names or "">`.
pub const CHECK_ARG: &str = "--check-sign-in";

/// Check these settings as the server would and print, as JSON, what they mean (never the key) or what is wrong.
pub fn run_check(mut args: impl Iterator<Item = String>) -> i32 {
    let mut next = || args.next().filter(|arg| !arg.is_empty());
    let (keytab, user, kdc, names) = (next().unwrap_or_default(), next(), next(), next());
    let names: Vec<String> = names.iter().flat_map(|names| names.split(',')).map(str::to_owned).collect();
    let checked = load(Path::new(&keytab), user.as_deref()).and_then(|(service, allowed)| {
        build_auth(&service, allowed.clone(), &names, kdc.as_deref())?;
        Ok(serde_json::json!({
            "host": service.host,
            "realm": service.realm,
            "kvno": service.kvno,
            "allowed": allowed.to_string(),
        }))
    });
    let failed = checked.is_err();
    println!("{}", checked.unwrap_or_else(|e| serde_json::json!({ "error": format!("{e:#}") })));
    i32::from(failed)
}

/// What it takes to validate tickets for the key in `keytab`. Who may log on is up to the caller.
pub fn server_config(keytab: &Path, names: &[String], kdc: Option<&str>) -> Result<KerberosServerConfig> {
    let bytes = crate::read_private_file(keytab, "keytab")?;
    let service = ServiceKey::from_keytab(&bytes).with_context(|| format!("keytab {}", keytab.display()))?;
    build_config(&service, names, kdc)
}

fn build_config(service: &ServiceKey, names: &[String], kdc: Option<&str>) -> Result<KerberosServerConfig> {
    let kdc = kdc
        .map(|kdc| {
            let kdc = if kdc.contains("://") { kdc.to_owned() } else { format!("tcp://{kdc}:88") };
            kdc.parse().with_context(|| format!("--kerberos-kdc {kdc}"))
        })
        .transpose()?;
    let identity = KeytabIdentity {
        principal: Username::new_down_level_logon_name(&format!("{SERVICE}/{}", service.host), &service.realm)
            .map_err(|e| anyhow!("service principal: {e}"))?,
        key: service.key.to_vec().into(),
        key_enctype: CipherSuite::Aes256CtsHmacSha196,
    };
    let mut properties = ServerProperties::new(
        &[SERVICE, &service.host],
        Some(CredentialsBuffers::Keytab(identity)),
        MAX_TIME_SKEW,
        Some(service.key.to_vec().into()),
        // Every connection clones the configuration and so shares this replay cache.
        Arc::new(Mutex::new(Default::default())),
    )
    .map_err(|e| anyhow!("Kerberos server properties: {e}"))?;
    for name in names {
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) {
            bail!("--kerberos-names: \"{name}\" is not a host name");
        }
        // The SPNs of one AD account share its key.
        properties
            .add_service_key(&[SERVICE, name], service.key.to_vec().into())
            .map_err(|e| anyhow!("--kerberos-names {name}: {e}"))?;
    }
    Ok(KerberosServerConfig {
        kerberos_config: KerberosConfig::new(KdcResolution::KdcUrl(kdc), service.host.clone()),
        server_properties: properties,
    })
}

fn build_auth(service: &ServiceKey, allowed: AllowedUser, names: &[String], kdc: Option<&str>) -> Result<KerberosAuth> {
    Ok(KerberosAuth {
        config: build_config(service, names, kdc)?,
        authorizer: KerberosAuthorizer::new(move |client: &ClientPrincipal| {
            let ok = allowed.matches(client.components(), client.realm());
            let client = format!("{}@{}", client.components().join("/"), client.realm());
            if ok {
                info!(client, "Kerberos logon accepted");
                *ACCEPTED.lock().unwrap_or_else(PoisonError::into_inner) = Some(client);
            } else {
                warn!(
                    client,
                    %allowed,
                    "Kerberos logon refused: not the allowed user. If this is their account in Active Directory, \
                     allow it with --kerberos-user or in the settings"
                );
            }
            ok
        }),
    })
}

#[cfg(test)]
fn test_key(host: &str, realm: &str, key: &[u8]) -> ServiceKey {
    ServiceKey {
        host: host.to_owned(),
        realm: realm.to_owned(),
        key: Zeroizing::new(key.to_vec()),
        kvno: 1,
    }
}

/// The configuration of [`server_config`] from values instead of files.
#[cfg(test)]
pub fn test_config(host: &str, realm: &str, key: &[u8], kdc: &str) -> Result<KerberosServerConfig> {
    build_config(&test_key(host, realm, key), &[], Some(kdc))
}

/// The configuration of [`auth_from_keytab`] from values instead of files.
#[cfg(test)]
pub fn test_auth(host: &str, realm: &str, key: &[u8], user: &str, kdc: &str) -> Result<KerberosAuth> {
    build_auth(&test_key(host, realm, key), AllowedUser::parse(&format!("{user}@{realm}"))?, &[], Some(kdc))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counted(bytes: &[u8]) -> Vec<u8> {
        let mut out = u16::try_from(bytes.len()).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(bytes);
        out
    }

    fn entry(components: &[&str], enctype: u16, key: &[u8], kvno: u8, long_kvno: Option<u32>) -> Vec<u8> {
        let mut e = u16::try_from(components.len()).unwrap().to_be_bytes().to_vec();
        e.extend(counted(b"EXAMPLE.COM"));
        for c in components {
            e.extend(counted(c.as_bytes()));
        }
        e.extend([0, 0, 0, 1, 0, 0, 0, 0, kvno]);
        e.extend(enctype.to_be_bytes());
        e.extend(counted(key));
        if let Some(k) = long_kvno {
            e.extend(k.to_be_bytes());
        }
        let mut out = i32::try_from(e.len()).unwrap().to_be_bytes().to_vec();
        out.extend(e);
        out
    }

    fn keytab(entries: &[Vec<u8>]) -> Vec<u8> {
        [vec![5, 2], entries.concat()].concat()
    }

    #[test]
    fn picks_the_newest_aes256_termsrv_key() {
        let file = keytab(&[
            entry(&["TERMSRV", "mac.example.com"], 18, &[1; 32], 3, None),
            entry(&["TERMSRV", "mac.example.com"], 18, &[2; 32], 1, Some(257)),
            entry(&["TERMSRV", "mac.example.com"], 23, &[3; 16], 9, None),
            entry(&["host", "mac.example.com"], 18, &[4; 32], 9, None),
        ]);
        let key = ServiceKey::from_keytab(&file).unwrap();
        assert_eq!((key.host(), key.realm.as_str(), key.kvno), ("mac.example.com", "EXAMPLE.COM", 257));
        assert_eq!(key.key.as_slice(), [2; 32]);
    }

    #[test]
    fn skips_deleted_entries() {
        let mut file = vec![5, 2];
        file.extend((-3i32).to_be_bytes());
        file.extend([9, 9, 9]);
        file.extend(entry(&["TERMSRV", "mac"], 18, &[1; 32], 1, None));
        assert_eq!(ServiceKey::from_keytab(&file).unwrap().host(), "mac");
    }

    #[test]
    fn refuses_truncated_ambiguous_and_unusable_keytabs() {
        let good = keytab(&[entry(&["TERMSRV", "a"], 18, &[1; 32], 1, None)]);
        for len in 0..good.len() {
            assert!(ServiceKey::from_keytab(&good[..len]).is_err(), "{len}");
        }
        for file in [
            keytab(&[entry(&["TERMSRV", "a"], 18, &[1; 32], 1, None), entry(&["TERMSRV", "b"], 18, &[1; 32], 1, None)]),
            keytab(&[entry(&["TERMSRV", "a"], 23, &[1; 16], 1, None)]),
            keytab(&[entry(&["TERMSRV", "a"], 18, &[1; 16], 1, None)]),
        ] {
            assert!(ServiceKey::from_keytab(&file).is_err());
        }
    }

    #[test]
    fn allows_only_the_exact_user_and_realm() {
        let allowed = AllowedUser::parse("Alice@example.com").unwrap();
        let c = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert!(allowed.matches(&c(&["alice"]), "EXAMPLE.COM"));
        assert!(!allowed.matches(&c(&["alice", "admin"]), "EXAMPLE.COM"));
        assert!(!allowed.matches(&c(&["alice2"]), "EXAMPLE.COM"));
        assert!(!allowed.matches(&c(&["alice"]), "OTHER.COM"));
        assert!(!allowed.matches(&[], "EXAMPLE.COM"));
        for bad in ["alice", "@R", "a@", "a@b@c", "a/b@R", "D\\a@R", "a b@R"] {
            assert!(AllowedUser::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_the_platform_sso_account() {
        let account = platform_sso_account("AltSecurityIdentities:\n X509:<T>CN=x\n PlatformSSO:alice@example.com\n");
        assert_eq!(account.unwrap(), AllowedUser::parse("alice@example.com").unwrap());
        assert!(platform_sso_account("AltSecurityIdentities: X509:x").is_err());
        assert!(platform_sso_account("PlatformSSO:a@x PlatformSSO:b@x").is_err());
    }
}
