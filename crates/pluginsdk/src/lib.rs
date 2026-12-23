//! Wisp plugin SDK for Rust (protocol v0 ABI).
//!
//! Standard library only, zero dependencies. Owns the v0 subprocess
//! wire (`docs/design/plugin-protocol-v0.md`): LF-delimited UTF-8
//! JSON, strict base64 data envelopes, single opening handshake,
//! fail-fast exit 64 on malformed input, exit 0 on EOF.
//!
//! The plugin implements [`Handler`] (`on_call` / `on_notify`);
//! [`run`] drives the loop over stdin/stdout, while
//! [`run_on`] drives the same loop over any reader/writer pair
//! (hermetic tests, embeddings). A call answers [`Action::Reply`]
//! with bytes, [`Action::Error`] for a correlated plugin error,
//! [`Action::Deferred`] to leave the call open (a later notify
//! settles the id through [`Plugin::reply_error`] / [`reply`]), or
//! [`Action::Abort`] to fail fast like a malformed frame would.
//!
//! Input is parsed as bounded JSON before dispatch. The parser rejects
//! duplicate object members, trailing data, invalid Unicode escapes,
//! and excessive nesting; the v0 profile then requires the exact
//! method/params/id/data shape. This prevents nested text or duplicate
//! keys from being mistaken for top-level protocol fields.
//!
//! This file is the single source of truth for the Rust starter
//! template: `templates/plugin-rust/src/sdk.rs` must stay
//! byte-identical (enforced by `tests/sync.rs`).

use std::collections::BTreeMap;
use std::io::{Read, Write};

pub const PROTOCOL: &str = "0.1.0";

/// The other protocol label a host may offer.
///
/// The wire accepts both: `0.1.0` (v0) and `1.0.0` (v1) mean the same
/// framing, and the contract map says so. The SDK compared only the
/// declared label, so a host that offered v1 killed every SDK-based
/// plugin at startup with exit 64 — a silent plugin death instead of
/// a named version mismatch.
pub const ALSO_ACCEPTED_PROTOCOL: &str = "1.0.0";
pub const MAX_LINE: usize = 1_048_576;
pub const UNKNOWN_METHOD_CODE: i64 = -32601;
pub const CANCELLED_CODE: i64 = -32000;

/// One incoming call. `frame` is the raw request line; [`Call::data`]
/// decodes its base64 `data` envelope.
#[derive(Debug, Clone)]
pub struct Call {
    pub id: String,
    pub method: String,
    pub frame: String,
}

impl Call {
    pub fn data(&self) -> Option<Vec<u8>> {
        let value = parse_json(&self.frame).ok()?;
        let object = object(value).ok()?;
        data(object.get("params").cloned()?).ok()
    }
}

/// What a call handler answers.
#[derive(Debug)]
pub enum Action {
    Reply(Vec<u8>),
    Error(i64, String),
    Deferred,
    Abort(i32),
}

/// Plugin-side dispatch. Unknown methods should answer
/// `Action::Error(UNKNOWN_METHOD_CODE, "unknown_method")`.
pub trait Handler<W: Write> {
    fn on_call(&mut self, plug: &mut Plugin<W>, call: &Call) -> Action;
    fn on_notify(&mut self, plug: &mut Plugin<W>, method: &str);
}

/// Frame emitter: canonical member order, one LF-terminated line.
#[derive(Debug)]
pub struct Plugin<W: Write> {
    out: W,
}

impl<W: Write> Plugin<W> {
    /// Writes one frame. A closed pipe (the host went away) is
    /// silence, not a panic: the contract is exit 0 on EOF, and
    /// a panicking emitter would exit 101 with noise the host
    /// already stopped reading. The read loop ends on EOF and
    /// the process exits cleanly.
    fn emit(&mut self, line: &str) {
        let _ = self.out.write_all(line.as_bytes());
        let _ = self.out.write_all(b"\n");
        let _ = self.out.flush();
    }

    pub fn reply(&mut self, id: &str, raw: &[u8]) {
        // The host codec refuses any inbound id that is not a `token`,
        // so emitting one would poison the connection with a frame the
        // consumer cannot decode. Refuse loudly here instead.
        assert!(token(id), "reply id {id:?} is not a token the host accepts");
        self.emit(&format!(
            "{{\"id\":\"{id}\",\"jsonrpc\":\"2.0\",\"result\":{{\"data\":\"{}\"}}}}",
            encode64(raw)
        ));
    }

