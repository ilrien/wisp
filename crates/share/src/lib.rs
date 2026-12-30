//! Signed catalog sharing between operators, no central registry.
//!
//! An operator exports a [`ToolCatalog`](pluginapi::approval::ToolCatalog)
//! as a signed envelope file, hands it to another operator out of band,
//! and the importer verifies through a local [`TrustSet`] of public
//! keys before merging. Trust is local configuration, never a lookup.
//!
//! Keys are Ed25519 via `aws-lc-rs` (already vendored through
//! `provider`'s rustls provider). Envelope codec is hand-rolled
//! little-endian, same discipline as `session_state`: magic, version,
//! key id, issued/expiry, entries sorted by tool name, signature over
//! all preceding bytes.

use aws_lc_rs::{
    digest,
    rand::SystemRandom,
    signature::{self, Ed25519KeyPair, KeyPair, UnparsedPublicKey},
};
use pluginapi::approval::{ParamKind, ParamSchema, ToolDescriptor};

/// Envelope magic: 8 bytes.
pub const MAGIC: &[u8; 8] = b"EVESHR01";
/// Envelope version.
pub const VERSION: u16 = 1;
/// Max entries per envelope.
pub const MAX_ENTRIES: usize = 256;
/// Max encoded bytes per entry.
pub const MAX_ENTRY_BYTES: usize = 4096;
/// Max envelope bytes on parse.
pub const MAX_TOTAL_BYTES: usize = 1 << 20;
/// Issued-skew tolerance on verify, seconds.
pub const MAX_SKEW_SECS: u64 = 300;
/// Max catalog lifetime, seconds (366 days).
pub const MAX_LIFETIME_SECS: u64 = 366 * 24 * 3600;

/// Ed25519 public key bytes.
pub const PUBLIC_LEN: usize = 32;
/// Ed25519 signature bytes.
pub const SIGNATURE_LEN: usize = 64;

/// Catalog sharing failures. Every variant is fail-closed: no
/// envelope is ever partially trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareError {
    BadMagic,
    UnsupportedVersion {
        got: u16,
    },
    Truncated,
    TrailingBytes {
        len: usize,
    },
    TooManyEntries {
        count: usize,
    },
    OversizeEntry {
        tool: String,
        len: usize,
    },
    OversizeEnvelope {
        len: usize,
    },
    BadParamKind {
        tool: String,
        tag: u8,
    },
    EmptyToolName,
    Expired {
        now: u64,
        expires: u64,
    },
    NotYetValid {
        now: u64,
        issued: u64,
    },
    BadLifetime {
        issued: u64,
        expires: u64,
    },
    UnknownSigner {
        key_id: String,
    },
    BadSignature,
    NameCollision {
        tool: String,
    },
    Crypto(String),
    /// Export refused: the v1 envelope carries name/description/params
    /// only, so shaping would be silently dropped.
    ShapedTool {
        tool: String,
    },
}

impl core::fmt::Display for ShareError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadMagic => write!(f, "share envelope: bad magic"),
            Self::UnsupportedVersion { got } => {
                write!(f, "share envelope: unsupported version {got}")
            }
            Self::Truncated => write!(f, "share envelope: truncated"),
            Self::TrailingBytes { len } => {
                write!(f, "share envelope: {len} trailing bytes")
            }
            Self::TooManyEntries { count } => {
                write!(f, "share envelope: {count} entries over cap {MAX_ENTRIES}")
            }
            Self::OversizeEntry { tool, len } => {
                write!(f, "share envelope: entry {tool:?} {len} bytes over cap")
            }
            Self::OversizeEnvelope { len } => {
                write!(f, "share envelope: {len} bytes over cap")
            }
            Self::BadParamKind { tool, tag } => {
                write!(f, "share envelope: entry {tool:?} bad param tag {tag}")
            }
            Self::EmptyToolName => write!(f, "share envelope: empty tool name"),
            Self::Expired { now, expires } => {
                write!(f, "share envelope: expired (now {now}, expires {expires})")
            }
            Self::NotYetValid { now, issued } => {
                write!(
                    f,
                    "share envelope: not yet valid (now {now}, issued {issued})"
                )
            }
            Self::BadLifetime { issued, expires } => {
                write!(
                    f,
                    "share envelope: bad lifetime (issued {issued}, expires {expires})"
                )
            }
            Self::ShapedTool { tool } => write!(
                f,
                "share envelope: tool {tool:?} carries tool result shaping; the v1 envelope carries name/description/params only"
            ),
            Self::UnknownSigner { key_id } => {
                write!(f, "share envelope: unknown signer {key_id}")
            }
            Self::BadSignature => write!(f, "share envelope: signature rejected"),
            Self::NameCollision { tool } => {
                write!(
                    f,
                    "share envelope: tool {tool:?} collides with a different entry"
                )
            }
            Self::Crypto(detail) => write!(f, "share crypto: {detail}"),
        }
    }
}

