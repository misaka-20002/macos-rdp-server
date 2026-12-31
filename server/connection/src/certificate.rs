//! A certificate that the administrator chose, instead of the one that this Mac signed itself (`tls`): from a PKCS#12
//! file, or one that was issued for a request from here, whose key never leaves this Mac.
//!
//! Each one is a file of its own, named after its fingerprint, so that an update that doesn't work can go back to the one
//! before. Which one is used is for `service.sh` to say.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::{bail, ensure, Context as _, Result};
use link::check::Certificate as Shown;
use picky::key::PrivateKey;
use picky::pem::Pem;
use picky::pkcs12::{Pfx, Pkcs12CryptoContext, Pkcs12Error, SafeBag, SafeBagKind, SafeContentsKind};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use x509_cert::der::{Decode as _, Encode as _};
use x509_cert::ext::pkix::name::GeneralName;
use x509_cert::ext::pkix::{ExtendedKeyUsage, SubjectAltName};
use x509_cert::Certificate;

use crate::tls::write;

/// Certificate authorities of Windows refuse shorter ones, and most of them other kinds.
const RSA_BITS: usize = 2048;
/// Much more than any certificate with its chain.
const LARGEST: u64 = 1 << 20;
/// Server Authentication, Remote Desktop Authentication, and any.
const PURPOSES: [&str; 3] = ["1.3.6.1.5.5.7.3.1", "1.3.6.1.4.1.311.54.1.2", "2.5.29.37.0"];

/// A certificate with its key, and the ones that signed it.
#[derive(Debug)]
pub struct Own {
    /// The first one is for this Mac.
    pub chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
}

fn file(folder: &Path, id: &str) -> PathBuf {
    folder.join(format!("own-{id}.pem"))
}

fn request_file(folder: &Path) -> PathBuf {
    folder.join("request.pem")
}

/// The one that was chosen, if it can be used now.
pub fn open(folder: &Path, id: &str, now: SystemTime) -> Result<Own> {
    ensure!(id.len() == 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()), "not the name of a certificate");
    let pem = fs::read(file(folder, id)).context("reading the certificate")?;
    let chain = rustls_pemfile::certs(&mut pem.as_slice()).collect::<Result<Vec<_>, _>>()?;
    let key = rustls_pemfile::private_key(&mut pem.as_slice())?.context("it has no key")?;
    is_valid(chain.first().context("there is no certificate")?, now)?;
    Ok(Own { chain, key })
}

fn is_valid(der: &[u8], now: SystemTime) -> Result<()> {
    let validity = Certificate::from_der(der)?.tbs_certificate.validity;
    ensure!(now < validity.not_after.to_system_time(), "the certificate has expired");
    ensure!(now >= validity.not_before.to_system_time(), "the certificate isn't valid yet");
    Ok(())
}

/// Makes the certificate in `from` one that can be used, and says what it is called. The first line of `from` is the
/// password of a PKCS#12 file. The ones in `keep` stay, others go.
pub fn import(folder: &Path, from: impl Read, keep: &[String], now: SystemTime) -> Result<String> {
    let mut bytes = Vec::new();
    from.take(LARGEST + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LARGEST, "the file is too large for a certificate");
    let line = bytes.iter().position(|&byte| byte == b'\n').context("there is no password line")?;
    let password = std::str::from_utf8(&bytes[..line]).context("the password isn't text")?;
    let (certs, key) = parse(&bytes[line + 1..], password)?;
    let keys = key.map_or_else(|| known_keys(folder), |key| Ok(vec![key]))?;
    let own = arrange(certs, &keys)?;
    let leaf = &own.chain[0];
    is_valid(leaf, now)?;
    is_for_servers(leaf)?;
    // That TLS can use it.
    rustls::ServerConfig::builder().with_no_client_auth().with_single_cert(own.chain.clone(), own.key.clone_key())?;

    let id = hex(&Sha256::digest(leaf)[..8]);
    let key = Pem::new("PRIVATE KEY", own.key.secret_der()).to_string();
    let chain = own.chain.iter().map(|cert| Pem::new("CERTIFICATE", cert.as_ref()).to_string() + "\n").collect::<String>();
    fs::create_dir_all(folder)?;
    write(&file(folder, &id), &format!("{chain}{key}\n"))?;
    for old in own_files(folder)? {
        if old != file(folder, &id) && !keep.iter().any(|keep| old == file(folder, keep)) {
            fs::remove_file(old)?;
        }
    }
    // The answer to the request, if it was one.
    let request = request_file(folder);
    if read_key(&request).is_ok_and(|asked| asked.secret_der() == own.key.secret_der()) {
        fs::remove_file(request)?;
    }
    Ok(id)
}