    pub fn reply_error(&mut self, id: &str, code: i64, message: &str) {
        // The consuming codec at `crates/pluginapi/src/framing.rs`
        // validates `message` with `token(&error.message, 1024)` and
        // parses `code` as `i32`. A plugin that echoes user input
        // into an error message — a path or command containing
        // `"`, a newline, a byte above 0x7e, or more than 1024
        // bytes — makes `decode_frame` return `Malformed` or
        // `InvalidValue`, `FrameDecoder` sets `failed` permanently,
        // and the host kills and reaps the child and fails the
        // call as a protocol violation rather than a correlated
        // error. The guide's contract
        // (`docs/community/plugin-guide.md:150-162`) is that an
        // error answer keeps the child alive. The fix is to
        // clamp/validate in `reply_error` so the producing side
        // cannot emit frames the consuming side refuses.
        let message = sanitize_error_message(message);
        let code = clamp_error_code(code);
        // Same producing-side bar as `reply`: the codec refuses a
        // non-token id, so never emit one.
        assert!(token(id), "reply id {id:?} is not a token the host accepts");
        self.emit(&format!(
            "{{\"error\":{{\"code\":{code},\"message\":\"{message}\"}},\"id\":\"{id}\",\"jsonrpc\":\"2.0\"}}"
        ));
    }
}

/// Runs the loop over stdin/stdout until EOF (returns 0) or a
/// fail-fast abort.
pub fn run(handler: &mut impl Handler<std::io::StdoutLock<'static>>) -> i32 {
    let stdin = std::io::stdin();
    let mut input = stdin.lock();
    let stdout = std::io::stdout();
    let output = stdout.lock();
    run_on(&mut input, output, handler)
}

/// Runs the loop over an explicit reader/writer pair until EOF
/// (returns 0) or a fail-fast abort. Same semantics as [`run`].
pub fn run_on<R: Read, W: Write>(input: R, output: W, handler: &mut impl Handler<W>) -> i32 {
    run_inner(input, output, handler)
}

#[derive(Debug, Clone, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

struct JsonReader<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> JsonReader<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), ()> {
        self.ws();
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(())
        }
    }

    fn hex4(&mut self) -> Result<u16, ()> {
        let mut value = 0u16;
        for _ in 0..4 {
            let byte = self.peek().ok_or(())?;
            self.pos += 1;
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err(()),
            };
            value = value * 16 + u16::from(digit);
        }
        Ok(value)
    }

    fn string(&mut self) -> Result<String, ()> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let byte = self.peek().ok_or(())?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = self.peek().ok_or(())?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let scalar = if (0xd800..=0xdbff).contains(&first) {
                                if !self.text[self.pos..].starts_with("\\u") {
                                    return Err(());
                                }
                                self.pos += 2;
                                let second = self.hex4()?;
                                if !(0xdc00..=0xdfff).contains(&second) {
                                    return Err(());
                                }
                                0x1_0000
                                    + ((u32::from(first) - 0xd800) << 10)
                                    + (u32::from(second) - 0xdc00)
                            } else if (0xdc00..=0xdfff).contains(&first) {
                                return Err(());
                            } else {
                                u32::from(first)
                            };
                            out.push(char::from_u32(scalar).ok_or(())?);
                        }
                        _ => return Err(()),
                    }
                }
                0x00..=0x1f => return Err(()),
                _ => {
                    let ch = self.text[self.pos - 1..].chars().next().ok_or(())?;
                    out.push(ch);
                    self.pos += ch.len_utf8() - 1;
                }
            }
        }
    }

    fn number(&mut self) -> Result<JsonValue, ()> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(()),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            let before = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if before == self.pos {
                return Err(());
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let before = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if before == self.pos {
                return Err(());
            }
        }
        Ok(JsonValue::Number(self.text[start..self.pos].to_string()))
    }

    fn value(&mut self, depth: usize) -> Result<JsonValue, ()> {
        if depth >= 32 {
            return Err(());
        }
        self.ws();
        match self.peek().ok_or(())? {
            b'"' => Ok(JsonValue::String(self.string()?)),
            b'{' => {
                self.pos += 1;
                let mut members = BTreeMap::new();
                self.ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(JsonValue::Object(members));
                }
                loop {
                    let key = self.string()?;
                    self.expect(b':')?;
                    let value = self.value(depth + 1)?;
                    if members.insert(key, value).is_some() {
                        return Err(());
                    }
                    self.ws();
                    match self.peek() {
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(JsonValue::Object(members));
                        }
                        Some(b',') => self.pos += 1,
                        _ => return Err(()),
                    }
                }
            }
            b'[' => {
                self.pos += 1;
                let mut values = Vec::new();
                self.ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(JsonValue::Array(values));
                }
                loop {
                    values.push(self.value(depth + 1)?);
                    self.ws();
                    match self.peek() {
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(JsonValue::Array(values));
                        }
                        Some(b',') => self.pos += 1,
                        _ => return Err(()),
                    }
                }
            }
            b'-' | b'0'..=b'9' => self.number(),
            b't' if self.text[self.pos..].starts_with("true") => {
                self.pos += 4;
                Ok(JsonValue::Bool(true))
            }
            b'f' if self.text[self.pos..].starts_with("false") => {
                self.pos += 5;
                Ok(JsonValue::Bool(false))
            }
            b'n' if self.text[self.pos..].starts_with("null") => {
                self.pos += 4;
                Ok(JsonValue::Null)
            }
            _ => Err(()),
        }
    }
}