impl std::error::Error for ShareError {}

/// Operator keypair: PKCS#8 private plus raw public. The private half
/// never leaves the operator's disk; only `public` travels.
/// `Debug` redacts the private half by construction.
pub struct OperatorKey {
    pkcs8: Vec<u8>,
    public: [u8; PUBLIC_LEN],
}

impl core::fmt::Debug for OperatorKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("OperatorKey")
            .field("public", &hex(&self.public))
            .finish_non_exhaustive()
    }
}

impl OperatorKey {
    /// Generates a fresh Ed25519 keypair.
    pub fn generate() -> Result<Self, ShareError> {
        let rng = SystemRandom::new();
        let doc = Ed25519KeyPair::generate_pkcs8(&rng)
            .map_err(|_| ShareError::Crypto("key generation failed".to_string()))?;
        Self::from_pkcs8(doc.as_ref())
    }

    /// Loads a keypair from PKCS#8 bytes, re-deriving the public half.
    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self, ShareError> {
        let pair = Ed25519KeyPair::from_pkcs8(pkcs8)
            .map_err(|_| ShareError::Crypto("bad PKCS#8".to_string()))?;
        let public: &[u8] = pair.public_key().as_ref();
        let public: [u8; PUBLIC_LEN] = public
            .try_into()
            .map_err(|_| ShareError::Crypto("bad public length".to_string()))?;
        Ok(Self {
            pkcs8: pkcs8.to_vec(),
            public,
        })
    }

    /// Raw public key bytes, for the trust file.
    pub fn public(&self) -> [u8; PUBLIC_LEN] {
        self.public
    }

    /// PKCS#8 bytes, for the operator's private store.
    pub fn pkcs8(&self) -> &[u8] {
        &self.pkcs8
    }

    /// Signs arbitrary message bytes with the operator key. Used by
    /// envelope export and by local test fixtures.
    pub fn sign_bytes(&self, msg: &[u8]) -> Result<[u8; SIGNATURE_LEN], ShareError> {
        let pair = Ed25519KeyPair::from_pkcs8(&self.pkcs8)
            .map_err(|_| ShareError::Crypto("bad PKCS#8".to_string()))?;
        let sig = pair.sign(msg);
        let bytes: &[u8] = sig.as_ref();
        bytes
            .try_into()
            .map_err(|_| ShareError::Crypto("bad signature length".to_string()))
    }
}

/// Verifies an Ed25519 signature over arbitrary message bytes against a
/// raw public key. Fail-closed: a wrong length or bad signature is false.
pub fn verify_ed25519(public: &[u8; PUBLIC_LEN], message: &[u8], signature: &[u8]) -> bool {
    let Ok(signature) = <[u8; SIGNATURE_LEN]>::try_from(signature) else {
        return false;
    };
    UnparsedPublicKey::new(&signature::ED25519, public)
        .verify(message, &signature)
        .is_ok()
}

/// Key id: first 8 bytes of sha256(public), hex for diagnostics.
pub fn key_id(public: &[u8; PUBLIC_LEN]) -> [u8; 8] {
    let hash = digest::digest(&digest::SHA256, public);
    let bytes: &[u8] = hash.as_ref();
    bytes[..8].try_into().expect("sha256 longer than 8 bytes")
}

/// Lowercase hex, std-only.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn param_tag(kind: &ParamKind) -> u8 {
    match kind {
        ParamKind::String => 1,
        ParamKind::Integer => 2,
        ParamKind::Number => 3,
        ParamKind::Boolean => 4,
        ParamKind::Json => 5,
    }
}

fn param_kind(tool: &str, tag: u8) -> Result<ParamKind, ShareError> {
    match tag {
        1 => Ok(ParamKind::String),
        2 => Ok(ParamKind::Integer),
        3 => Ok(ParamKind::Number),
        4 => Ok(ParamKind::Boolean),
        5 => Ok(ParamKind::Json),
        _ => Err(ShareError::BadParamKind {
            tool: tool.to_string(),
            tag,
        }),
    }
}

fn put_str(out: &mut Vec<u8>, text: &str) {
    let bytes = text.as_bytes();
    out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(bytes);
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8], ShareError> {
        if self.bytes.len() < len {
            return Err(ShareError::Truncated);
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    fn u16(&mut self) -> Result<u16, ShareError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("2 bytes"),
        ))
    }

    fn u32(&mut self) -> Result<u32, ShareError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64, ShareError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    fn text(&mut self) -> Result<String, ShareError> {
        let len = self.u16()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| ShareError::Truncated)
    }
}