fn own_files(folder: &Path) -> Result<Vec<PathBuf>> {
    let files = fs::read_dir(folder)?.map(|entry| Ok(entry?.path())).collect::<std::io::Result<Vec<_>>>()?;
    let is_own = |path: &PathBuf| {
        path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("own-") && name.ends_with(".pem"))
    };
    Ok(files.into_iter().filter(is_own).collect())
}

fn read_key(file: &Path) -> Result<PrivateKeyDer<'static>> {
    rustls_pemfile::private_key(&mut fs::read(file)?.as_slice())?.context("there is no key")
}

/// Those that a certificate without a key can belong to: the one of the request, and of a certificate that is renewed.
fn known_keys(folder: &Path) -> Result<Vec<PrivateKeyDer<'static>>> {
    let files = if folder.is_dir() { own_files(folder)? } else { Vec::new() };
    let keys = std::iter::once(request_file(folder)).chain(files).filter_map(|file| read_key(&file).ok()).collect::<Vec<_>>();
    ensure!(!keys.is_empty(), "the certificate comes without its key, and there is no request from this Mac");
    Ok(keys)
}

type Parsed = (Vec<CertificateDer<'static>>, Option<PrivateKeyDer<'static>>);

fn parse(bytes: &[u8], password: &str) -> Result<Parsed> {
    if bytes.windows(11).any(|part| part == b"-----BEGIN ") {
        ensure!(
            !bytes.windows(21).any(|part| part == b"ENCRYPTED PRIVATE KEY"),
            "the key in this file is encrypted: use a PKCS#12 file (.pfx or .p12) instead"
        );
        let certs = rustls_pemfile::certs(&mut &*bytes).collect::<Result<Vec<_>, _>>()?;
        let key = rustls_pemfile::private_key(&mut &*bytes)?;
        ensure!(!certs.is_empty(), "there is no certificate in this file");
        return Ok((certs, key));
    }
    if Certificate::from_der(bytes).is_ok() {
        return Ok((vec![bytes.to_vec().into()], None));
    }
    from_pkcs12(bytes, password)
}

fn from_pkcs12(bytes: &[u8], password: &str) -> Result<Parsed> {
    let mut opened = Pfx::from_der(bytes, &Pkcs12CryptoContext::new_with_password(password)?, &Default::default());
    if password.is_empty() && opened.is_err() {
        // There are two ways to have none.
        opened = Pfx::from_der(bytes, &Pkcs12CryptoContext::new_without_password()?, &Default::default());
    }
    let pfx = match opened {
        Ok(pfx) => pfx,
        Err(Pkcs12Error::Asn1Der(_)) => bail!("this isn't a certificate, nor a PKCS#12 file"),
        Err(Pkcs12Error::Mac(_)) => bail!("the password of the file is wrong"),
        Err(error) => return Err(error).context("reading the PKCS#12 file"),
    };
    let (mut certs, mut keys) = (Vec::new(), Vec::new());
    for contents in pfx.safe_contents() {
        if let SafeContentsKind::SafeBags(bags) | SafeContentsKind::EncryptedSafeBags { safe_bags: bags, .. } = contents.kind() {
            unpack(bags, &mut certs, &mut keys)?;
        }
    }
    ensure!(!certs.is_empty(), "there is no certificate in this file");
    ensure!(keys.len() <= 1, "there are several keys in this file");
    // Without one, it was exported without it.
    let key = keys.pop().context("the file has no key: export the certificate again, with its private key")?;
    Ok((certs, Some(PrivatePkcs8KeyDer::from(key.to_pkcs8()?).into())))
}

