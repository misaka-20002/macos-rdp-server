//! A smart card in software, as far as macOS needs it to log someone in: a PIV card (NIST SP 800-73-4) with a P-256
//! key and certificate for logging in (slot 9A), and another for unlocking the keychain (slot 9D). Both keys work only
//! after the card's PIN was given.

use anyhow::{ensure, Context as _, Result};
use p256::ecdsa::signature::hazmat::PrehashSigner as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::elliptic_curve::sec1::ToSec1Point as _;
use p256::SecretKey;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

/// What the card says when it is powered on: protocol T=1 and nothing else.
pub const ATR: &[u8] = &[0x3B, 0x80, 0x01, 0x81];

const AID: &[u8] = &[0xA0, 0, 0, 3, 8, 0, 0, 0x10, 0, 1, 0];
/// The part of [`AID`] that every version of a PIV card has.
const AID_PREFIX: usize = 5;
const TRIES: u8 = 3;
const LOGIN_KEY: u8 = 0x9A;
const KEYCHAIN_KEY: u8 = 0x9D;
const P256: u8 = 0x11;
/// More than any command that the card knows, with room to spare.
const MAX_COMMAND: usize = 4096;

const OK: u16 = 0x9000;
const WRONG_LENGTH: u16 = 0x6700;
const NOT_VERIFIED: u16 = 0x6982;
const BLOCKED: u16 = 0x6983;
const WRONG_DATA: u16 = 0x6A80;
const NOT_FOUND: u16 = 0x6A82;
const WRONG_PARAMETERS: u16 = 0x6A86;
const NO_SUCH_REFERENCE: u16 = 0x6A88;
const UNKNOWN_COMMAND: u16 = 0x6D00;

/// What makes the card this card. It is kept between uses, because the account is paired with these keys.
pub struct Secrets {
    login: SecretKey,
    keychain: SecretKey,
    id: [u8; 16],
}

impl Secrets {
    pub const LENGTH: usize = 80;

    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() == Self::LENGTH, "a card has {} bytes, not {}", Self::LENGTH, bytes.len());
        Ok(Self {
            login: SecretKey::from_slice(&bytes[..32]).ok().context("not a key")?,
            keychain: SecretKey::from_slice(&bytes[32..64]).ok().context("not a key")?,
            id: bytes[64..].try_into()?,
        })
    }

    #[cfg(test)]
    pub fn to_bytes(&self) -> Vec<u8> {
        [&*self.login.to_bytes(), &*self.keychain.to_bytes(), &self.id].concat()
    }

    pub fn generate() -> Result<Zeroizing<Vec<u8>>> {
        let mut bytes = Zeroizing::new(vec![0; Self::LENGTH]);
        // A random number is outside the curve's order once in 2^32.
        for _ in 0..8 {
            getrandom::getrandom(&mut bytes).map_err(|e| anyhow::anyhow!("{e}"))?;
            if Self::from_bytes(&bytes).is_ok() {
                return Ok(bytes);
            }
        }
        anyhow::bail!("no random keys")
    }
}

/// Signs the card's certificates.
struct Signer {
    key: SigningKey,
    public: Vec<u8>,
}

impl rcgen::RemoteKeyPair for Signer {
    fn public_key(&self) -> &[u8] {
        &self.public
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        let signature: Signature =
            self.key.sign_prehash(&Sha256::digest(message)).map_err(|_| rcgen::Error::RemoteKeyError)?;
        Ok(signature.to_der().as_bytes().to_vec())
    }

    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

/// The certificate of `key`, signed with the key itself. It is the same every time.
fn certificate(key: &SecretKey, name: &str, id: &[u8], login: bool) -> Result<Vec<u8>> {
    use rcgen::{ExtendedKeyUsagePurpose, KeyUsagePurpose};

    let public = key.public_key().to_sec1_point(false).as_bytes().to_vec();
    let signer = rcgen::KeyPair::from_remote(Box::new(Signer { key: SigningKey::from(key), public }))?;
    let mut params = rcgen::CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params.distinguished_name.push(rcgen::DnType::CommonName, name);
    // Positive, and different for the two certificates.
    let serial: Vec<u8> = [&[if login { 1 } else { 2 }], id].concat();
    params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
    params.not_before = rcgen::date_time_ymd(2026, 1, 1);
    params.not_after = rcgen::date_time_ymd(2049, 12, 31);
    if login {
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        // Smart card logon, which some checks want beside the client's.
        let smart_card = ExtendedKeyUsagePurpose::Other(vec![1, 3, 6, 1, 4, 1, 311, 20, 2, 2]);
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth, smart_card];
    } else {
        params.key_usages = vec![KeyUsagePurpose::KeyAgreement];
    }
    Ok(params.self_signed(&signer)?.der().to_vec())
}

