//! The certificate, made at the first start.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use rustls::ServerConfig;
use tokio_rustls::TlsAcceptor;
use x509_cert::der::Decode as _;

/// With the public key, which CredSSP binds the logon to.
pub fn acceptor(folder: &Path, name: &str) -> Result<(TlsAcceptor, Vec<u8>)> {
    let (cert_file, key_file) = (folder.join("cert.pem"), folder.join("key.pem"));
    if !cert_file.exists() || !key_file.exists() {
        fs::create_dir_all(folder)?;
        let mut params = rcgen::CertificateParams::new(vec![name.to_owned()])?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(rcgen::DnType::CommonName, name);
        let now = time::OffsetDateTime::now_utc();
        params.not_before = now - time::Duration::days(1);
        params.not_after = now + time::Duration::days(365);
        let key = rcgen::KeyPair::generate()?;
        let cert = params.self_signed(&key)?;
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&key_file)?
            .write_all(key.serialize_pem().as_bytes())?;
        fs::write(&cert_file, cert.pem())?;
    }
    let certs = rustls_pemfile::certs(&mut fs::read(&cert_file)?.as_slice()).collect::<Result<Vec<_>, _>>()?;
    let key = rustls_pemfile::private_key(&mut fs::read(&key_file)?.as_slice())?.context("no key in key.pem")?;
    let parsed = x509_cert::Certificate::from_der(certs.first().context("no certificate in cert.pem")?)?;
    let public_key = parsed.tbs_certificate.subject_public_key_info.subject_public_key.raw_bytes().to_vec();
    let config = ServerConfig::builder().with_no_client_auth().with_single_cert(certs, key)?;
    Ok((TlsAcceptor::from(Arc::new(config)), public_key))
}
