//! iTerm2's signed script archive (`.its`): its chunk format, the header, metadata and signature
//! rules (`SignedArchive/SIGArchive*.m`), and what the importer says about it. Pure: the
//! certificate chain and the RSA signature are checked by a `Verifier` (`sigarchive_win`).
//! The file is untrusted input: every length is checked arithmetic, nothing allocates from a
//! length the file claims, and nothing is unpacked here.

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use sha2::{Digest, Sha256};

/// The header chunk's text (`SIGArchiveHeaderMagicString`).
pub const MAGIC: &str = "signed-archive";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Header = 0,
    Payload = 1,
    Metadata = 2,
    Signature = 3,
    Certificate = 4,
    Signature2 = 5,
}

/// One chunk: its tag, where its payload starts and how long that is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk {
    pub tag: i64,
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parsed {
    /// The payload zip: offset and length in the file.
    pub payload: (u64, u64),
    /// Every certificate chunk, leaf first.
    pub certificates: Vec<Vec<u8>>,
    pub signature2: Vec<u8>,
    /// The bytes signature2 signs: from the start through the chunk before it.
    pub signed_len: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigError {
    NoHeader,
    MalformedHeader,
    NoMetadata,
    MalformedMetadata,
    VersionTooNew,
    DeprecatedOldVersion,
    UnsupportedAlgorithm,
    NoCertificate,
    MalformedCertificate,
    NoSignature,
    NoPayload,
    SignatureDoesNotMatchPayload,
    TrustFailed,
    InputFileMalformed,
    IoRead,
    /// A passphrase-encrypted archive is opened with `decrypt`, never verified as a script.
    Encrypted,
}

pub const CORRUPT: &str = "This script archive is corrupt and cannot be installed.";
pub const NOT_VALID: &str = "This is not a valid Termurion script archive.";
pub const CONFIRM_HEADING: &str = "Confirm Installation";
pub const REVEAL_CONTENTS: &str = "Reveal Contents";
pub const CERT_NIL: &str = "Could not find certificate after verification (nil data)";
pub const CERT_BAD: &str = "Could not find certificate after verification (bad data)";

/// The most an `.its` file may weigh (Decision).
pub const MAX_FILE: u64 = 256 << 20;

pub trait Verifier {
    /// Checks the chain of `certs` (leaf first) and `signature` over `digest` with the leaf's key;
    /// the leaf's common name on success.
    fn verify(&self, certs: &[Vec<u8>], digest: &[u8; 32], signature: &[u8]) -> Result<Option<String>, SigError>;
    /// Checks the chain of `certs` (leaf first) and `signature` over `signed_bytes` (whose SHA-256
    /// is `digest`) with the leaf's key; defaults to forwarding to `verify`.
    fn verify_bytes(&self, certs: &[Vec<u8>], _signed_bytes: &[u8], digest: &[u8; 32], signature: &[u8]) -> Result<Option<String>, SigError> {
        self.verify(certs, digest, signature)
    }
    /// The common name of the DER certificate's issuer, for the confirmation (None when unknown).
    fn issuer(&self, _cert: &[u8]) -> Option<String> {
        None
    }
}

impl SigError {
    /// iTerm2's text for the error (`SE:48-97`) and a final period.
    pub fn text(self) -> String {
        let t = match self {
            SigError::NoCertificate => "No certificate found",
            SigError::NoMetadata => "No metadata found",
            SigError::NoSignature => "No signature found",
            SigError::NoPayload => "No payload found",
            SigError::NoHeader => "No header found",
            SigError::VersionTooNew => "This file is from a newer version of this app and cannot be loaded. Please upgrade and try again",
            SigError::MalformedMetadata => "Metadata chunk malformed",
            SigError::DeprecatedOldVersion => "This file is in an older format that is no longer supported because its authenticity cannot be guaranteed. It cannot be opened by this version of the app",
            SigError::MalformedHeader => "Header chunk malformed",
            SigError::UnsupportedAlgorithm => "Unsupported algorithm",
            SigError::InputFileMalformed => "Input file malformed",
            SigError::MalformedCertificate => "Malformed certificate",
            SigError::TrustFailed => "Trust chain verification failed",
            SigError::SignatureDoesNotMatchPayload => "Signature does not match payload",
            SigError::IoRead => "Error reading source file",
            SigError::Encrypted => "The archive is encrypted",
        };
        format!("{t}.")
    }
}

/// Chunks and certificates a file may hold (a crafted file cannot make a long list).
const MAX_CHUNKS: usize = 1024;
const MAX_CERTIFICATES: usize = 16;
const MAX_CERTIFICATE: u64 = 64 << 10;

/// Every chunk (`SAC:14-45`): an 8-byte big-endian tag, an 8-byte big-endian length (both
/// non-negative), then the payload; the whole file must be chunks.
pub fn chunks(bytes: &[u8]) -> Result<Vec<Chunk>, SigError> {
    let total = bytes.len() as u64;
    let mut out = Vec::new();
    let mut pos: u64 = 0;
    while pos < total {
        let header_end = pos.checked_add(16).filter(|e| *e <= total).ok_or(SigError::IoRead)?;
        let word = |at: u64| -> i64 {
            let mut b = [0u8; 8];
            b.copy_from_slice(&bytes[at as usize..at as usize + 8]);
            i64::from_be_bytes(b)
        };
        let (tag, len) = (word(pos), word(pos + 8));
        if tag < 0 || len < 0 {
            return Err(SigError::InputFileMalformed);
        }
        let end = header_end.checked_add(len as u64).filter(|e| *e <= total).ok_or(SigError::IoRead)?;
        if out.len() >= MAX_CHUNKS {
            return Err(SigError::InputFileMalformed);
        }
        out.push(Chunk { tag, offset: header_end, len: len as u64 });
        pos = end;
    }
    Ok(out)
}

fn data<'a>(bytes: &'a [u8], c: &Chunk) -> &'a [u8] {
    &bytes[c.offset as usize..(c.offset + c.len) as usize]
}

