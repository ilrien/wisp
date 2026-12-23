//! Canonical codec and the versioned event envelope.
//!
//! Envelope semantics (normative, see `docs/design/core-contracts.md`):
//!
//! * An envelope binds a fact to a session and branch, a session-wide
//!   [`Sequence`], and an exactly supported [`SchemaVersion`].
//! * Serialization is minimal canonical JSON: fixed alphabetical field order,
//!   no whitespace, binary payloads base64. The byte encoding is the durable
//!   form; identifier syntax keeps member strings escape-light.
//! * Decoding is total: malformed input yields a typed error, never a panic
//!   or a silently repaired record. Unknown members are skipped for
//!   optional metadata; duplicates of known members are rejected.

use crate::errors::ErrorCategory;
use crate::ids::{BranchId, CallId, PluginId, SessionId};
use crate::versioning::{SchemaVersion, Sequence};

/// Wire tag of an event kind. New semantics require a schema revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// A user/host message entered the session.
    Message,
    /// A tool/plugin invocation was admitted for execution.
    CallAdmitted,
    /// An admitted call reached a terminal outcome.
    CallSettled,
    /// One provider call's billed usage: tokens, cost estimate,
    /// latency (EVE-55 ledger; payload is `CallUsage` JSON).
    Usage,
    /// A durable plugin custom entry (original bytes preserved upstream).
    Custom,
}

impl EventKind {
    /// Stable wire tag.
    pub const fn tag(self) -> &'static str {
        match self {
            EventKind::Message => "message",
            EventKind::CallAdmitted => "call_admitted",
            EventKind::CallSettled => "call_settled",
            EventKind::Usage => "usage",
            EventKind::Custom => "custom",
        }
    }

    /// Parses the canonical tag; unknown tags yield `None`.
    pub fn from_tag(tag: &str) -> Option<Self> {
        Some(match tag {
            "message" => EventKind::Message,
            "call_admitted" => EventKind::CallAdmitted,
            "call_settled" => EventKind::CallSettled,
            "usage" => EventKind::Usage,
            "custom" => EventKind::Custom,
            _ => return None,
        })
    }
}

/// The v0 event envelope: identity, ordering and schema in one record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventEnvelope {
    /// Session this fact belongs to.
    pub session: SessionId,
    /// Branch within the session; unused at M0 but reserved from day one to
    /// avoid a later migration retrofit.
    pub branch: BranchId,
    /// Session-wide sequence across branches, starting at 1; 0 is reserved.
    pub sequence: Sequence,
    /// Prior fact in this session forming the branch ancestry; absent at root.
    pub parent: Option<Sequence>,
    /// Payload tag.
    pub kind: EventKind,
    /// The call this event concerns (`CallAdmitted`/`CallSettled`).
    pub call: Option<CallId>,
    /// The plugin involved, when any.
    pub plugin: Option<PluginId>,
    /// Journal/wire schema version of this record.
    pub schema: SchemaVersion,
    /// Opaque payload bytes; core interprets them in later milestones.
    pub payload: Vec<u8>,
}

/// Everything that can go wrong while decoding an envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// Input is not valid UTF-8.
    NotUtf8,
    /// A required member is missing.
    MissingField(&'static str),
    /// A member has an invalid value (also used for duplicate members).
    InvalidValue {
        field: &'static str,
        category: ErrorCategory,
    },
    /// The record's schema version is not acceptable to this reader.
    IncompatibleSchema(SchemaVersion),
    /// The input is not exactly one complete envelope object (trailing bytes
    /// after the object, or the record ends before the object does).
    TrailingBytes,
}

impl core::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            DecodeError::NotUtf8 => write!(f, "envelope is not valid UTF-8"),
            DecodeError::MissingField(name) => write!(f, "missing field `{name}`"),
            DecodeError::InvalidValue { field, .. } => {
                write!(f, "invalid value for field `{field}`")
            }
            DecodeError::IncompatibleSchema(v) => {
                write!(f, "incompatible schema version {v}")
            }
            DecodeError::TrailingBytes => write!(f, "trailing bytes after envelope"),
        }
    }
}

impl std::error::Error for DecodeError {}

fn invalid(field: &'static str) -> DecodeError {
    DecodeError::InvalidValue {
        field,
        category: ErrorCategory::InvalidInput,
    }
}

// ---------------------------------------------------------------------------
// base64 (standard alphabet, padded) for opaque payloads
// ---------------------------------------------------------------------------