/// A command, or several that were chained, after its header.
struct Command {
    ins: u8,
    p1: u8,
    p2: u8,
    data: Zeroizing<Vec<u8>>,
    /// How much the reader takes in one answer.
    max: usize,
}

impl Command {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let [_, ins, p1, p2, body @ ..] = bytes else { return None };
        let length = |high: u8, low: u8| usize::from(u16::from_be_bytes([high, low]));
        let (data, max): (&[u8], usize) = match body {
            [] => (&[], 0),
            [le] => (&[], short(*le)),
            [0, high, low] => (&[], extended(length(*high, *low))),
            [0, high, low, rest @ ..] => match rest.split_at_checked(length(*high, *low))? {
                (data, []) => (data, 0),
                (data, [high, low]) => (data, extended(length(*high, *low))),
                _ => return None,
            },
            [lc, rest @ ..] => match rest.split_at_checked(usize::from(*lc))? {
                (data, []) => (data, 0),
                (data, [le]) => (data, short(*le)),
                _ => return None,
            },
        };
        Some(Self { ins: *ins, p1: *p1, p2: *p2, data: Zeroizing::new(data.to_vec()), max })
    }
}

fn short(le: u8) -> usize {
    match le {
        0 => 256,
        le => usize::from(le),
    }
}

fn extended(le: usize) -> usize {
    match le {
        0 => 65536,
        le => le,
    }
}

/// A tag, the length and the value.
fn tlv(tag: &[u8], value: &[u8]) -> Vec<u8> {
    let mut out = tag.to_vec();
    match value.len() {
        length @ 0..=0x7F => out.push(length as u8),
        length @ 0x80..=0xFF => out.extend([0x81, length as u8]),
        length => {
            out.push(0x82);
            out.extend((length as u16).to_be_bytes());
        }
    }
    out.extend(value);
    out
}

/// The next value with a tag of one byte, and what comes after it.
fn read_tlv(bytes: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (tag, length, rest) = match bytes {
        [tag, length @ 0..=0x7F, rest @ ..] => (tag, usize::from(*length), rest),
        [tag, 0x81, length, rest @ ..] => (tag, usize::from(*length), rest),
        [tag, 0x82, high, low, rest @ ..] => (tag, usize::from(u16::from_be_bytes([*high, *low])), rest),
        _ => return None,
    };
    let (value, rest) = rest.split_at_checked(length)?;
    Some((*tag, value, rest))
}

pub struct Card {
    secrets: Secrets,
    /// Filled up with 0xFF, as it comes in.
    pin: Zeroizing<[u8; 8]>,
    login_certificate: Vec<u8>,
    keychain_certificate: Vec<u8>,
    tries: u8,
    verified: bool,
    /// The certificate for logging in was read since the card was made.
    pub was_read: bool,
    /// The right PIN was given, and is still the right one.
    pub was_opened: bool,
    selected: bool,
    /// The parts of a chained command that have come.
    chained: Zeroizing<Vec<u8>>,
    /// The rest of an answer that was too long.
    rest: Vec<u8>,
}

fn padded(pin: &str) -> Result<Zeroizing<[u8; 8]>> {
    ensure!((6..=8).contains(&pin.len()) && pin.bytes().all(|b| b.is_ascii_digit()), "not a PIN");
    let mut padded = Zeroizing::new([0xFF; 8]);
    padded[..pin.len()].copy_from_slice(pin.as_bytes());
    Ok(padded)
}