/// What `parse` refuses with, and the detail iTerm2 adds to an unsupported algorithm.
fn parse_detail(bytes: &[u8]) -> Result<Parsed, (SigError, Option<String>)> {
    let plain = |e: SigError| (e, None);
    let cs = chunks(bytes).map_err(plain)?;
    let first_with = |tag: Tag| cs.iter().position(|c| c.tag == tag as i64);
    // SAR:33-55: the header chunk is the first chunk and UTF-8 text equal to the magic.
    let h = first_with(Tag::Header).ok_or(plain(SigError::NoHeader))?;
    if h != 0 {
        return Err(plain(SigError::MalformedHeader));
    }
    if std::str::from_utf8(data(bytes, &cs[0])) != Ok(MAGIC) {
        return Err(plain(SigError::MalformedHeader));
    }
    let m = first_with(Tag::Metadata).ok_or(plain(SigError::NoMetadata))?;
    let metadata = std::str::from_utf8(data(bytes, &cs[m])).map_err(|_| plain(SigError::MalformedMetadata))?;
    // An encrypted archive is never signed, so ciphertext is never mistaken for a verified payload.
    if parse_metadata(metadata).is_ok_and(|d| d.contains_key("encryption")) {
        return Err(plain(SigError::Encrypted));
    }
    verify_metadata(metadata)?;
    // SAR:146-167: signature2 is the last chunk, and signs every chunk before it.
    let last = cs.last().filter(|c| c.tag == Tag::Signature2 as i64).ok_or(plain(SigError::NoSignature))?;
    if cs.iter().filter(|c| c.tag == Tag::Signature2 as i64).count() != 1 {
        return Err(plain(SigError::InputFileMalformed));
    }
    let signed_len = match cs.len().checked_sub(2).map(|i| &cs[i]) {
        Some(pen) => pen.offset + pen.len,
        None => return Err(plain(SigError::NoPayload)),
    };
    let mut certificates = Vec::new();
    for c in cs.iter().filter(|c| c.tag == Tag::Certificate as i64) {
        if c.len > MAX_CERTIFICATE || certificates.len() >= MAX_CERTIFICATES {
            return Err(plain(SigError::MalformedCertificate));
        }
        certificates.push(data(bytes, c).to_vec());
    }
    if certificates.is_empty() {
        return Err(plain(SigError::NoCertificate));
    }
    let payloads: Vec<&Chunk> = cs.iter().filter(|c| c.tag == Tag::Payload as i64).collect();
    let payload = match payloads.as_slice() {
        [] => return Err(plain(SigError::NoPayload)),
        [one] => (one.offset, one.len),
        // Two payloads: which one is installed would be the file's choice.
        _ => return Err(plain(SigError::InputFileMalformed)),
    };
    Ok(Parsed { payload, certificates, signature2: data(bytes, last).to_vec(), signed_len })
}

/// `integerValue`: the leading integer of the text, else 0.
fn leading_integer(s: &str) -> i64 {
    let t = s.trim_start();
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits: String = t.chars().take_while(|c| c.is_ascii_digit()).take(18).collect();
    let n: i64 = digits.parse().unwrap_or(0);
    if neg { -n } else { n }
}

/// `SAV:170-248`: `key=value` rows; the known keys once each; version 2 and digest SHA2.
fn verify_metadata(metadata: &str) -> Result<(), (SigError, Option<String>)> {
    let (mut version, mut digest_type): (Option<&str>, Option<&str>) = (None, None);
    for row in metadata.split('\n') {
        let Some((key, value)) = row.split_once('=') else { continue };
        let slot = match key {
            "version" => &mut version,
            "digest-type" => &mut digest_type,
            _ => continue,
        };
        if slot.is_some() {
            return Err((SigError::MalformedMetadata, None));
        }
        *slot = Some(value);
    }
    let version = leading_integer(version.ok_or((SigError::MalformedMetadata, None))?);
    if version > 2 {
        return Err((SigError::VersionTooNew, None));
    }
    if version < 2 {
        return Err((SigError::DeprecatedOldVersion, None));
    }
    match digest_type.ok_or((SigError::MalformedMetadata, None))? {
        "SHA2" => Ok(()),
        other => Err((SigError::UnsupportedAlgorithm, Some(format!("Algorithm \"{}\" not supported.", crate::inert_files::display_text(other, 32, false))))),
    }
}

/// `smellsLikeSignedArchive:` (`SAV:60-77`): a first chunk that is the magic header.
pub fn smells_like_signed_archive(bytes: &[u8]) -> bool {
    let Ok(cs) = chunks(bytes) else { return false };
    cs.first().is_some_and(|c| c.tag == Tag::Header as i64 && data(bytes, c) == MAGIC.as_bytes())
}

/// The parts the verifier needs (`SAV:40-330`, `SAR:33-176`), refused with iTerm2's error.
pub fn parse(bytes: &[u8]) -> Result<Parsed, SigError> {
    parse_detail(bytes).map_err(|(e, _)| e)
}

/// The text the importer shows for a file `parse` refuses: iTerm2's error text, with the detail
/// of an unsupported algorithm.
pub fn refusal_text(bytes: &[u8]) -> String {
    match parse_detail(bytes) {
        Err((_, Some(detail))) => detail,
        Err((e, None)) => e.text(),
        Ok(_) => "Unknown error".to_string(),
    }
}

/// SHA-256 of the signed bytes (`SIGSHA2VerificationAlgorithm`).
pub fn digest(bytes: &[u8], signed_len: u64) -> [u8; 32] {
    let end = usize::try_from(signed_len).unwrap_or(usize::MAX).min(bytes.len());
    Sha256::digest(&bytes[..end]).into()
}