fn parse_json(text: &str) -> Result<JsonValue, ()> {
    let mut reader = JsonReader { text, pos: 0 };
    let value = reader.value(0)?;
    reader.ws();
    if reader.pos != text.len() {
        return Err(());
    }
    Ok(value)
}

fn object(value: JsonValue) -> Result<BTreeMap<String, JsonValue>, ()> {
    match value {
        JsonValue::Object(members) => Ok(members),
        _ => Err(()),
    }
}

fn string(value: &JsonValue) -> Result<String, ()> {
    match value {
        JsonValue::String(text) => Ok(text.clone()),
        _ => Err(()),
    }
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| (32..=126).contains(&byte) && byte != b'"' && byte != b'\\')
}

/// The maximum length of an error message, matching the consuming
/// codec's `token(&error.message, 1024)` check at
/// `crates/pluginapi/src/framing.rs:130`.
const ERROR_MESSAGE_MAX: usize = 1024;

/// The replacement byte for characters that fail the
/// `token(..., 1024)` check (control bytes, bytes above 0x7e,
/// and the JSON string delimiters `"` and `\`). The consuming
/// codec's check is `byte in 32..=126 && byte != b'"' && byte != b'\\'`,
/// so `?` (0x3f) is the natural substitution: it is printable,
/// not a delimiter, and reads as a clear "this character was
/// sanitized" marker.
const ERROR_MESSAGE_REPLACEMENT: char = '?';

/// Sanitize an error message so the produced frame passes the
/// consuming codec's `token(..., 1024)` check. Characters that
/// fail the check are replaced with `?`, and the result is
/// truncated to `ERROR_MESSAGE_MAX` bytes. An empty message
/// is replaced with `"error"` so the consuming codec's
/// `!s.is_empty()` check (framing.rs:95) still passes.
fn sanitize_error_message(message: &str) -> String {
    let mut out = String::with_capacity(message.len().min(ERROR_MESSAGE_MAX));
    for byte in message.bytes() {
        if out.len() >= ERROR_MESSAGE_MAX {
            break;
        }
        if (32..=126).contains(&byte) && byte != b'"' && byte != b'\\' {
            out.push(byte as char);
        } else {
            out.push(ERROR_MESSAGE_REPLACEMENT);
        }
    }
    if out.is_empty() {
        out.push_str("error");
    }
    out
}

/// Clamp an error code to the consuming codec's `i32` range.
/// The SDK exposes `code` as `i64` because the JSON-RPC spec
/// allows it, but the host parses it as `i32`
/// (`crates/pluginapi/src/framing.rs:340-350`). A value
/// outside `i32` would make `decode_frame` return
/// `FrameError::InvalidValue("code")` and poison the
/// connection. The clamp is saturating, not wrapping, so a
/// plugin that passes `i64::MAX` gets `i32::MAX` (the closest
/// representable value), and `i64::MIN` gets `i32::MIN`.
fn clamp_error_code(code: i64) -> i32 {
    if code > i32::MAX as i64 {
        i32::MAX
    } else if code < i32::MIN as i64 {
        i32::MIN
    } else {
        code as i32
    }
}

fn data(value: JsonValue) -> Result<Vec<u8>, ()> {
    let mut members = object(value)?;
    if members.contains_key("protocol") {
        return Err(());
    }
    let encoded = string(&members.remove("data").ok_or(())?)?;
    decode64(encoded.as_bytes()).ok_or(())
}

enum Incoming {
    Handshake { id: String },
    Message { id: Option<String>, method: String },
}

fn incoming(text: &str, handshaked: bool) -> Result<Incoming, ()> {
    let members = object(parse_json(text)?)?;
    if string(members.get("jsonrpc").ok_or(())?)? != "2.0" {
        return Err(());
    }
    let method_value = members.get("method").ok_or(())?;
    let method = string(method_value)?;
    if members.contains_key("result") || members.contains_key("error") {
        return Err(());
    }
    let id = match members.get("id") {
        None => None,
        Some(value) => {
            let id = string(value)?;
            if !token(&id) {
                return Err(());
            }
            Some(id)
        }
    };
    let params = members.get("params").ok_or(())?.clone();
    if method == "eve/handshake" {
        if handshaked {
            return Err(());
        }
        let id = id.ok_or(())?;
        let params = object(params)?;
        let protocol = string(params.get("protocol").ok_or(())?)?;
        if params.contains_key("data") || protocol != PROTOCOL && protocol != ALSO_ACCEPTED_PROTOCOL
        {
            return Err(());
        }
        return Ok(Incoming::Handshake { id });
    }
    if !handshaked || method == "eve/handshake" || !token(&method) {
        return Err(());
    }
    let _ = data(params)?;
    Ok(Incoming::Message { id, method })
}