impl Card {
    /// `name` is what macOS shows for the card. The PIN has six to eight digits.
    pub fn new(secrets: Secrets, name: &str, pin: &str) -> Result<Self> {
        Ok(Self {
            login_certificate: certificate(&secrets.login, name, &secrets.id, true)?,
            keychain_certificate: certificate(&secrets.keychain, name, &secrets.id, false)?,
            secrets,
            pin: padded(pin)?,
            tries: TRIES,
            verified: false,
            was_read: false,
            was_opened: false,
            selected: false,
            chained: Zeroizing::default(),
            rest: Vec::new(),
        })
    }

    /// Another PIN counts from now on, and what the last one opened is closed.
    pub fn change_pin(&mut self, pin: &str) -> Result<()> {
        self.pin = padded(pin)?;
        (self.tries, self.verified, self.was_opened) = (TRIES, false, false);
        Ok(())
    }

    /// How many wrong PINs there were since the last right one.
    pub fn refusals(&self) -> u8 {
        TRIES - self.tries
    }

    /// Powers the card on, or off. The tries that are left for the PIN stay.
    pub fn reset(&mut self) {
        self.verified = false;
        self.selected = false;
        self.chained.clear();
        self.rest.clear();
    }

    /// Answers a command APDU.
    pub fn command(&mut self, bytes: &[u8]) -> Vec<u8> {
        /// More parts follow.
        const CHAINED: u8 = 0x10;
        let Some(mut command) = Command::parse(bytes) else { return WRONG_LENGTH.to_be_bytes().to_vec() };
        if command.ins != 0xC0 {
            self.rest.clear();
            if self.chained.len() + command.data.len() > MAX_COMMAND {
                self.chained.clear();
                return WRONG_LENGTH.to_be_bytes().to_vec();
            }
            self.chained.extend_from_slice(&command.data);
            if bytes[0] & CHAINED != 0 {
                return OK.to_be_bytes().to_vec();
            }
            command.data = std::mem::take(&mut self.chained);
            match self.answer(&command) {
                Ok(answer) => self.rest = answer,
                Err(status) => return status.to_be_bytes().to_vec(),
            }
        }
        // As much of the answer as fits, and how much is left.
        let mut out: Vec<u8> = self.rest.drain(..command.max.min(self.rest.len())).collect();
        out.extend(match self.rest.len() {
            0 => OK.to_be_bytes(),
            left => [0x61, u8::try_from(left).unwrap_or(0)],
        });
        out
    }

    fn answer(&mut self, command: &Command) -> Result<Vec<u8>, u16> {
        match (command.ins, command.p1, command.p2) {
            (0xA4, 4, _) => {
                self.selected = command.data.len() >= AID_PREFIX && AID.starts_with(&command.data);
                self.verified = false;
                if !self.selected {
                    return Err(NOT_FOUND);
                }
                let authority = tlv(&[0x79], &tlv(&[0x4F], &AID[..AID_PREFIX]));
                Ok(tlv(&[0x61], &[tlv(&[0x4F], &AID[AID_PREFIX..]), authority].concat()))
            }
            _ if !self.selected => Err(UNKNOWN_COMMAND),
            (0xCB, 0x3F, 0xFF) => match read_tlv(&command.data) {
                Some((0x5C, tag, _)) => {
                    self.was_read |= tag == [0x5F, 0xC1, 5];
                    self.object(tag).ok_or(NOT_FOUND)
                }
                _ => Err(WRONG_DATA),
            },
            (0x20, p1, 0x80) => self.verify(p1, &command.data).map(|()| Vec::new()),
            (0x20, _, _) => Err(NO_SUCH_REFERENCE),
            (0x87, algorithm, key) => self.use_key(algorithm, key, &command.data),
            _ => Err(UNKNOWN_COMMAND),
        }
    }