/// One catalog entry in transit: descriptor plus owning plugin name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareEntry {
    pub descriptor: ToolDescriptor,
    pub plugin: String,
}

fn encode_field(out: &mut Vec<u8>, name: &str, kind: &ParamKind) {
    put_str(out, name);
    out.push(param_tag(kind));
}

fn encode_schema(out: &mut Vec<u8>, schema: &ParamSchema) {
    out.extend_from_slice(&(schema.required.len() as u32).to_le_bytes());
    for field in &schema.required {
        encode_field(out, &field.name, &field.kind);
    }
    out.extend_from_slice(&(schema.optional.len() as u32).to_le_bytes());
    for field in &schema.optional {
        encode_field(out, &field.name, &field.kind);
    }
}

fn encode_entry(entry: &ShareEntry) -> Result<Vec<u8>, ShareError> {
    if entry.descriptor.name.is_empty() {
        return Err(ShareError::EmptyToolName);
    }
    let mut out = Vec::new();
    put_str(&mut out, &entry.descriptor.name);
    put_str(&mut out, &entry.descriptor.description);
    put_str(&mut out, &entry.plugin);
    encode_schema(&mut out, &entry.descriptor.params);
    if out.len() > MAX_ENTRY_BYTES {
        return Err(ShareError::OversizeEntry {
            tool: entry.descriptor.name.clone(),
            len: out.len(),
        });
    }
    Ok(out)
}

fn decode_schema(reader: &mut Reader<'_>, tool: &str) -> Result<ParamSchema, ShareError> {
    let mut schema = ParamSchema::default();
    let required = reader.u32()? as usize;
    for _ in 0..required {
        let name = reader.text()?;
        let tag = reader.take(1)?[0];
        schema.required.push(pluginapi::approval::ParamField {
            name,
            kind: param_kind(tool, tag)?,
        });
    }
    let optional = reader.u32()? as usize;
    for _ in 0..optional {
        let name = reader.text()?;
        let tag = reader.take(1)?[0];
        schema.optional.push(pluginapi::approval::ParamField {
            name,
            kind: param_kind(tool, tag)?,
        });
    }
    Ok(schema)
}

/// A verified envelope: trust established, entries ready to merge
/// through the normal `ToolCatalog::build` path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedEnvelope {
    pub key_id: [u8; 8],
    pub issued: u64,
    pub expires: u64,
    pub entries: Vec<ShareEntry>,
}

/// Local trust: the operator's own list of peer public keys. No
/// registry, no lookup — unknown signers refuse.
#[derive(Debug, Clone, Default)]
pub struct TrustSet {
    keys: Vec<[u8; PUBLIC_LEN]>,
}

impl TrustSet {
    pub fn new(keys: Vec<[u8; PUBLIC_LEN]>) -> Self {
        Self { keys }
    }

    fn find(&self, wanted: &[u8; 8]) -> Option<&[u8; PUBLIC_LEN]> {
        self.keys.iter().find(|key| &key_id(key) == wanted)
    }
}

/// Exports `entries` as a signed envelope file. Entries sort by tool
/// name so signing is canonical; expiry is mandatory and bounded.
pub fn export(
    entries: &[ShareEntry],
    key: &OperatorKey,
    issued: u64,
    expires: u64,
) -> Result<Vec<u8>, ShareError> {
    if expires <= issued || expires - issued > MAX_LIFETIME_SECS {
        return Err(ShareError::BadLifetime { issued, expires });
    }
    if entries.len() > MAX_ENTRIES {
        return Err(ShareError::TooManyEntries {
            count: entries.len(),
        });
    }
    let mut sorted: Vec<&ShareEntry> = entries.iter().collect();
    for entry in &sorted {
        if entry.descriptor.shaping != pluginapi::approval::ToolShaping::default() {
            return Err(ShareError::ShapedTool {
                tool: entry.descriptor.name.clone(),
            });
        }
    }
    sorted.sort_by(|a, b| a.descriptor.name.cmp(&b.descriptor.name));
    let mut body = Vec::new();
    body.extend_from_slice(MAGIC);
    body.extend_from_slice(&VERSION.to_le_bytes());
    body.extend_from_slice(&key_id(&key.public));
    body.extend_from_slice(&issued.to_le_bytes());
    body.extend_from_slice(&expires.to_le_bytes());
    body.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
    for entry in sorted {
        let encoded = encode_entry(entry)?;
        body.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
        body.extend_from_slice(&encoded);
    }
    // The exporter must never emit an envelope its own verifier
    // refuses: entries and per-entry bytes are capped, but without
    // a total cap 256 maximal entries exceeded MAX_TOTAL_BYTES
    // and verify() answered OversizeEnvelope for our own export.
    // Refuse here, naming the total, before signing.
    let total = body.len().saturating_add(SIGNATURE_LEN);
    if total > MAX_TOTAL_BYTES {
        return Err(ShareError::OversizeEnvelope { len: total });
    }
    let signature = key.sign_bytes(&body)?;
    body.extend_from_slice(&signature);
    Ok(body)
}