fn run_inner<R: Read, W: Write>(mut input: R, output: W, handler: &mut impl Handler<W>) -> i32 {
    let mut plug = Plugin { out: output };
    let mut handshaked = false;
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut taken = 0usize;
        loop {
            let mut byte = [0u8; 1];
            match input.read(&mut byte) {
                Ok(0) => break,
                Ok(_) => {
                    line.push(byte[0]);
                    taken += 1;
                    if taken > MAX_LINE {
                        return 64;
                    }
                    if byte[0] == b'\n' {
                        break;
                    }
                }
                Err(_) => return 64,
            }
        }
        if line.is_empty() {
            return 0;
        }
        if !line.ends_with(b"\n") {
            return 64;
        }
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        if line.contains(&b'\n') || line.contains(&b'\r') {
            return 64;
        }
        if line.is_empty() {
            continue;
        }
        let text = match std::str::from_utf8(&line) {
            Ok(text) => text,
            Err(_) => return 64,
        };
        match incoming(text, handshaked) {
            Ok(Incoming::Handshake { id }) => {
                handshaked = true;
                // `incoming` already enforced `token(&id)`; assert the
                // invariant at the emit site so the two cannot drift.
                assert!(
                    token(&id),
                    "reply id {id:?} is not a token the host accepts"
                );
                plug.emit(&format!(
                    "{{\"id\":\"{id}\",\"jsonrpc\":\"2.0\",\"result\":{{\"protocol\":\"{PROTOCOL}\"}}}}"
                ));
            }
            Ok(Incoming::Message { id, method }) => {
                let Some(id) = id else {
                    handler.on_notify(&mut plug, &method);
                    continue;
                };
                let call = Call {
                    id,
                    method,
                    frame: text.to_string(),
                };
                match handler.on_call(&mut plug, &call) {
                    Action::Reply(raw) => plug.reply(&call.id, &raw),
                    Action::Error(code, message) => plug.reply_error(&call.id, code, &message),
                    Action::Deferred => {}
                    Action::Abort(code) => return code,
                }
            }
            Err(()) => return 64,
        }
    }
}

pub fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|window| window == needle)
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let a = chunk[0] as u32;
        let b = *chunk.get(1).unwrap_or(&0) as u32;
        let c = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (a << 16) | (b << 8) | c;
        out.push(B64[((triple >> 18) & 63) as usize] as char);
        out.push(B64[((triple >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64[((triple >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[(triple & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn decode_value(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Strict canonical base64 (standard alphabet, correct padding).
pub fn decode64(input: &[u8]) -> Option<Vec<u8>> {
    if input.is_empty() {
        return Some(Vec::new());
    }
    #[allow(clippy::manual_is_multiple_of)]
    if input.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    for chunk in input.chunks(4) {
        let pad = chunk.iter().rev().take_while(|c| **c == b'=').count();
        if pad > 2 {
            return None;
        }
        let mut sextets = [0u8; 4];
        for (i, c) in chunk.iter().enumerate() {
            if *c == b'=' {
                if i < 4 - pad {
                    return None;
                }
            } else {
                if i >= 4 - pad && pad > 0 {
                    return None;
                }
                sextets[i] = decode_value(*c)?;
            }
        }
        let triple = ((sextets[0] as u32) << 18)
            | ((sextets[1] as u32) << 12)
            | ((sextets[2] as u32) << 6)
            | (sextets[3] as u32);
        out.push((triple >> 16) as u8);
        if pad < 2 {
            out.push((triple >> 8) as u8);
        }
        if pad < 1 {
            out.push(triple as u8);
        }
    }
    if encode64(&out).as_bytes() != input {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plug() -> Plugin<Vec<u8>> {
        Plugin { out: Vec::new() }
    }

    #[test]
    fn reply_emits_a_token_id_frame() {
        let mut plug = plug();
        plug.reply("abc-1", b"hi");
        let line = String::from_utf8(plug.out).expect("frame is UTF-8");
        assert!(
            line.contains("\"id\":\"abc-1\""),
            "token id survives the emit: {line}"
        );
    }

    #[test]
    #[should_panic(expected = "is not a token the host accepts")]
    fn reply_refuses_a_non_token_id() {
        plug().reply("bad\"id", b"hi");
    }

    #[test]
    #[should_panic(expected = "is not a token the host accepts")]
    fn reply_error_refuses_a_non_token_id() {
        plug().reply_error("bad\nid", 0, "ok");
    }
}