    fn object(&self, tag: &[u8]) -> Option<Vec<u8>> {
        let id = &self.secrets.id;
        let certificate = |der: &[u8]| [tlv(&[0x70], der), vec![0x71, 1, 0, 0xFE, 0]].concat();
        let value = match tag {
            // What the PIN is good for. This one has a tag of its own.
            [0x7E] => return Some(tlv(&[0x7E], &[tlv(&[0x4F], AID), tlv(&[0x5F, 0x2F], &[0x40, 0])].concat())),
            // Card holder unique identifier. The first field is a number for cards outside the US government.
            [0x5F, 0xC1, 2] => {
                let agency = [
                    0xD4, 0xE7, 0x39, 0xDA, 0x73, 0x9C, 0xED, 0x39, 0xCE, 0x73, 0x9D, 0x83, 0x68, 0x58, 0x21, 0x08, 0x42,
                    0x10, 0x84, 0x21, 0xC8, 0x42, 0x10, 0xC3, 0xEB,
                ];
                [tlv(&[0x30], &agency), tlv(&[0x34], id), tlv(&[0x35], b"20491231"), vec![0x3E, 0, 0xFE, 0]].concat()
            }
            // Card capability container
            [0x5F, 0xC1, 7] => {
                let card = [&[0xA0, 0, 0, 1, 0x16, 0xFF, 2], &id[..14]].concat();
                let empty = [0xF7, 0xFA, 0xFB, 0xFC, 0xFD, 0xFE].map(|tag| [tag, 0]).concat();
                let versions = [0xF1, 1, 0x21, 0xF2, 1, 0x21, 0xF3, 0, 0xF4, 1, 0, 0xF5, 1, 0x10, 0xF6, 0];
                [tlv(&[0xF0], &card), versions.to_vec(), empty].concat()
            }
            [0x5F, 0xC1, 5] => certificate(&self.login_certificate),
            [0x5F, 0xC1, 0x0B] => certificate(&self.keychain_certificate),
            _ => return None,
        };
        Some(tlv(&[0x53], &value))
    }

    /// Checks the PIN, or without one says whether it was given.
    fn verify(&mut self, p1: u8, pin: &[u8]) -> Result<(), u16> {
        match (p1, pin) {
            (0xFF, []) => {
                self.verified = false;
                return Ok(());
            }
            (0, _) => {}
            _ => return Err(WRONG_PARAMETERS),
        }
        let left = |tries: u8| if tries == 0 { BLOCKED } else { 0x63C0 | u16::from(tries) };
        if pin.is_empty() {
            return if self.verified { Ok(()) } else { Err(left(self.tries)) };
        }
        self.verified = false;
        if self.tries == 0 {
            return Err(BLOCKED);
        }
        if pin.len() != self.pin.len() {
            return Err(WRONG_DATA);
        }
        // Every byte is looked at, so that the time doesn't tell how many were right.
        if pin.iter().zip(self.pin.iter()).fold(0, |difference, (a, b)| difference | (a ^ b)) != 0 {
            self.tries -= 1;
            return Err(left(self.tries));
        }
        self.tries = TRIES;
        self.verified = true;
        self.was_opened = true;
        Ok(())
    }

    /// Signs a hash with the key for logging in, or agrees on a secret with the one for the keychain.
    fn use_key(&self, algorithm: u8, key: u8, data: &[u8]) -> Result<Vec<u8>, u16> {
        const HASH: u8 = 0x81;
        const PEER: u8 = 0x85;
        if algorithm != P256 || !matches!(key, LOGIN_KEY | KEYCHAIN_KEY) {
            return Err(WRONG_PARAMETERS);
        }
        if !self.verified {
            return Err(NOT_VERIFIED);
        }
        let Some((0x7C, mut fields, _)) = read_tlv(data) else { return Err(WRONG_DATA) };
        let mut given = None;
        while let Some((tag, value, rest)) = read_tlv(fields) {
            if !value.is_empty() {
                given = Some((tag, value));
            }
            fields = rest;
        }
        let answer = match (key, given) {
            (LOGIN_KEY, Some((HASH, hash))) if hash.len() == 32 => {
                let signature: Signature =
                    SigningKey::from(&self.secrets.login).sign_prehash(hash).map_err(|_| WRONG_DATA)?;
                signature.to_der().as_bytes().to_vec()
            }
            (KEYCHAIN_KEY, Some((PEER, point))) => {
                let peer = p256::PublicKey::from_sec1_bytes(point).map_err(|_| WRONG_DATA)?;
                let secret = p256::ecdh::diffie_hellman(self.secrets.keychain.to_nonzero_scalar(), peer.as_affine());
                secret.raw_secret_bytes().to_vec()
            }
            _ => return Err(WRONG_DATA),
        };
        Ok(tlv(&[0x7C], &tlv(&[0x82], &answer)))
    }
}