/// Parses and verifies an envelope against local trust. Returns the
/// entries only when every check passes — fail-closed throughout.
pub fn verify(
    bytes: &[u8],
    trust: &TrustSet,
    now_secs: u64,
) -> Result<VerifiedEnvelope, ShareError> {
    if bytes.len() > MAX_TOTAL_BYTES {
        return Err(ShareError::OversizeEnvelope { len: bytes.len() });
    }
    if bytes.len() < MAGIC.len() + 2 + 8 + 8 + 8 + 4 + SIGNATURE_LEN {
        return Err(ShareError::Truncated);
    }
    let (body, signature) = bytes.split_at(bytes.len() - SIGNATURE_LEN);
    let signature: [u8; SIGNATURE_LEN] = signature.try_into().map_err(|_| ShareError::Truncated)?;
    let mut reader = Reader { bytes: body };
    if reader.take(MAGIC.len())? != MAGIC {
        return Err(ShareError::BadMagic);
    }
    let version = reader.u16()?;
    if version != VERSION {
        return Err(ShareError::UnsupportedVersion { got: version });
    }
    let key_id: [u8; 8] = reader.take(8)?.try_into().expect("8 bytes");
    let issued = reader.u64()?;
    let expires = reader.u64()?;
    // Authenticate before interpreting: any tamper in the signed body
    // (including the lifetime fields) reports as BadSignature, never
    // as a content error over untrusted bytes.
    let public = trust
        .find(&key_id)
        .ok_or_else(|| ShareError::UnknownSigner {
            key_id: hex(&key_id),
        })?;
    UnparsedPublicKey::new(&signature::ED25519, public)
        .verify(body, &signature)
        .map_err(|_| ShareError::BadSignature)?;
    if expires <= issued || expires - issued > MAX_LIFETIME_SECS {
        return Err(ShareError::BadLifetime { issued, expires });
    }
    if now_secs >= expires {
        return Err(ShareError::Expired {
            now: now_secs,
            expires,
        });
    }
    if now_secs.saturating_add(MAX_SKEW_SECS) < issued {
        return Err(ShareError::NotYetValid {
            now: now_secs,
            issued,
        });
    }
    let count = reader.u32()? as usize;
    if count > MAX_ENTRIES {
        return Err(ShareError::TooManyEntries { count });
    }
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let len = reader.u32()? as usize;
        let raw = reader.take(len)?;
        if len > MAX_ENTRY_BYTES {
            return Err(ShareError::OversizeEntry {
                tool: String::new(),
                len,
            });
        }
        let mut entry_reader = Reader { bytes: raw };
        let name = entry_reader.text()?;
        if name.is_empty() {
            return Err(ShareError::EmptyToolName);
        }
        let description = entry_reader.text()?;
        let plugin = entry_reader.text()?;
        let params = decode_schema(&mut entry_reader, &name)?;
        if !entry_reader.bytes.is_empty() {
            return Err(ShareError::TrailingBytes {
                len: entry_reader.bytes.len(),
            });
        }
        entries.push(ShareEntry {
            descriptor: ToolDescriptor {
                name,
                description,
                params,
                shaping: Default::default(),
            },
            plugin,
        });
    }
    if !reader.bytes.is_empty() {
        return Err(ShareError::TrailingBytes {
            len: reader.bytes.len(),
        });
    }
    Ok(VerifiedEnvelope {
        key_id,
        issued,
        expires,
        entries,
    })
}

/// Merges verified entries into a base list: identical entries dedupe,
/// same name with a different descriptor refuses the whole import.
pub fn merge(
    base: &[(ToolDescriptor, String)],
    imported: &[ShareEntry],
) -> Result<Vec<(ToolDescriptor, String)>, ShareError> {
    let mut merged: Vec<(ToolDescriptor, String)> = base.to_vec();
    for entry in imported {
        match merged
            .iter()
            .find(|(descriptor, _)| descriptor.name == entry.descriptor.name)
        {
            Some((descriptor, plugin))
                if descriptor == &entry.descriptor && plugin == &entry.plugin =>
            {
                continue;
            }
            Some(_) => {
                return Err(ShareError::NameCollision {
                    tool: entry.descriptor.name.clone(),
                });
            }
            None => merged.push((entry.descriptor.clone(), entry.plugin.clone())),
        }
    }
    Ok(merged)
}
