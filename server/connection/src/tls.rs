//! The certificate: one that the administrator chose, or one of this Mac's own, made at the first start and renewed
//! before it ends.

use std::fs;
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;
use x509_cert::der::Decode as _;

use crate::certificate::{self, Own};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Less than macOS takes at most (825 days).
const LASTS: Duration = Duration::from_secs(730 * 24 * 60 * 60);
/// It is renewed at the first start in its last days.
const RENEW: Duration = Duration::from_secs(120 * 24 * 60 * 60);

/// Whether the certificate is good for long enough.
fn is_good(file: &Path, now: SystemTime) -> bool {
    let end = || {
        let cert = rustls_pemfile::certs(&mut fs::read(file).ok()?.as_slice()).next()?.ok()?;
        Some(x509_cert::Certificate::from_der(&cert).ok()?.tbs_certificate.validity.not_after.to_system_time())
    };
    end().is_some_and(|end| end > now + RENEW)
}

/// Writes all of it or nothing, for this account alone.
pub fn write(file: &Path, text: &str) -> Result<()> {
    let new = file.with_extension("new");
    let mut to = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
    to.write_all(text.as_bytes())?;
    to.sync_all()?;
    Ok(fs::rename(new, file)?)
}

/// Makes the certificate, or a new one for the same key.
fn make(cert_file: &Path, key_file: &Path, name: &str, now: SystemTime) -> Result<()> {
    let key = match fs::read_to_string(key_file) {
        Ok(pem) => rcgen::KeyPair::from_pem(&pem).context("the key in key.pem")?,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let key = rcgen::KeyPair::generate()?;
            write(key_file, &key.serialize_pem())?;
            key
        }
        Err(error) => return Err(error).context("reading key.pem"),
    };
    let mut params = rcgen::CertificateParams::new(vec![name.to_owned()])?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(rcgen::DnType::CommonName, name);
    (params.not_before, params.not_after) = ((now - DAY).into(), (now + LASTS).into());
    write(cert_file, &params.self_signed(&key)?.pem())
}

pub struct Tls {
    pub acceptor: TlsAcceptor,
    /// CredSSP binds the logon to it.
    pub public_key: Vec<u8>,
    pub certificate: link::check::Certificate,
}

/// `chosen` is the certificate that the administrator chose. If it can't be used, this Mac's own takes its place, because
/// nobody could repair that from afar.
pub fn open(folder: &Path, name: &str, chosen: Option<&str>) -> Result<Tls> {
    let (own, trouble) = match chosen.map(|id| certificate::open(folder, id, SystemTime::now())) {
        Some(Ok(own)) => (own, None),
        Some(Err(error)) => {
            let error = format!("{error:#}");
            tracing::warn!(error, "the chosen certificate can't be used; taking this Mac's own");
            (self_signed(folder, name)?, Some(error))
        }
        None => (self_signed(folder, name)?, None),
    };
    let leaf = own.chain.first().context("no certificate in cert.pem")?.clone();
    let shown = certificate::describe(&leaf, chosen.is_some() && trouble.is_none(), trouble)?;
    let parsed = x509_cert::Certificate::from_der(&leaf)?;
    let public_key = parsed.tbs_certificate.subject_public_key_info.subject_public_key.raw_bytes().to_vec();
    let config = ServerConfig::builder().with_no_client_auth().with_single_cert(own.chain, own.key)?;
    Ok(Tls { acceptor: TlsAcceptor::from(Arc::new(config)), public_key, certificate: shown })
}

fn self_signed(folder: &Path, name: &str) -> Result<Own> {
    let (cert_file, key_file) = (folder.join("cert.pem"), folder.join("key.pem"));
    let now = SystemTime::now();
    if !key_file.exists() || !is_good(&cert_file, now) {
        fs::create_dir_all(folder)?;
        tracing::info!("making a certificate");
        make(&cert_file, &key_file, name, now)?;
    }
    let chain = rustls_pemfile::certs(&mut fs::read(&cert_file)?.as_slice()).collect::<Result<Vec<_>, _>>()?;
    let key = rustls_pemfile::private_key(&mut fs::read(&key_file)?.as_slice())?.context("no key in key.pem")?;
    Ok(Own { chain, key })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_certificate_keeps_the_key() {
        let folder = std::env::temp_dir().join(format!("tls-test-{}", std::process::id()));
        let cert = folder.join("cert.pem");
        let key = open(&folder, "mac", None).unwrap().public_key;
        let first = fs::read(&cert).unwrap();
        open(&folder, "mac", None).unwrap();
        assert_eq!(fs::read(&cert).unwrap(), first, "it is good for long");
        // One that ends in a month.
        make(&cert, &folder.join("key.pem"), "mac", SystemTime::now() - LASTS + 30 * DAY).unwrap();
        let old = fs::read(&cert).unwrap();
        assert_eq!(open(&folder, "mac", None).unwrap().public_key, key);
        assert_ne!(fs::read(&cert).unwrap(), old);
        assert!(is_good(&cert, SystemTime::now()));
        fs::remove_dir_all(folder).unwrap();
    }
}