/// Parses, then asks `v` about the chain and the signature (`SAV:300-330`); the leaf's common name.
pub fn verify_its(bytes: &[u8], v: &dyn Verifier) -> Result<(Parsed, Option<String>), SigError> {
    let parsed = parse(bytes)?;
    let d = digest(bytes, parsed.signed_len);
    let end = usize::try_from(parsed.signed_len).unwrap_or(usize::MAX).min(bytes.len());
    let name = v.verify_bytes(&parsed.certificates, &bytes[..end], &d, &parsed.signature2)?;
    Ok((parsed, name))
}

/// The confirmation (`IM:266-270`): the file's name and the certificate's common name, both
/// text the file chose, so shown cleaned.
pub fn confirm_text(file: &str, author: Option<&str>) -> String {
    let file = crate::inert_files::display_text(file, 128, false);
    let author = author.map(|a| crate::inert_files::display_text(a, 128, false)).filter(|a| !a.trim().is_empty());
    format!("The signature of \u{201c}{file}\u{201d} has been verified. The author is:\n\n{}\n\nWould you like to install it?", author.as_deref().unwrap_or("Unknown"))
}

/// Said under the confirmation (beyond iTerm2): the name is the certificate's own text, not an
/// identity Termurion knows, so the certificate's fingerprint is shown to compare with the author's.
pub fn confirm_note(leaf: &[u8], issuer: Option<&str>) -> String {
    let issuer = issuer.map(|i| crate::inert_files::display_text(i, 128, false)).filter(|i| !i.trim().is_empty());
    format!(
        "Termurion has not checked who this author is: the name comes from the certificate.\nCertificate issuer: {}\nCertificate fingerprint (SHA-256):\n{}",
        issuer.as_deref().unwrap_or("Unknown"),
        thumbprint(leaf)
    )
}

/// The certificate's SHA-256, as `AB:CD:..`.
pub fn thumbprint(leaf: &[u8]) -> String {
    Sha256::digest(leaf).iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// What a verified file gives the importer: the payload zip, the leaf certificate's bytes and
/// the certificate's common name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    pub payload: Vec<u8>,
    pub leaf: Vec<u8>,
    pub author: Option<String>,
    pub issuer: Option<String>,
}

/// The importer's verification (`IM:157-270`): a file that does not smell like an archive is
/// corrupt; a refusal answers its text; a verified file gives its payload. Nothing is unpacked.
pub fn verify_file(bytes: &[u8], v: &dyn Verifier) -> Result<Verified, String> {
    if !smells_like_signed_archive(bytes) {
        return Err(CORRUPT.to_string());
    }
    let parsed = parse(bytes).map_err(|_| refusal_text(bytes))?;
    if parsed.payload.1 > crate::extract::MAX_ARCHIVE {
        return Err(CORRUPT.to_string());
    }
    let (parsed, author) = verify_its(bytes, v).map_err(SigError::text)?;
    let leaf = parsed.certificates.into_iter().next().unwrap_or_default();
    if leaf.is_empty() {
        return Err(CERT_NIL.to_string());
    }
    if leaf[0] != 0x30 {
        return Err(CERT_BAD.to_string());
    }
    let (start, len) = (usize::try_from(parsed.payload.0).map_err(|_| CORRUPT)?, usize::try_from(parsed.payload.1).map_err(|_| CORRUPT)?);
    let payload = start.checked_add(len).and_then(|end| bytes.get(start..end)).ok_or(CORRUPT)?.to_vec();
    let issuer = v.issuer(&leaf);
    Ok(Verified { payload, leaf, author, issuer })
}

// --- Passphrase encryption (`SIGArchiveEncryption.m`, `SIGArchiveBuilder.m`, `SIGArchiveReader.m`) ---
//
// An encrypted archive is a header chunk, a metadata chunk and one payload chunk holding an
// AES-256-GCM sealed box (12-byte nonce, ciphertext, 16-byte tag). The key is PBKDF2-HMAC-SHA256
// over the NFC form of the passphrase, with the iteration count and salt in the metadata. The
// additional authenticated data is every byte that precedes the sealed box (the header, the
// metadata with its KDF parameters, and the payload chunk's tag and length), so the file moves
// between iTerm2 and Termurion unchanged. Integrity comes from GCM alone: the tag check is
// constant time, and nothing here compares secrets itself.

pub const ENCRYPTION_AES256GCM: &str = "aes-256-gcm";
pub const KDF_PBKDF2_SHA256: &str = "pbkdf2-sha256";
pub const KEY_LENGTH: usize = 32;
pub const SALT_LENGTH: usize = 16;
const NONCE_LENGTH: usize = 12;
/// Nonce plus tag.
pub const OVERHEAD: usize = 12 + 16;
pub const DEFAULT_ITERATIONS: u32 = 600_000;
/// Readers refuse fewer, so a forged file cannot downgrade the work factor.
pub const MINIMUM_ITERATIONS: u32 = 100_000;
/// Caps the work a crafted file can make a reader do.
pub const MAXIMUM_ITERATIONS: u32 = 10_000_000;
/// Every metadata key a reader looks at; the rest are ignored (`SIGArchiveGetKnownKeys`).
const KNOWN_KEYS: [&str; 6] = ["version", "digest-type", "encryption", "kdf", "kdf-iterations", "kdf-salt"];

/// Why an encrypted archive could not be made or opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncError {
    /// The file is not a well-formed archive (the same errors the script verifier gives).
    Archive(SigError),
    NotEncrypted,
    /// An algorithm or an iteration count this version does not support; the detail is for the log.
    Unsupported(Option<String>),
    BadParameters,
    /// A wrong passphrase, or a file that was changed after it was written.
    DecryptionFailed,
    EncryptionFailed,
}