#[cfg(test)]
mod tests {
    use p256::ecdsa::signature::hazmat::PrehashVerifier as _;

    use super::*;

    const PIN: &[u8] = b"\x00\x20\x00\x80\x08123456\xFF\xFF";

    fn card() -> Card {
        let mut card = Card::new(Secrets::from_bytes(&[7; 80]).unwrap(), "Alice", "123456").unwrap();
        assert_eq!(card.command(b"\x00\xCB\x3F\xFF\x03\x5C\x01\x7E\x00"), [0x6D, 0], "nothing before SELECT");
        let answer = card.command(b"\x00\xA4\x04\x00\x05\xA0\x00\x00\x03\x08\x00");
        assert_eq!(answer, b"\x61\x11\x4F\x06\x00\x00\x10\x00\x01\x00\x79\x07\x4F\x05\xA0\x00\x00\x03\x08\x90\x00");
        card
    }

    /// Reads an object with short commands, as over T=1 without extended lengths.
    fn read(card: &mut Card, tag: &[u8]) -> Vec<u8> {
        let mut command = vec![0, 0xCB, 0x3F, 0xFF, tag.len() as u8 + 2, 0x5C, tag.len() as u8];
        command.extend(tag);
        command.push(0);
        let mut out = card.command(&command);
        while out[out.len() - 2] == 0x61 {
            out.truncate(out.len() - 2);
            assert_eq!(out.len() % 256, 0);
            out.extend(card.command(b"\x00\xC0\x00\x00\x00"));
        }
        assert_eq!(out.split_off(out.len() - 2), [0x90, 0]);
        out
    }

    fn public_key(card: &mut Card, tag: &[u8]) -> (Vec<u8>, p256::PublicKey) {
        use der::Decode as _;
        let object = read(card, tag);
        let (0x53, inner, []) = read_tlv(&object).unwrap() else { panic!("not an object") };
        let (0x70, der, b"\x71\x01\x00\xFE\x00") = read_tlv(inner).unwrap() else { panic!("not a certificate") };
        let certificate = x509_cert::Certificate::from_der(der).unwrap();
        let bits = certificate.tbs_certificate.subject_public_key_info.subject_public_key;
        (der.to_vec(), p256::PublicKey::from_sec1_bytes(bits.raw_bytes()).unwrap())
    }

    #[test]
    fn the_login_key_signs_after_the_pin() {
        let mut card = card();
        let (der, public) = public_key(&mut card, &[0x5F, 0xC1, 5]);
        assert!(der.len() > 256, "read in parts");
        assert_eq!(public_key(&mut self::card(), &[0x5F, 0xC1, 5]).0, der, "the same every time");
        let sign = [b"\x00\x87\x11\x9A\x26\x7C\x24\x82\x00\x81\x20".as_slice(), &[5; 32], b"\x00"].concat();
        assert_eq!(card.command(&sign), [0x69, 0x82]);
        assert_eq!(card.command(b"\x00\x20\x00\x80"), [0x63, 0xC3]);
        assert_eq!((card.was_read, card.was_opened), (true, false));
        assert_eq!(card.command(PIN), [0x90, 0]);
        assert!(card.was_opened);
        assert_eq!(card.command(b"\x00\x20\x00\x80"), [0x90, 0]);
        let answer = card.command(&sign);
        let (answer, [0x90, 0]) = answer.split_at(answer.len() - 2) else { panic!("{answer:x?}") };
        let (0x7C, inner, []) = read_tlv(answer).unwrap() else { panic!("{answer:x?}") };
        let (0x82, signature, []) = read_tlv(inner).unwrap() else { panic!("{answer:x?}") };
        let signature = Signature::from_der(signature).unwrap();
        p256::ecdsa::VerifyingKey::from(&public).verify_prehash(&[5; 32], &signature).unwrap();
        // Another PIN closes the card without taking it out.
        card.change_pin("87654321").unwrap();
        assert!(!card.was_opened);
        assert_eq!(card.command(&sign), [0x69, 0x82]);
        assert_eq!(card.command(PIN), [0x63, 0xC2]);
        assert_eq!(card.command(b"\x00\x20\x00\x80\x0887654321"), [0x90, 0]);
        card.reset();
        card.command(b"\x00\xA4\x04\x00\x05\xA0\x00\x00\x03\x08\x00");
        assert_eq!(card.command(&sign), [0x69, 0x82]);
    }

