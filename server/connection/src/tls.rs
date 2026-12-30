//! The certificate, made at the first start, and renewed before it ends.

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
fn write(file: &Path, text: &str) -> Result<()> {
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

/// With the public key, which CredSSP binds the logon to.
pub fn acceptor(folder: &Path, name: &str) -> Result<(TlsAcceptor, Vec<u8>)> {
    let (cert_file, key_file) = (folder.join("cert.pem"), folder.join("key.pem"));
    let now = SystemTime::now();
    if !key_file.exists() || !is_good(&cert_file, now) {
        fs::create_dir_all(folder)?;
        tracing::info!("making a certificate");
        make(&cert_file, &key_file, name, now)?;
    }
    let certs = rustls_pemfile::certs(&mut fs::read(&cert_file)?.as_slice()).collect::<Result<Vec<_>, _>>()?;
    let key = rustls_pemfile::private_key(&mut fs::read(&key_file)?.as_slice())?.context("no key in key.pem")?;
    let parsed = x509_cert::Certificate::from_der(certs.first().context("no certificate in cert.pem")?)?;
    let public_key = parsed.tbs_certificate.subject_public_key_info.subject_public_key.raw_bytes().to_vec();
    let config = ServerConfig::builder().with_no_client_auth().with_single_cert(certs, key)?;
    Ok((TlsAcceptor::from(Arc::new(config)), public_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_certificate_keeps_the_key() {
        let folder = std::env::temp_dir().join(format!("tls-test-{}", std::process::id()));
        let cert = folder.join("cert.pem");
        let (_, key) = acceptor(&folder, "mac").unwrap();
        let first = fs::read(&cert).unwrap();
        acceptor(&folder, "mac").unwrap();
        assert_eq!(fs::read(&cert).unwrap(), first, "it is good for long");
        // One that ends in a month.
        make(&cert, &folder.join("key.pem"), "mac", SystemTime::now() - LASTS + 30 * DAY).unwrap();
        let old = fs::read(&cert).unwrap();
        assert_eq!(acceptor(&folder, "mac").unwrap().1, key);
        assert_ne!(fs::read(&cert).unwrap(), old);
        assert!(is_good(&cert, SystemTime::now()));
        fs::remove_dir_all(folder).unwrap();
    }
}