impl EncError {
    /// iTerm2's text (`SIGError.m`) with a final period.
    pub fn text(&self) -> String {
        match self {
            EncError::Archive(e) => e.text(),
            EncError::NotEncrypted => "The archive is not encrypted.".to_string(),
            EncError::Unsupported(Some(detail)) => format!("{detail}."),
            EncError::Unsupported(None) => SigError::UnsupportedAlgorithm.text(),
            EncError::BadParameters => "The archive\u{2019}s encryption parameters are invalid.".to_string(),
            EncError::DecryptionFailed => "Decryption failed. The passphrase is wrong or the file is damaged.".to_string(),
            EncError::EncryptionFailed => "Encryption failed.".to_string(),
        }
    }
}

impl From<SigError> for EncError {
    fn from(e: SigError) -> EncError {
        EncError::Archive(e)
    }
}

/// Overwrites a buffer with zeros in a way the optimizer keeps.
pub fn wipe(bytes: &mut [u8]) {
    for b in bytes.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// A derived key, wiped when dropped.
struct Key([u8; KEY_LENGTH]);

impl Drop for Key {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

/// The key for `passphrase`: it is normalized to NFC first, so one typed composed and one pasted
/// from a file name (decomposed) give the same key.
fn derive_key(passphrase: &str, salt: &[u8], iterations: u32) -> Key {
    use unicode_normalization::UnicodeNormalization;
    let mut normalized = String::with_capacity(passphrase.len().saturating_mul(3).saturating_add(16));
    normalized.extend(passphrase.nfc());
    let mut bytes = normalized.into_bytes();
    let mut key = Key([0u8; KEY_LENGTH]);
    pbkdf2::pbkdf2_hmac::<Sha256>(&bytes, salt, iterations.max(1), &mut key.0);
    wipe(&mut bytes);
    key
}

fn chunk_bytes(tag: Tag, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(16 + payload.len());
    v.extend((tag as i64).to_be_bytes());
    v.extend((payload.len() as i64).to_be_bytes());
    v.extend(payload);
    v
}

/// The metadata's `key=value` rows: only known keys count, and a repeated one is malformed
/// (`SIGArchiveParseMetadata`).
fn parse_metadata(metadata: &str) -> Result<std::collections::HashMap<&str, &str>, SigError> {
    let mut map = std::collections::HashMap::new();
    for row in metadata.split('\n') {
        let Some((key, value)) = row.split_once('=') else { continue };
        if !KNOWN_KEYS.contains(&key) {
            continue;
        }
        if map.insert(key, value).is_some() {
            return Err(SigError::MalformedMetadata);
        }
    }
    Ok(map)
}

/// The archive's chunks with its header checked and its metadata read.
fn open_encrypted(bytes: &[u8]) -> Result<(Vec<Chunk>, std::collections::HashMap<&str, &str>), SigError> {
    let cs = chunks(bytes)?;
    let h = cs.iter().position(|c| c.tag == Tag::Header as i64).ok_or(SigError::NoHeader)?;
    if h != 0 || data(bytes, &cs[0]) != MAGIC.as_bytes() {
        return Err(SigError::MalformedHeader);
    }
    let m = cs.iter().find(|c| c.tag == Tag::Metadata as i64).ok_or(SigError::NoMetadata)?;
    let metadata = std::str::from_utf8(data(bytes, m)).map_err(|_| SigError::MalformedMetadata)?;
    let map = parse_metadata(metadata)?;
    Ok((cs, map))
}

/// Whether the file is a passphrase-encrypted archive (`isEncrypted`).
pub fn is_encrypted(bytes: &[u8]) -> bool {
    open_encrypted(bytes).is_ok_and(|(_, m)| m.contains_key("encryption"))
}

/// An encrypted archive made by `encrypt`: the only way to hold one. Whatever takes a `Sealed`
/// (a settings export that carries saved passwords) can therefore never be handed plaintext.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sealed(Vec<u8>);

impl Sealed {
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl std::ops::Deref for Sealed {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

/// Seals `payload` under `passphrase` with a random salt and nonce.
pub fn encrypt(payload: &[u8], passphrase: &str, iterations: u32) -> Sealed {
    let mut salt = [0u8; SALT_LENGTH];
    let mut nonce = [0u8; NONCE_LENGTH];
    getrandom::fill(&mut salt).expect("the system random source failed");
    getrandom::fill(&mut nonce).expect("the system random source failed");
    Sealed(encrypt_with(payload, passphrase, iterations, &salt, &nonce).expect("AES-GCM sealing cannot fail for a 12-byte nonce"))
}

fn encrypt_with(payload: &[u8], passphrase: &str, iterations: u32, salt: &[u8; SALT_LENGTH], nonce: &[u8; NONCE_LENGTH]) -> Result<Vec<u8>, EncError> {
    use base64::Engine as _;
    let metadata = format!(
        "version=2\nencryption={ENCRYPTION_AES256GCM}\nkdf={KDF_PBKDF2_SHA256}\nkdf-iterations={iterations}\nkdf-salt={}",
        base64::engine::general_purpose::STANDARD.encode(salt)
    );
    let mut out = chunk_bytes(Tag::Header, MAGIC.as_bytes());
    out.extend(chunk_bytes(Tag::Metadata, metadata.as_bytes()));
    // The AAD is everything already written plus this chunk's tag and length.
    let sealed_len = payload.len().checked_add(OVERHEAD).ok_or(EncError::EncryptionFailed)?;
    out.extend((Tag::Payload as i64).to_be_bytes());
    out.extend((sealed_len as i64).to_be_bytes());
    let aad = out.clone();
    let key = derive_key(passphrase, salt, iterations);
    let cipher = Aes256Gcm::new_from_slice(&key.0).map_err(|_| EncError::EncryptionFailed)?;
    let sealed = cipher.encrypt(Nonce::from_slice(nonce), Payload { msg: payload, aad: &aad }).map_err(|_| EncError::EncryptionFailed)?;
    out.extend(nonce);
    out.extend(sealed);
    Ok(out)
}

/// Opens an encrypted archive, refusing fewer than `MINIMUM_ITERATIONS` (`decryptedPayload`).
pub fn decrypt(bytes: &[u8], passphrase: &str) -> Result<Vec<u8>, EncError> {
    decrypt_with_minimum(bytes, passphrase, MINIMUM_ITERATIONS)
}

/// `decrypt` with a lower floor, for tests that would otherwise run 100,000 rounds each.
pub fn decrypt_with_minimum(bytes: &[u8], passphrase: &str, minimum: u32) -> Result<Vec<u8>, EncError> {
    use base64::Engine as _;
    let (cs, meta) = open_encrypted(bytes)?;
    if !meta.contains_key("encryption") {
        return Err(EncError::NotEncrypted);
    }
    if leading_integer(meta.get("version").copied().unwrap_or("")) > 2 {
        return Err(SigError::VersionTooNew.into());
    }
    if meta.get("encryption") != Some(&ENCRYPTION_AES256GCM) || meta.get("kdf") != Some(&KDF_PBKDF2_SHA256) {
        return Err(EncError::Unsupported(None));
    }
    // NSScanner: the whole string is digits; a number too big for 64 bits counts as huge.
    let text = meta.get("kdf-iterations").copied().unwrap_or("");
    let scanned: Option<u64> = (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.parse().unwrap_or(u64::MAX));
    let salt = meta.get("kdf-salt").and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok());
    if let Some(n) = scanned.filter(|n| *n > u64::from(MAXIMUM_ITERATIONS)) {
        // Not necessarily damage: a newer version may use more iterations than this one allows.
        return Err(EncError::Unsupported(Some(format!("The archive uses {n} key derivation iterations, more than the maximum of {MAXIMUM_ITERATIONS}"))));
    }
    let (Some(iterations), Some(salt)) = (scanned, salt) else { return Err(EncError::BadParameters) };
    if iterations < u64::from(minimum) || salt.len() != SALT_LENGTH {
        return Err(EncError::BadParameters);
    }
    let payload = cs.iter().find(|c| c.tag == Tag::Payload as i64).ok_or(SigError::NoPayload)?;
    // Nothing may follow the sealed box: bytes after it are not authenticated.
    if cs.last().is_some_and(|c| c.offset != payload.offset) {
        return Err(SigError::InputFileMalformed.into());
    }
    // The AAD is everything before the payload, so the metadata must be in it.
    if cs.iter().find(|c| c.tag == Tag::Metadata as i64).is_some_and(|m| m.offset > payload.offset) {
        return Err(SigError::InputFileMalformed.into());
    }
    let sealed = data(bytes, payload);
    // `offset` is where the payload starts; its 16-byte tag and length precede it.
    let aad = &bytes[..payload.offset as usize];
    if sealed.len() < OVERHEAD {
        return Err(EncError::DecryptionFailed);
    }
    let key = derive_key(passphrase, &salt, iterations as u32);
    let cipher = Aes256Gcm::new_from_slice(&key.0).map_err(|_| EncError::DecryptionFailed)?;
    let (nonce, boxed) = sealed.split_at(NONCE_LENGTH);
    cipher.decrypt(Nonce::from_slice(nonce), Payload { msg: boxed, aad }).map_err(|_| EncError::DecryptionFailed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(tag: i64, payload: &[u8]) -> Vec<u8> {
        let mut v = tag.to_be_bytes().to_vec();
        v.extend((payload.len() as i64).to_be_bytes());
        v.extend(payload);
        v
    }

    const META: &[u8] = b"version=2\ndigest-type=SHA2";

    /// header, metadata, payload "ZIP", certificate "C1", signature2 "S".
    fn good() -> Vec<u8> {
        [chunk(0, MAGIC.as_bytes()), chunk(2, META), chunk(1, b"ZIP"), chunk(4, b"C1"), chunk(5, b"S")].concat()
    }

    fn with_meta(meta: &[u8]) -> Vec<u8> {
        [chunk(0, MAGIC.as_bytes()), chunk(2, meta), chunk(1, b"ZIP"), chunk(4, b"C1"), chunk(5, b"S")].concat()
    }

    struct Fake(Result<Option<String>, SigError>);
    impl Verifier for Fake {
        fn verify(&self, _: &[Vec<u8>], _: &[u8; 32], _: &[u8]) -> Result<Option<String>, SigError> {
            self.0.clone()
        }
    }

    #[test]
    fn archive_parse_follows_iterm2() {
        let bytes = good();
        let p = parse(&bytes).unwrap();
        assert_eq!(&bytes[p.payload.0 as usize..(p.payload.0 + p.payload.1) as usize], b"ZIP");
        assert_eq!(p.certificates, vec![b"C1".to_vec()]);
        assert_eq!(p.signature2, b"S");
        // The signature chunk is 16 bytes of header and "S": the signed bytes end where it starts.
        assert_eq!(p.signed_len as usize, bytes.len() - 17);
        let d = digest(&bytes, p.signed_len);
        assert_eq!(d.to_vec(), Sha256::digest(&bytes[..p.signed_len as usize]).to_vec());
        // Unknown metadata keys are ignored; the rows may be in any order.
        let extra = [chunk(0, MAGIC.as_bytes()), chunk(2, b"x=y\ndigest-type=SHA2\nversion=2\nnote"), chunk(1, b"Z"), chunk(4, b"C1"), chunk(4, b"C2"), chunk(5, b"S")].concat();
        let p = parse(&extra).unwrap();
        assert_eq!(p.certificates.len(), 2);
        // The chunk list is complete and in order.
        let cs = chunks(&bytes).unwrap();
        assert_eq!(cs.iter().map(|c| c.tag).collect::<Vec<_>>(), vec![0, 2, 1, 4, 5]);
        assert!(smells_like_signed_archive(&bytes));
    }

    #[test]
    fn archive_refusals_follow_iterm2() {
        let no_header = [chunk(2, META), chunk(1, b"ZIP"), chunk(4, b"C1"), chunk(5, b"S")].concat();
        assert_eq!(parse(&no_header), Err(SigError::NoHeader));
        assert_eq!(parse(&[]), Err(SigError::NoHeader));
        let zip_header = [chunk(0, b"zip"), chunk(2, META), chunk(1, b"ZIP"), chunk(4, b"C1"), chunk(5, b"S")].concat();
        assert_eq!(parse(&zip_header), Err(SigError::MalformedHeader));
        assert!(!smells_like_signed_archive(&zip_header) && !smells_like_signed_archive(&no_header));
        assert_eq!(refusal_text(&zip_header), SigError::MalformedHeader.text());
        let late_header = [chunk(2, META), chunk(0, MAGIC.as_bytes()), chunk(1, b"ZIP"), chunk(4, b"C1"), chunk(5, b"S")].concat();
        assert_eq!(parse(&late_header), Err(SigError::MalformedHeader));
        assert_eq!(parse(&with_meta(b"version=2\nversion=2\ndigest-type=SHA2")), Err(SigError::MalformedMetadata));
        assert_eq!(parse(&with_meta(b"digest-type=SHA2")), Err(SigError::MalformedMetadata));
        assert_eq!(parse(&with_meta(b"version=2")), Err(SigError::MalformedMetadata));
        assert_eq!(parse(&with_meta(b"version=3\ndigest-type=SHA2")), Err(SigError::VersionTooNew));
        assert_eq!(parse(&with_meta(b"version=1\ndigest-type=SHA2")), Err(SigError::DeprecatedOldVersion));
        assert_eq!(parse(&with_meta(b"version=two\ndigest-type=SHA2")), Err(SigError::DeprecatedOldVersion));
        let md5 = with_meta(b"version=2\ndigest-type=MD5");
        assert_eq!(parse(&md5), Err(SigError::UnsupportedAlgorithm));
        assert_eq!(refusal_text(&md5), "Algorithm \"MD5\" not supported.");
        let no_meta = [chunk(0, MAGIC.as_bytes()), chunk(1, b"ZIP"), chunk(4, b"C1"), chunk(5, b"S")].concat();
        assert_eq!(parse(&no_meta), Err(SigError::NoMetadata));
        let no_cert = [chunk(0, MAGIC.as_bytes()), chunk(2, META), chunk(1, b"ZIP"), chunk(5, b"S")].concat();
        assert_eq!(parse(&no_cert), Err(SigError::NoCertificate));
        let no_sig = [chunk(0, MAGIC.as_bytes()), chunk(2, META), chunk(1, b"ZIP"), chunk(4, b"C1")].concat();
        assert_eq!(parse(&no_sig), Err(SigError::NoSignature));
        // Signature2 must be last, and only one.
        let sig_first = [chunk(0, MAGIC.as_bytes()), chunk(2, META), chunk(5, b"S"), chunk(1, b"ZIP"), chunk(4, b"C1")].concat();
        assert_eq!(parse(&sig_first), Err(SigError::NoSignature));
        let two_sigs = [chunk(0, MAGIC.as_bytes()), chunk(2, META), chunk(1, b"ZIP"), chunk(4, b"C1"), chunk(5, b"S"), chunk(5, b"T")].concat();
        assert_eq!(parse(&two_sigs), Err(SigError::InputFileMalformed));
        let no_payload = [chunk(0, MAGIC.as_bytes()), chunk(2, META), chunk(4, b"C1"), chunk(5, b"S")].concat();
        assert_eq!(parse(&no_payload), Err(SigError::NoPayload));
        let two_payloads = [chunk(0, MAGIC.as_bytes()), chunk(2, META), chunk(1, b"A"), chunk(1, b"B"), chunk(4, b"C1"), chunk(5, b"S")].concat();
        assert_eq!(parse(&two_payloads), Err(SigError::InputFileMalformed));
        // A length past the end, a short header, a negative length or tag, a length near u64::MAX.
        let mut long = good();
        long.truncate(long.len() - 1);
        assert_eq!(chunks(&long), Err(SigError::IoRead));
        assert_eq!(chunks(&[0u8; 9]), Err(SigError::IoRead));
        let mut neg = chunk(0, b"x");
        neg[8] = 0x80;
        assert_eq!(chunks(&neg), Err(SigError::InputFileMalformed));
        let mut neg_tag = chunk(0, b"x");
        neg_tag[0] = 0x80;
        assert_eq!(chunks(&neg_tag), Err(SigError::InputFileMalformed));
        let mut huge = chunk(0, b"x");
        huge[8..16].copy_from_slice(&i64::MAX.to_be_bytes());
        assert_eq!(chunks(&huge), Err(SigError::IoRead));
        assert_eq!(SigError::TrustFailed.text(), "Trust chain verification failed.");
        assert_eq!(SigError::SignatureDoesNotMatchPayload.text(), "Signature does not match payload.");
        // The verifier's answer is the importer's.
        assert_eq!(verify_its(&good(), &Fake(Err(SigError::SignatureDoesNotMatchPayload))).unwrap_err(), SigError::SignatureDoesNotMatchPayload);
        assert_eq!(verify_its(&good(), &Fake(Err(SigError::TrustFailed))).unwrap_err(), SigError::TrustFailed);
        let (parsed, name) = verify_its(&good(), &Fake(Ok(Some("Jane".into())))).unwrap();
        assert_eq!((parsed.payload.1, name.as_deref()), (3, Some("Jane")));
        // A refused file is refused before the verifier is asked.
        assert_eq!(verify_its(&zip_header, &Fake(Ok(None))).unwrap_err(), SigError::MalformedHeader);
    }

    #[test]
    fn archive_confirm_follows_iterm2() {
        assert_eq!(confirm_text("a.its", Some("Jane Dev")), "The signature of \u{201c}a.its\u{201d} has been verified. The author is:\n\nJane Dev\n\nWould you like to install it?");
        assert!(confirm_text("a.its", None).contains("\n\nUnknown\n\n"));
        // The author's name is the file's text: hidden and bidirectional characters never show.
        let sneaky = confirm_text("a\u{202e}.its", Some("Jane\u{202e}\u{200b} Dev"));
        assert!(!sneaky.contains('\u{202e}') && !sneaky.contains('\u{200b}'), "{sneaky:?}");
        assert_eq!(thumbprint(b"abc"), "BA:78:16:BF:8F:01:CF:EA:41:41:40:DE:5D:AE:22:23:B0:03:61:A3:96:17:7A:9C:B4:10:FF:61:F2:00:15:AD");
        assert_eq!(CONFIRM_HEADING, "Confirm Installation");
        assert_eq!(REVEAL_CONTENTS, "Reveal Contents");
        let note = confirm_note(b"abc", Some("Let\u{2019}s\u{202e} CA"));
        assert!(note.contains("Certificate issuer: Let\u{2019}s CA\n") && !note.contains('\u{202e}'), "{note:?}");
        assert!(confirm_note(b"abc", None).contains("Certificate issuer: Unknown\n"));
        assert_eq!(CORRUPT, "This script archive is corrupt and cannot be installed.");
        let x = crate::script_archive::trusted_autolaunch_text("x");
        assert_eq!(x, "\u{201c}x\u{201d} would like to launch automatically when Termurion starts. Would you like to allow that?");
        assert_eq!(crate::script_archive::explicit_autolaunch_text("x"), "\u{201c}x\u{201d} can launch automatically when Termurion starts. Would you like to allow that?");
        assert_eq!((crate::script_archive::AUTOLAUNCH_HEADING, crate::script_archive::LAUNCH_AUTOMATICALLY, crate::script_archive::LAUNCH_MANUALLY), ("Allow Auto-Launch?", "Launch Automatically", "Lauch Manually"));
    }

    #[test]
    fn verified_file_gives_its_payload_and_refusals_give_texts() {
        let leaf_archive = [chunk(0, MAGIC.as_bytes()), chunk(2, META), chunk(1, b"ZIP"), chunk(4, &[0x30, 1]), chunk(5, b"S")].concat();
        let v = verify_file(&leaf_archive, &Fake(Ok(Some("Jane".into())))).unwrap();
        assert_eq!((v.payload.as_slice(), v.leaf.as_slice(), v.author.as_deref()), (&b"ZIP"[..], &[0x30u8, 1][..], Some("Jane")));
        assert_eq!(verify_file(b"PK\x03\x04 not an archive at all", &Fake(Ok(None))), Err(CORRUPT.to_string()));
        assert_eq!(verify_file(&good(), &Fake(Ok(None))), Err(CERT_BAD.to_string()));
        assert_eq!(verify_file(&leaf_archive, &Fake(Err(SigError::TrustFailed))), Err("Trust chain verification failed.".to_string()));
        assert_eq!(verify_file(&with_meta(b"version=2\ndigest-type=MD5"), &Fake(Ok(None))), Err("Algorithm \"MD5\" not supported.".to_string()));
    }

    // Far below the production minimum so the tests stay fast; readers are lowered to match.
    const FAST: u32 = 1000;

    fn sealed(payload: &[u8], passphrase: &str) -> Vec<u8> {
        encrypt(payload, passphrase, FAST).into_vec()
    }

    fn open(bytes: &[u8], passphrase: &str) -> Result<Vec<u8>, EncError> {
        decrypt_with_minimum(bytes, passphrase, FAST)
    }

    #[test]
    fn an_encrypted_archive_round_trips() {
        let payload = b"the payload";
        let file = sealed(payload, "hunter2");
        assert!(is_encrypted(&file));
        assert_eq!(open(&file, "hunter2").unwrap(), payload);
        assert_eq!(open(&sealed(b"", "hunter2"), "hunter2").unwrap(), b"");
        // Never stored in the clear, and a fresh salt and nonce make each file different.
        assert!(!file.windows(payload.len()).any(|w| w == payload));
        assert_ne!(sealed(payload, "hunter2"), file);
        assert_eq!(open(&file, "wrong"), Err(EncError::DecryptionFailed));
        assert_eq!(EncError::DecryptionFailed.text(), "Decryption failed. The passphrase is wrong or the file is damaged.");
    }

    #[test]
    fn an_encrypted_archive_is_laid_out_like_upstream() {
        let file = sealed(b"abc", "x");
        let cs = chunks(&file).unwrap();
        assert_eq!(cs.iter().map(|c| c.tag).collect::<Vec<_>>(), [0, 2, 1]);
        assert_eq!(data(&file, &cs[0]), MAGIC.as_bytes());
        let meta = std::str::from_utf8(data(&file, &cs[1])).unwrap();
        assert!(meta.starts_with("version=2\nencryption=aes-256-gcm\nkdf=pbkdf2-sha256\nkdf-iterations=1000\nkdf-salt="), "{meta}");
        assert_eq!(cs[2].len as usize, 3 + OVERHEAD);
    }

    /// `tests/fixtures/pwm/upstream.iterm2passwords` is written by `make_fixture.py`, which follows
    /// `SIGArchiveBuilder.m` and `SIGArchiveEncryption.m` with Python's own crypto (upstream's tests
    /// only round-trip, so they publish no bytes). The passphrase is PasswordArchiveTests'.
    #[test]
    fn decrypts_the_upstream_fixture() {
        let file = include_bytes!("../tests/fixtures/pwm/upstream.iterm2passwords");
        // The production floor: the fixture uses exactly 100000 rounds.
        let json = decrypt(file, "correct horse").unwrap();
        let text = std::str::from_utf8(&json).unwrap();
        assert!(text.starts_with(r#"{"entries":[{"accountName":"github","password":"s3cret","scope":"terminal","userName":"george"}"#), "{text}");
        assert!(text.ends_with(r#""version":1}"#));
        // Every byte of the AAD counts.
        assert_eq!(decrypt(file, "correct  horse"), Err(EncError::DecryptionFailed));
        for at in [3usize, 40, 100, file.len() - 1] {
            let mut bad = file.to_vec();
            bad[at] ^= 1;
            assert!(decrypt(&bad, "correct horse").is_err(), "a change at {at} is caught");
        }
        // What this reader writes opens with the same bytes the fixture's parameters give.
        let salt: [u8; SALT_LENGTH] = std::array::from_fn(|i| i as u8);
        let nonce: [u8; NONCE_LENGTH] = std::array::from_fn(|i| 0xa0 + i as u8);
        assert_eq!(encrypt_with(&json, "correct horse", 100_000, &salt, &nonce).unwrap(), file);
    }

    fn with_meta_value(file: &[u8], from: &str, to: &str) -> Vec<u8> {
        // The metadata chunk is rewritten with its length, so the file stays well formed.
        let cs = chunks(file).unwrap();
        let meta = std::str::from_utf8(data(file, &cs[1])).unwrap().replace(from, to);
        let mut out = chunk(0, MAGIC.as_bytes());
        out.extend(chunk(2, meta.as_bytes()));
        out.extend(&file[(cs[2].offset - 16) as usize..]);
        out
    }

    #[test]
    fn too_few_or_too_many_iterations_are_refused() {
        let file = sealed(b"x", "pw");
        // Below the production floor.
        assert_eq!(decrypt(&file, "pw"), Err(EncError::BadParameters));
        // Above the cap: unsupported, not damaged, since a newer version may allow more.
        let many = with_meta_value(&file, "kdf-iterations=1000", "kdf-iterations=99999999");
        let err = open(&many, "pw").unwrap_err();
        assert!(matches!(&err, EncError::Unsupported(Some(d)) if d == "The archive uses 99999999 key derivation iterations, more than the maximum of 10000000"), "{err:?}");
        let huge = with_meta_value(&file, "kdf-iterations=1000", "kdf-iterations=99999999999999999999999");
        assert!(matches!(open(&huge, "pw"), Err(EncError::Unsupported(Some(_)))));
        // Exactly the cap gets past the check (and then fails to authenticate, the rewrite breaks the AAD).
        let cap = with_meta_value(&file, "kdf-iterations=1000", "kdf-iterations=10000000");
        assert_eq!(open(&cap, "pw"), Err(EncError::DecryptionFailed));
        // Not a number, a wrong salt length, a missing salt, an unknown algorithm.
        for (from, to) in [("kdf-iterations=1000", "kdf-iterations=10x0"), ("kdf-iterations=1000", "kdf-iterations="), ("kdf-iterations=1000", "kdf-iterations=-5")] {
            assert_eq!(open(&with_meta_value(&file, from, to), "pw"), Err(EncError::BadParameters), "{to}");
        }
        let short_salt = {
            let text = std::str::from_utf8(data(&file, &chunks(&file).unwrap()[1])).unwrap().to_string();
            let salt = text.split("kdf-salt=").nth(1).unwrap().to_string();
            with_meta_value(&file, &format!("kdf-salt={salt}"), "kdf-salt=AAAAAA==")
        };
        assert_eq!(open(&short_salt, "pw"), Err(EncError::BadParameters));
        assert_eq!(open(&with_meta_value(&file, "kdf=pbkdf2-sha256", "kdf=scrypt"), "pw"), Err(EncError::Unsupported(None)));
        assert_eq!(open(&with_meta_value(&file, "version=2", "version=3"), "pw"), Err(EncError::Archive(SigError::VersionTooNew)));
        // A repeated known key is malformed.
        assert_eq!(open(&with_meta_value(&file, "version=2", "version=2\nversion=2"), "pw"), Err(EncError::Archive(SigError::MalformedMetadata)));
    }

    #[test]
    fn nfc_and_nfd_passphrases_match() {
        let (decomposed, composed) = ("cafe\u{0301}", "caf\u{00E9}");
        assert_ne!(decomposed.as_bytes(), composed.as_bytes());
        let file = sealed(b"secret", decomposed);
        assert_eq!(open(&file, composed).unwrap(), b"secret");
        assert_eq!(open(&sealed(b"secret", composed), decomposed).unwrap(), b"secret");
    }

    #[test]
    fn a_changed_header_metadata_or_ciphertext_fails_to_open() {
        let file = sealed(b"some bytes to encrypt", "pw");
        // The metadata is authenticated: a change that still parses must fail.
        assert_eq!(open(&with_meta_value(&file, "version=2", "version=1"), "pw"), Err(EncError::DecryptionFailed));
        let mut last = file.clone();
        *last.last_mut().unwrap() ^= 1;
        assert_eq!(open(&last, "pw"), Err(EncError::DecryptionFailed));
        // A chunk after the sealed box is not covered by the tag, so it is refused.
        let mut trailing = file.clone();
        trailing.extend(chunk(4, b"extra"));
        assert_eq!(open(&trailing, "pw"), Err(EncError::Archive(SigError::InputFileMalformed)));
        // Too short to hold a nonce and a tag.
        let short = [chunk(0, MAGIC.as_bytes()), chunk(2, std::str::from_utf8(data(&file, &chunks(&file).unwrap()[1])).unwrap().as_bytes()), chunk(1, b"tiny")].concat();
        assert_eq!(open(&short, "pw"), Err(EncError::DecryptionFailed));
        assert_eq!(open(&[chunk(0, MAGIC.as_bytes()), chunk(2, META), chunk(1, b"ZIP")].concat(), "pw"), Err(EncError::NotEncrypted));
        assert_eq!(open(b"hello", "pw"), Err(EncError::Archive(SigError::IoRead)));
    }

    #[test]
    fn the_script_verifier_refuses_an_encrypted_archive() {
        let file = sealed(b"x", "pw");
        assert_eq!(parse(&file), Err(SigError::Encrypted));
        assert_eq!(SigError::Encrypted.text(), "The archive is encrypted.");
        assert!(!is_encrypted(&good()));
    }
}