    #[test]
    fn the_keychain_key_agrees_on_a_secret() {
        let mut card = card();
        let (_, public) = public_key(&mut card, &[0x5F, 0xC1, 0x0B]);
        assert_eq!(card.command(PIN), [0x90, 0]);
        let peer = SecretKey::from_slice(&[9; 32]).unwrap();
        let point = peer.public_key().to_sec1_point(false);
        // In two chained commands.
        let data = [b"\x7C\x45\x82\x00\x85\x41".as_slice(), point.as_bytes()].concat();
        assert_eq!(card.command(&[b"\x10\x87\x11\x9D\x14".as_slice(), &data[..20]].concat()), [0x90, 0]);
        let answer = card.command(&[b"\x00\x87\x11\x9D\x33".as_slice(), &data[20..], b"\x00"].concat());
        let expected = p256::ecdh::diffie_hellman(peer.to_nonzero_scalar(), public.as_affine());
        let expected = [b"\x7C\x22\x82\x20".as_slice(), expected.raw_secret_bytes().as_slice(), b"\x90\x00"].concat();
        assert_eq!(answer, expected);
        // Each key does its own thing only.
        assert_eq!(card.command(&[b"\x00\x87\x11\x9A\x47".as_slice(), &data, b"\x00"].concat()), [0x6A, 0x80]);
    }

    #[test]
    fn three_wrong_pins_block_the_card() {
        let mut card = card();
        let wrong = b"\x00\x20\x00\x80\x08123457\xFF\xFF";
        assert_eq!(card.command(wrong), [0x63, 0xC2]);
        assert_eq!(card.command(PIN), [0x90, 0]);
        assert_eq!(card.command(wrong), [0x63, 0xC2]);
        card.reset();
        card.command(b"\x00\xA4\x04\x00\x05\xA0\x00\x00\x03\x08\x00");
        assert_eq!(card.command(wrong), [0x63, 0xC1]);
        assert_eq!(card.command(wrong), [0x69, 0x83]);
        assert_eq!(card.command(PIN), [0x69, 0x83]);
    }

    #[test]
    fn commands_that_make_no_sense_are_refused() {
        let mut card = card();
        for (command, status) in [
            (b"".as_slice(), WRONG_LENGTH),
            (b"\x00\x20\x00", WRONG_LENGTH),
            (b"\x00\x20\x00\x80\x08123", WRONG_LENGTH),
            (b"\x00\xCB\x3F\xFF\x00\xFF\xFF\x5C", WRONG_LENGTH),
            (b"\x00\xCB\x3F\xFF\x02\x5C\x09\x00", WRONG_DATA),
            (b"\x00\xCB\x3F\xFF\x05\x5C\x03\x5F\xC1\x01\x00", NOT_FOUND),
            (b"\x00\x20\x00\x81\x00", NO_SUCH_REFERENCE),
            (b"\x00\xF8\x00\x00", UNKNOWN_COMMAND),
            (b"\x00\xA4\x04\x00\x05\xA0\x00\x00\x05\x27\x00", NOT_FOUND),
        ] {
            assert_eq!(card.command(command), status.to_be_bytes(), "{command:x?}");
        }
        assert!(Secrets::from_bytes(&[0; 80]).is_err());
        assert!(Secrets::from_bytes(&Secrets::generate().unwrap()).is_ok());
    }
}