fn unpack(bags: &[SafeBag], certs: &mut Vec<CertificateDer<'static>>, keys: &mut Vec<PrivateKey>) -> Result<()> {
    for bag in bags {
        match bag.kind() {
            SafeBagKind::PrivateKey(key) | SafeBagKind::EncryptedPrivateKey { key, .. } => keys.push(key.clone()),
            SafeBagKind::Certificate(cert) => certs.push(cert.to_der()?.into()),
            SafeBagKind::Nested(bags) => unpack(bags, certs, keys)?,
            SafeBagKind::Secret(_) | SafeBagKind::Unknown => {}
        }
    }
    Ok(())
}

/// The one that one of the keys belongs to, then the one that signed it, and so on. Clients have the last one already.
fn arrange(certs: Vec<CertificateDer<'static>>, keys: &[PrivateKeyDer<'static>]) -> Result<Own> {
    let mut rest = certs
        .into_iter()
        .map(|der| Ok((Certificate::from_der(&der).context("reading the certificate")?.tbs_certificate, der)))
        .collect::<Result<Vec<_>>>()?;
    let mut found = None;
    for key in keys {
        let signer = rustls::crypto::aws_lc_rs::sign::any_supported_type(key).context("this kind of key can't be used")?;
        let public = signer.public_key().context("this kind of key can't be used")?;
        for (at, (cert, _)) in rest.iter().enumerate() {
            if cert.subject_public_key_info.to_der()? == public.as_ref() {
                found = Some((at, key.clone_key()));
            }
        }
    }
    let (at, key) = found.context("the key doesn't belong to the certificate")?;
    let (mut last, der) = rest.swap_remove(at);
    let mut chain = vec![der];
    while let Some(at) = rest.iter().position(|(cert, _)| cert.subject == last.issuer && cert.subject != cert.issuer) {
        let (cert, der) = rest.swap_remove(at);
        (last, _) = (cert, chain.push(der));
    }
    Ok(Own { chain, key })
}

fn is_for_servers(der: &[u8]) -> Result<()> {
    let cert = Certificate::from_der(der)?.tbs_certificate;
    if let Some((_, purposes)) = cert.get::<ExtendedKeyUsage>()? {
        ensure!(
            purposes.0.iter().any(|purpose| PURPOSES.contains(&purpose.to_string().as_str())),
            "the certificate isn't for servers: it needs the purpose Server Authentication"
        );
    }
    Ok(())
}

/// A request for a certificate with these names, as PEM. The same key serves until there is an answer.
pub fn request(folder: &Path, names: &[String]) -> Result<String> {
    let name = names.first().context("this Mac has no name for clients yet")?;
    let file = request_file(folder);
    if read_key(&file).is_err() {
        fs::create_dir_all(folder)?;
        write(&file, &(PrivateKey::generate_rsa(RSA_BITS)?.to_pem_str()? + "\n"))?;
    }
    let key = rcgen::KeyPair::from_pem(&fs::read_to_string(file)?)?;
    let mut params = rcgen::CertificateParams::new(names)?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(rcgen::DnType::CommonName, name);
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    Ok(params.serialize_request(&key)?.pem()?)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// For the check of the whole setup. `trouble` is why the chosen one isn't used.
pub fn describe(der: &[u8], chosen: bool, trouble: Option<String>) -> Result<Shown> {
    let cert = Certificate::from_der(der)?.tbs_certificate;
    let mut names = Vec::new();
    if let Some((_, others)) = cert.get::<SubjectAltName>()? {
        names.extend(others.0.into_iter().filter_map(|name| match name {
            GeneralName::DnsName(name) => Some(name.to_string()),
            _ => None,
        }));
    }
    let until = cert.validity.not_after;
    Ok(Shown {
        chosen,
        names,
        issuer: cert.issuer.to_string(),
        until: until.to_unix_duration().as_secs(),
        sha1: hex(&Sha1::digest(der)),
        sha256: hex(&Sha256::digest(der)),
        trouble,
    })
}

#[cfg(test)]
#[path = "certificate_tests.rs"]
mod tests;