/// Maximum input size accepted by the decoder, before UTF-8 parsing/allocation.
pub const MAX_ENVELOPE_BYTES: usize = 1_048_576;

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64, with padding.
///
/// Public because it is *the* byte-to-text encoding: the envelope
/// wire form below and every crate that projects an event onto a byte
/// transport must encode a payload the same way, or a consumer that
/// decoded one stream could not decode the next.
pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Standard base64, with padding — the decoder for [`b64_encode`].
///
/// Public because it is *the* text-to-byte encoding: a reader that
/// decodes one stream must decode the next the same way. The decoder
/// is strict — a non-canonical encoding is refused rather than
/// accepted — so a decoded value has exactly one encoding.
pub fn b64_decode(text: &str) -> Option<Vec<u8>> {
    let raw = text.as_bytes();
    let pad = raw.iter().rev().take_while(|&&b| b == b'=').count();
    let body = &raw[..raw.len() - pad];
    if pad > 2 || !(body.len() + pad).is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    for chunk in body.chunks(4) {
        let mut n: u32 = 0;
        for (idx, &c) in chunk.iter().enumerate() {
            let v = b64_val(c)?;
            n |= v << (18 - 6 * idx);
        }
        out.push((n >> 16) as u8);
        if chunk.len() > 2 {
            out.push((n >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(n as u8);
        }
    }
    // Reject nonzero pad bits and alternate/noncanonical padding encodings.
    if b64_encode(&out) != text {
        return None;
    }
    Some(out)
}

fn b64_val(c: u8) -> Option<u32> {
    Some(match c {
        b'A'..=b'Z' => u32::from(c - b'A'),
        b'a'..=b'z' => u32::from(c - b'a') + 26,
        b'0'..=b'9' => u32::from(c - b'0') + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// encode
// ---------------------------------------------------------------------------

/// Writes `value` as a quoted, escaped JSON string.
///
/// Public because it is *the* escaper: the envelope encoder below and
/// every crate that projects an event onto a byte transport (the queue's
/// NDJSON event stream) must escape a value the same way, or two
/// surfaces would disagree about what a string is.
pub fn write_json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch as u32 {
            0x22 => out.push_str("\\\""),
            0x5c => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            0x0a => out.push_str("\\n"),
            0x0d => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            code @ 0x00..=0x1f => out.push_str(&format!("\\u{code:04x}")),
            _ => out.push(ch),
        }
    }
    out.push('"');
}

/// Encodes an envelope to its canonical wire form (stable bytes for equal
/// values; alphabetical member order, no whitespace, base64 payload).
#[must_use]
pub fn encode_envelope(env: &EventEnvelope) -> String {
    let mut out = String::with_capacity(160 + env.payload.len());
    out.push('{');
    let field = |out: &mut String, name: &str, first: &mut bool| {
        if !*first {
            out.push(',');
        }
        *first = false;
        write_json_string(out, name);
        out.push(':');
    };
    let mut first = true;
    field(&mut out, "branch", &mut first);
    write_json_string(&mut out, env.branch.as_str());
    if let Some(call) = &env.call {
        field(&mut out, "call", &mut first);
        write_json_string(&mut out, call.as_str());
    }
    field(&mut out, "kind", &mut first);
    write_json_string(&mut out, env.kind.tag());
    if let Some(parent) = env.parent {
        field(&mut out, "parent", &mut first);
        out.push_str(&parent.get().to_string());
    }
    field(&mut out, "payload", &mut first);
    write_json_string(&mut out, &b64_encode(&env.payload));
    if let Some(plugin) = &env.plugin {
        field(&mut out, "plugin", &mut first);
        write_json_string(&mut out, plugin.as_str());
    }
    field(&mut out, "schema", &mut first);
    write_json_string(&mut out, &env.schema.to_string());
    field(&mut out, "sequence", &mut first);
    out.push_str(&env.sequence.get().to_string());
    field(&mut out, "session", &mut first);
    write_json_string(&mut out, env.session.as_str());
    out.push('}');
    out
}

// ---------------------------------------------------------------------------
// decode
// ---------------------------------------------------------------------------

struct Reader<'a> {
    text: &'a str,
    pos: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), DecodeError> {
        self.skip_ws();
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(DecodeError::TrailingBytes)
        }
    }

    /// Reads one JSON string token (assumes the cursor is at `"`).
    /// Truncation inside or after a string is an incomplete record.
    fn string(&mut self) -> Result<String, DecodeError> {
        self.skip_ws();
        if self.peek() != Some(b'"') {
            return Err(invalid("string"));
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.peek().ok_or_else(|| invalid("escape"))?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self
                                .text
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| invalid("u-escape"))?;
                            // Numeric parsers accept syntax (such as a leading '+')
                            // that JSON Unicode escapes forbid. Validate grammar first.
                            if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                                return Err(invalid("u-escape"));
                            }
                            self.pos += 4;
                            let code =
                                u16::from_str_radix(hex, 16).map_err(|_| invalid("u-escape"))?;
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| invalid("u-escape"))?;
                            out.push(ch);
                        }
                        _ => return Err(invalid("escape")),
                    }
                }
                0x00..=0x1f => return Err(invalid("string_control")),
                _ => {
                    let ch = self.text[self.pos..]
                        .chars()
                        .next()
                        .ok_or_else(|| invalid("utf8"))?;
                    self.pos += ch.len_utf8();
                    out.push(ch);
                }
            }
        }
        Err(invalid("unterminated"))
    }

    fn unsigned(&mut self) -> Result<u64, DecodeError> {
        self.skip_ws();
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if start == self.pos {
            return Err(invalid("number"));
        }
        if self.pos - start > 1 && self.text.as_bytes()[start] == b'0' {
            return Err(invalid("number"));
        }
        self.text[start..self.pos]
            .parse::<u64>()
            .map_err(|_| invalid("number"))
    }

    fn digits(&mut self) -> Result<(), DecodeError> {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            Err(invalid("number"))
        } else {
            Ok(())
        }
    }

    fn literal(&mut self, word: &str) -> Result<(), DecodeError> {
        self.skip_ws();
        if self.text[self.pos..].starts_with(word) {
            self.pos += word.len();
            Ok(())
        } else {
            Err(invalid("literal"))
        }
    }

    /// Skips one arbitrary JSON value (forward-minor unknown members).
    fn skip_value(&mut self, depth: usize) -> Result<(), DecodeError> {
        if depth >= 32 {
            return Err(invalid("nesting_limit"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                self.string()?;
                Ok(())
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.string()?;
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(invalid("object")),
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => return Err(invalid("array")),
                    }
                }
            }
            Some(b't') => self.literal("true"),
            Some(b'f') => self.literal("false"),
            Some(b'n') => self.literal("null"),
            Some(b'-') | Some(b'0'..=b'9') => {
                if self.peek() == Some(b'-') {
                    self.pos += 1;
                }
                let start = self.pos;
                self.digits()?;
                if self.pos - start > 1 && self.text.as_bytes()[start] == b'0' {
                    return Err(invalid("number"));
                }
                if self.peek() == Some(b'.') {
                    self.pos += 1;
                    self.digits()?;
                }
                if matches!(self.peek(), Some(b'e' | b'E')) {
                    self.pos += 1;
                    if matches!(self.peek(), Some(b'+' | b'-')) {
                        self.pos += 1;
                    }
                    self.digits()?;
                }
                Ok(())
            }
            _ => Err(DecodeError::TrailingBytes),
        }
    }
}

