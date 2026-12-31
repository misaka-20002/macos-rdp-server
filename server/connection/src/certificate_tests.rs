use std::time::Duration;

use picky::pkcs12::{Pbes1Cipher, Pbes1Encryption, Pbes2Cipher, Pbes2Encryption, Pkcs12Encryption, Pkcs12HashAlgorithm, Pkcs12MacAlgorithmHmac, SafeContents};
use picky::x509::Cert;
use rcgen::{BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair};

use super::*;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

struct Authority {
    cert: rcgen::Certificate,
    key: KeyPair,
}

impl Authority {
    fn new(name: &str, by: Option<&Self>) -> Self {
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.distinguished_name.push(DnType::CommonName, name);
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        let cert = match by {
            Some(by) => params.signed_by(&key, &by.cert, &by.key),
            None => params.self_signed(&key),
        };
        Self { cert: cert.unwrap(), key }
    }

    fn signs(&self, change: impl FnOnce(&mut CertificateParams)) -> (rcgen::Certificate, KeyPair) {
        let mut params = CertificateParams::new(vec!["mac.example.com".to_owned()]).unwrap();
        params.distinguished_name.push(DnType::CommonName, "mac.example.com");
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        change(&mut params);
        let key = KeyPair::generate().unwrap();
        (params.signed_by(&key, &self.cert, &self.key).unwrap(), key)
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let folder = std::env::temp_dir().join(format!("certificate-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        Self(folder)
    }

    fn import(&self, password: &str, file: &[u8], keep: &[String]) -> Result<String, String> {
        let from = [password.as_bytes(), b"\n", file].concat();
        import(&self.0, from.as_slice(), keep, SystemTime::now()).map_err(|error| format!("{error:#}"))
    }

    fn files(&self) -> Vec<String> {
        let mut names = fs::read_dir(&self.0).unwrap().map(|file| file.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();
        names.sort();
        names
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pem(certs: &[&rcgen::Certificate], key: Option<&KeyPair>) -> Vec<u8> {
    let certs = certs.iter().map(|cert| cert.pem()).collect::<String>();
    (certs + &key.map(KeyPair::serialize_pem).unwrap_or_default()).into_bytes()
}

#[test]
fn a_chosen_certificate_is_used_with_its_chain_in_order() {
    let folder = Folder::new("chain");
    let root = Authority::new("Root", None);
    let issuer = Authority::new("Issuer", Some(&root));
    let (leaf, key) = issuer.signs(|_| {});
    let id = folder.import("", &pem(&[&root.cert, &leaf, &issuer.cert], Some(&key)), &[]).unwrap();
    let own = open(&folder.0, &id, SystemTime::now()).unwrap();
    assert_eq!(own.chain, [leaf.der().clone(), issuer.cert.der().clone()]);

    let tls = crate::tls::open(&folder.0, "mac.example.com", Some(&id)).unwrap();
    assert_eq!(tls.public_key, key.public_key_raw());
    assert!(tls.certificate.chosen && tls.certificate.trouble.is_none());
    assert_eq!((tls.certificate.names, tls.certificate.issuer), (vec!["mac.example.com".to_owned()], "CN=Issuer".to_owned()));
    assert!(tls.certificate.sha256.starts_with(&id));
    assert!(!folder.0.join("key.pem").exists(), "it needs no other one");
}

#[test]
fn without_the_chosen_one_the_mac_s_own_is_used() {
    let folder = Folder::new("fallback");
    let (leaf, key) = Authority::new("Root", None).signs(|_| {});
    let id = folder.import("", &pem(&[&leaf], Some(&key)), &[]).unwrap();
    fs::write(file(&folder.0, &id), "nothing").unwrap();
    for id in [id.as_str(), "0123456789abcdef", "../../etc/passwd"] {
        let tls = crate::tls::open(&folder.0, "mac.example.com", Some(id)).unwrap();
        assert!(!tls.certificate.chosen && tls.certificate.trouble.is_some());
        assert_ne!(tls.public_key, key.public_key_raw());
    }
}

#[test]
fn the_ones_that_are_needed_no_more_go() {
    let folder = Folder::new("old");
    let root = Authority::new("Root", None);
    let ids = [(); 3].map(|()| {
        let (leaf, key) = root.signs(|_| {});
        pem(&[&leaf], Some(&key))
    });
    let first = folder.import("", &ids[0], &[]).unwrap();
    let second = folder.import("", &ids[1], &[first.clone()]).unwrap();
    assert_eq!(folder.files().len(), 2);
    let third = folder.import("", &ids[2], &[second.clone()]).unwrap();
    let mut left = [second, third].map(|id| format!("own-{id}.pem"));
    left.sort();
    assert_eq!(folder.files(), left);
}

#[test]
fn what_clients_would_not_take_is_refused() {
    let folder = Folder::new("refused");
    let root = Authority::new("Root", None);
    let now = SystemTime::now();
    let refused = |why: &str, file: &[u8]| {
        let error = folder.import("", file, &[]).unwrap_err();
        assert!(error.contains(why), "{error}");
    };
    let (leaf, key) = root.signs(|params| params.not_after = (now - DAY).into());
    refused("has expired", &pem(&[&leaf], Some(&key)));
    let (leaf, key) = root.signs(|params| params.not_before = (now + DAY).into());
    refused("isn't valid yet", &pem(&[&leaf], Some(&key)));
    let (leaf, key) = root.signs(|params| params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth]);
    refused("isn't for servers", &pem(&[&leaf], Some(&key)));
    let (leaf, other) = (root.signs(|_| {}).0, KeyPair::generate().unwrap());
    refused("doesn't belong", &pem(&[&leaf], Some(&other)));
    refused("comes without its key", &pem(&[&leaf], None));
    refused("no certificate", &pem(&[], Some(&other)));
    refused("isn't a certificate", b"something else");
    refused("too large", &vec![0; LARGEST as usize]);
    assert!(!folder.0.exists() || folder.files().is_empty());
}

#[test]
fn a_certificate_can_be_requested_and_renewed() {
    let folder = Folder::new("request");
    let names = ["mac.example.com", "other.example.com"].map(str::to_owned);
    let asked = request(&folder.0, &names).unwrap();
    let root = Authority::new("Root", None);
    // The key stays the same until there is an answer.
    let key = KeyPair::from_pem(&fs::read_to_string(request_file(&folder.0)).unwrap()).unwrap();
    let again = request(&folder.0, &names).unwrap();
    assert_eq!(key.serialize_pem().trim(), fs::read_to_string(request_file(&folder.0)).unwrap().replace("\r\n", "\n").trim());
    for asked in [asked, again] {
        assert!(asked.starts_with("-----BEGIN CERTIFICATE REQUEST-----"));
    }
    let answer = || CertificateParams::new(names.to_vec()).unwrap().signed_by(&key, &root.cert, &root.key).unwrap();
    // One that isn't for this Mac's key.
    assert!(folder.import("", root.signs(|_| {}).0.der(), &[]).unwrap_err().contains("doesn't belong"));
    let first = folder.import("", answer().der(), &[]).unwrap();
    assert_eq!(folder.files(), [format!("own-{first}.pem")]);
    assert_eq!(open(&folder.0, &first, SystemTime::now()).unwrap().chain.len(), 1);
    // Another one for the same key, while the first is in use.
    let second = folder.import("", answer().pem().as_bytes(), &[first.clone()]).unwrap();
    assert_ne!(first, second);
    assert_eq!(folder.files().len(), 2);
}

#[test]
fn a_file_from_windows_is_read() {
    let root = Authority::new("Root", None);
    let key = PrivateKey::generate_rsa(RSA_BITS).unwrap();
    let same = KeyPair::from_pem(&key.to_pem_str().unwrap()).unwrap();
    let leaf = CertificateParams::new(vec!["mac.example.com".to_owned()]).unwrap().signed_by(&same, &root.cert, &root.key).unwrap();
    // What it writes with "TripleDES-SHA1" and with "AES256-SHA256".
    let kinds: [fn(&mut Pkcs12CryptoContext) -> Pkcs12Encryption; 2] = [
        |context| Pkcs12Encryption::new_pbes1(Pbes1Encryption::new(Pbes1Cipher::ShaAnd3Key3DesCbc), context),
        |context| Pkcs12Encryption::new_pbes2(Pbes2Encryption::new(Pbes2Cipher::Aes256Cbc, Pkcs12HashAlgorithm::Sha256), context),
    ];
    for (at, encryption) in kinds.into_iter().enumerate() {
        let folder = Folder::new(&format!("windows-{at}"));
        let password = "Käse 1'\"$";
        let mut context = Pkcs12CryptoContext::new_with_password(password).unwrap();
        let kind = encryption(&mut context);
        let secret = SafeBag::new_encrypted_key(key.clone(), Vec::new(), kind, &context).unwrap();
        let certs = [&leaf, &root.cert].map(|cert| SafeBag::new_certificate(Cert::from_der(cert.der()).unwrap(), Vec::new()).unwrap());
        let kind = encryption(&mut context);
        let contents = vec![SafeContents::new(vec![secret]), SafeContents::new_encrypted(certs.into(), kind, &context).unwrap()];
        let pfx = Pfx::new_with_hmac(contents, Pkcs12MacAlgorithmHmac::new(Pkcs12HashAlgorithm::Sha1), &mut context).unwrap();
        let bytes = pfx.to_der().unwrap();
        assert!(folder.import("wrong", &bytes, &[]).unwrap_err().contains("password"));
        assert!(folder.import("", &bytes, &[]).unwrap_err().contains("password"));
        let id = folder.import(password, &bytes, &[]).unwrap();
        assert_eq!(open(&folder.0, &id, SystemTime::now()).unwrap().chain, [leaf.der().clone()]);
    }
}