fn parse_schema(text: &str) -> Option<SchemaVersion> {
    let (major, minor) = text.split_once('.')?;
    let version = SchemaVersion {
        major: major.parse().ok()?,
        minor: minor.parse().ok()?,
    };
    (version.to_string() == text).then_some(version)
}

/// Decodes exactly one canonical envelope from `input`.
///
/// # Errors
/// Returns a typed [`DecodeError`] for malformed or incompatible input.
pub fn decode_envelope(input: &[u8]) -> Result<EventEnvelope, DecodeError> {
    if input.len() > MAX_ENVELOPE_BYTES {
        return Err(invalid("envelope_size"));
    }
    let text = core::str::from_utf8(input).map_err(|_| DecodeError::NotUtf8)?;
    let mut r = Reader { text, pos: 0 };
    r.expect(b'{')?;
    // Duplicate known members are rejected: canonical form has each exactly once.
    let mut seen: u16 = 0;
    const BITS: [&str; 9] = [
        "branch", "call", "kind", "parent", "payload", "plugin", "schema", "sequence", "session",
    ];
    let mut parent = None;
    let mut branch = None;
    let mut call = None;
    let mut kind = None;
    let mut payload = None;
    let mut plugin = None;
    let mut schema = None;
    let mut sequence = None;
    let mut session = None;
    r.skip_ws();
    if r.peek() == Some(b'}') {
        r.pos += 1;
    } else {
        loop {
            let name = r.string()?;
            r.expect(b':')?;
            if let Some(bit) = BITS.iter().position(|known| *known == name) {
                let flag = 1u16 << bit;
                if seen & flag != 0 {
                    return Err(invalid(BITS[bit]));
                }
                seen |= flag;
                match BITS[bit] {
                    "branch" => branch = Some(r.string()?),
                    "call" => {
                        r.skip_ws();
                        if r.peek() == Some(b'n') {
                            r.literal("null")?;
                        } else {
                            call = Some(r.string()?);
                        }
                    }
                    "kind" => {
                        let tag = r.string()?;
                        kind = Some(EventKind::from_tag(&tag).ok_or_else(|| invalid("kind"))?);
                    }
                    "parent" => {
                        parent = Some(Sequence::new(r.unsigned()?).map_err(|_| invalid("parent"))?);
                    }
                    "payload" => {
                        let encoded = r.string()?;
                        payload = Some(b64_decode(&encoded).ok_or_else(|| invalid("payload"))?);
                    }
                    "plugin" => {
                        r.skip_ws();
                        if r.peek() == Some(b'n') {
                            r.literal("null")?;
                        } else {
                            plugin = Some(r.string()?);
                        }
                    }
                    "schema" => {
                        let text = r.string()?;
                        schema = Some(parse_schema(&text).ok_or_else(|| invalid("schema"))?);
                    }
                    "sequence" => {
                        r.skip_ws();
                        let raw = r.unsigned()?;
                        sequence = Some(Sequence::new(raw).map_err(|_| invalid("sequence"))?);
                    }
                    "session" => session = Some(r.string()?),
                    _ => unreachable!("known field handled above"),
                }
            } else {
                r.skip_value(0)?;
            }
            r.skip_ws();
            match r.peek() {
                Some(b',') => {
                    r.pos += 1;
                }
                Some(b'}') => {
                    r.pos += 1;
                    break;
                }
                _ => return Err(DecodeError::TrailingBytes),
            }
            r.skip_ws();
        }
    }
    // Record boundary: trailing bytes, including whitespace, are rejected.
    // Internal whitespace is accepted; only the encoder promises canonical bytes.
    if r.pos != text.len() {
        return Err(DecodeError::TrailingBytes);
    }
    let schema = schema.ok_or(DecodeError::MissingField("schema"))?;
    // The journal reader is v1: it accepts v1 and previous-version
    // v0 records (same shape, see `docs/design/compat-matrix-v0.md`);
    // anything else is refused, never partially replayed.
    if !SchemaVersion::V1.accepts(schema) {
        return Err(DecodeError::IncompatibleSchema(schema));
    }
    let missing = |name| DecodeError::MissingField(name);
    let sequence = sequence.ok_or(missing("sequence"))?;
    if parent.is_some_and(|p| p >= sequence) {
        return Err(invalid("parent"));
    }
    Ok(EventEnvelope {
        session: SessionId::new(session.ok_or(missing("session"))?)
            .map_err(|_| invalid("session"))?,
        branch: BranchId::new(branch.ok_or(missing("branch"))?).map_err(|_| invalid("branch"))?,
        sequence,
        parent,
        kind: kind.ok_or(missing("kind"))?,
        call: call
            .map(|raw| CallId::new(raw).map_err(|_| invalid("call")))
            .transpose()?,
        plugin: plugin
            .map(|raw| PluginId::new(raw).map_err(|_| invalid("plugin")))
            .transpose()?,
        schema,
        payload: payload.ok_or(missing("payload"))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> EventEnvelope {
        EventEnvelope {
            session: SessionId::new("sess-1").expect("valid"),
            branch: BranchId::new("main").expect("valid"),
            sequence: Sequence::new(7).expect("valid"),
            parent: None,
            kind: EventKind::CallSettled,
            call: Some(CallId::new("call-9").expect("valid")),
            plugin: Some(PluginId::new("fs-tools").expect("valid")),
            schema: SchemaVersion::V0,
            payload: b"hello".to_vec(),
        }
    }

    #[test]
    fn canonical_bytes_are_stable_and_field_ordered() {
        let encoded = encode_envelope(&sample());
        assert_eq!(
            encoded,
            "{\"branch\":\"main\",\"call\":\"call-9\",\"kind\":\"call_settled\",\
             \"payload\":\"aGVsbG8=\",\"plugin\":\"fs-tools\",\"schema\":\"0.1\",\
             \"sequence\":7,\"session\":\"sess-1\"}"
        );
        assert_eq!(encode_envelope(&sample()), encoded);
    }

    #[test]
    fn round_trip_preserves_all_fields() {
        let decoded = decode_envelope(encode_envelope(&sample()).as_bytes()).expect("decode");
        assert_eq!(decoded, sample());
        let minimal = EventEnvelope {
            call: None,
            plugin: None,
            payload: Vec::new(),
            ..sample()
        };
        assert_eq!(
            decode_envelope(encode_envelope(&minimal).as_bytes()).expect("decode"),
            minimal
        );
    }

    #[test]
    fn payload_is_base64_in_wire_form() {
        let mut env = sample();
        env.payload = vec![0x00, 0xff, 0x10];
        let encoded = encode_envelope(&env);
        assert!(encoded.contains("\"payload\":\"AP8Q\""));
        assert_eq!(decode_envelope(encoded.as_bytes()).expect("decode"), env);
    }

    #[test]
    fn invalid_inputs_are_typed_not_panics() {
        assert_eq!(decode_envelope(b"\xff\xfe"), Err(DecodeError::NotUtf8));
        assert_eq!(
            decode_envelope(b"not json"),
            Err(DecodeError::TrailingBytes)
        );
        let raw = encode_envelope(&sample());
        let bad = raw.replace("\"sequence\":7", "\"sequence\":0");
        assert_eq!(decode_envelope(bad.as_bytes()), Err(invalid("sequence")));
        let bad = raw.replace("\"kind\":\"call_settled\"", "\"kind\":\"zzz\"");
        assert_eq!(decode_envelope(bad.as_bytes()), Err(invalid("kind")));
        let bad = raw.replace("\"schema\":\"0.1\"", "\"schema\":\"zero\"");
        assert_eq!(decode_envelope(bad.as_bytes()), Err(invalid("schema")));
        let bad = raw.replace("\"payload\":\"aGVsbG8=\"", "\"payload\":\"!!\"");
        assert_eq!(decode_envelope(bad.as_bytes()), Err(invalid("payload")));
        let bad = raw.replace("\"session\":\"sess-1\"", "\"session\":\"\"");
        assert_eq!(decode_envelope(bad.as_bytes()), Err(invalid("session")));
        assert_eq!(
            decode_envelope(&raw.as_bytes()[..raw.len() - 2]),
            Err(invalid("unterminated"))
        );
        let extra = format!("{raw} ");
        assert_eq!(
            decode_envelope(extra.as_bytes()),
            Err(DecodeError::TrailingBytes)
        );
        let dup = raw.replace("\"sequence\":7", "\"sequence\":7,\"sequence\":8");
        assert_eq!(decode_envelope(dup.as_bytes()), Err(invalid("sequence")));
        let missing = raw.replace("\"kind\":\"call_settled\",", "");
        assert_eq!(
            decode_envelope(missing.as_bytes()),
            Err(DecodeError::MissingField("kind"))
        );
    }

    #[test]
    fn schema_gate_accepts_v0_and_v1_refuses_beyond() {
        let mut v0 = sample();
        v0.schema = SchemaVersion::V0;
        let encoded = encode_envelope(&v0);
        assert_eq!(
            decode_envelope(encoded.as_bytes())
                .expect("v0 replays")
                .schema,
            SchemaVersion::V0
        );
        let mut v1 = sample();
        v1.schema = SchemaVersion::V1;
        let encoded = encode_envelope(&v1);
        assert_eq!(
            decode_envelope(encoded.as_bytes())
                .expect("v1 replays")
                .schema,
            SchemaVersion::V1
        );
    }

    #[test]
    fn schema_gate_is_enforced_at_decode() {
        let mut env = sample();
        env.schema = SchemaVersion { major: 2, minor: 0 };
        let encoded = encode_envelope(&env);
        assert_eq!(
            decode_envelope(encoded.as_bytes()),
            Err(DecodeError::IncompatibleSchema(SchemaVersion {
                major: 2,
                minor: 0
            }))
        );
    }

    #[test]
    fn unknown_members_are_forward_compatible() {
        let raw = encode_envelope(&sample());
        // Optional metadata cannot change the semantics of this exact schema.
        let extended = raw.replace(
            "\"branch\":",
            "\"branch_x\":true,\"new_map\":{\"a\":[1,2]},\"branch\":",
        );
        let decoded = decode_envelope(extended.as_bytes()).expect("decode");
        assert_eq!(decoded, sample());
    }
}
