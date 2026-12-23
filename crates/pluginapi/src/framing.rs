//! JSON-RPC 2.0 profile for Wisp v0. See docs/design/plugin-protocol-v0.md.
use crate::json::{parse, Value};
use crate::{MAX_FRAME_BYTES, PROTOCOL_V0, PROTOCOL_V1};
use std::collections::BTreeMap;

/// Internal classification; not an extra wire member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    HandshakeRequest,
    HandshakeResponse,
    Request,
    Response,
    Notification,
}

/// Typed application payloads. Binary values use canonical padded base64 on wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Payload {
    Handshake {
        id: String,
        protocol: String,
    },
    Call {
        method: String,
        id: String,
        params: Vec<u8>,
    },
    Result {
        id: String,
        outcome: Result<Vec<u8>, RpcError>,
    },
    Event {
        name: String,
        body: Vec<u8>,
    },
}
/// Standard JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}
impl RpcError {
    /// Method-not-found, including future unsupported methods.
    pub fn unknown_method() -> Self {
        Self {
            code: -32601,
            message: "unknown_method".into(),
        }
    }

    /// The stable output-budget error emitted by [`CallOutputBudget`].
    pub fn call_output_limit() -> Self {
        Self {
            code: -32002,
            message: "call_output_limit".into(),
        }
    }

    /// The stable error emitted when a handler result cannot be encoded.
    pub fn invalid_handler_output() -> Self {
        Self {
            code: -32603,
            message: "invalid_handler_output".into(),
        }
    }
}
/// A validated message; encoding validates again because fields are public.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub payload: Payload,
}

/// Local transport/profile errors. Invalid wire input closes the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    KindMismatch,
    NotUtf8,
    Malformed,
    MissingField(&'static str),
    InvalidValue(&'static str),
    Oversize(usize),
    VersionMismatch(String),
    Closed,
}
impl core::fmt::Display for FrameError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for FrameError {}

fn token(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| (32..=126).contains(&b) && b != b'"' && b != b'\\')
}
impl Frame {
    pub fn new(kind: FrameKind, payload: Payload) -> Result<Self, FrameError> {
        let frame = Self { kind, payload };
        frame.validate()?;
        Ok(frame)
    }
    fn validate(&self) -> Result<(), FrameError> {
        use FrameKind::*;
        match (&self.kind, &self.payload) {
            (HandshakeRequest | HandshakeResponse, Payload::Handshake { id, protocol }) => {
                if !token(id, 128) {
                    return Err(FrameError::InvalidValue("id"));
                }
                if protocol != PROTOCOL_V0 && protocol != PROTOCOL_V1 {
                    return Err(FrameError::VersionMismatch(protocol.clone()));
                }
            }
            (Request, Payload::Call { id, method, .. }) => {
                if !token(id, 128) {
                    return Err(FrameError::InvalidValue("id"));
                }
                if !token(method, 128) || method == "eve/handshake" {
                    return Err(FrameError::InvalidValue("method"));
                }
            }
            (Response, Payload::Result { id, outcome }) => {
                if !token(id, 128) {
                    return Err(FrameError::InvalidValue("id"));
                }
                if let Err(error) = outcome {
                    if !token(&error.message, 1024) {
                        return Err(FrameError::InvalidValue("message"));
                    }
                }
            }
            (Notification, Payload::Event { name, .. }) => {
                if !token(name, 128) || name == "eve/handshake" {
                    return Err(FrameError::InvalidValue("method"));
                }
            }
            _ => return Err(FrameError::KindMismatch),
        }
        Ok(())
    }
}
const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
fn encode64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if c.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}
fn decode64(s: &str) -> Result<Vec<u8>, FrameError> {
    let bad = FrameError::InvalidValue("base64");
    let raw = s.as_bytes();
    if !raw.len().is_multiple_of(4) {
        return Err(bad);
    }
    let mut out = Vec::with_capacity(raw.len() / 4 * 3);
    for c in raw.chunks(4) {
        let mut n = 0u32;
        for &b in c {
            let v = if b == b'=' {
                0
            } else {
                B64.iter()
                    .position(|&v| v == b)
                    .ok_or_else(|| bad.clone())? as u32
            };
            n = (n << 6) | v;
        }
        out.push((n >> 16) as u8);
        if c[2] != b'=' {
            out.push((n >> 8) as u8);
        }
        if c[3] != b'=' {
            out.push(n as u8);
        }
    }
    if encode64(&out) != s {
        return Err(bad);
    }
    Ok(out)
}
/// Canonical alphabetical JSON members, one terminating LF. No frame-size bypass.
pub fn encode_frame(frame: &Frame) -> Result<String, FrameError> {
    frame.validate()?;
    // Avoid allocating base64 for an already oversized application buffer.
    let bytes = match &frame.payload {
        Payload::Call { params, .. } => params.len(),
        Payload::Result {
            outcome: Ok(result),
            ..
        } => result.len(),
        Payload::Event { body, .. } => body.len(),
        _ => 0,
    };
    if bytes > MAX_FRAME_BYTES as usize {
        return Err(FrameError::Oversize(bytes));
    }
    let out = match &frame.payload {
        Payload::Handshake { id, protocol } => {
            if frame.kind == FrameKind::HandshakeRequest {
                format!("{{\"id\":\"{id}\",\"jsonrpc\":\"2.0\",\"method\":\"eve/handshake\",\"params\":{{\"protocol\":\"{protocol}\"}}}}\n")
            } else {
                format!("{{\"id\":\"{id}\",\"jsonrpc\":\"2.0\",\"result\":{{\"protocol\":\"{protocol}\"}}}}\n")
            }
        }
        Payload::Call { id, method, params } => format!("{{\"id\":\"{id}\",\"jsonrpc\":\"2.0\",\"method\":\"{method}\",\"params\":{{\"data\":\"{}\"}}}}\n", encode64(params)),
        Payload::Result { id, outcome: Ok(data) } => format!("{{\"id\":\"{id}\",\"jsonrpc\":\"2.0\",\"result\":{{\"data\":\"{}\"}}}}\n", encode64(data)),
        Payload::Result { id, outcome: Err(error) } => format!("{{\"error\":{{\"code\":{},\"message\":\"{}\"}},\"id\":\"{id}\",\"jsonrpc\":\"2.0\"}}\n", error.code, error.message),
        Payload::Event { name, body } => format!("{{\"jsonrpc\":\"2.0\",\"method\":\"{name}\",\"params\":{{\"data\":\"{}\"}}}}\n", encode64(body)),
    };
    if out.len() > MAX_FRAME_BYTES as usize {
        return Err(FrameError::Oversize(out.len()));
    }
    Ok(out)
}
fn object(v: Value) -> Result<BTreeMap<String, Value>, FrameError> {
    if let Value::Object(m) = v {
        Ok(m)
    } else {
        Err(FrameError::Malformed)
    }
}
fn required(m: &mut BTreeMap<String, Value>, key: &'static str) -> Result<Value, FrameError> {
    m.remove(key).ok_or(FrameError::MissingField(key))
}
fn string(v: Value) -> Result<String, FrameError> {
    if let Value::String(s) = v {
        Ok(s)
    } else {
        Err(FrameError::Malformed)
    }
}
fn text(m: &mut BTreeMap<String, Value>, key: &'static str) -> Result<String, FrameError> {
    string(required(m, key)?)
}
fn data(v: Value) -> Result<Vec<u8>, FrameError> {
    let mut m = object(v)?;
    if m.contains_key("protocol") {
        return Err(FrameError::Malformed);
    }
    decode64(&text(&mut m, "data")?)
}
/// Decode exactly one LF-terminated frame. CRLF is allowed, raw interior LF is not.
pub fn decode_frame(input: &[u8]) -> Result<Frame, FrameError> {
    if input.len() > MAX_FRAME_BYTES as usize {
        return Err(FrameError::Oversize(input.len()));
    }
    let raw = input.strip_suffix(b"\n").ok_or(FrameError::Malformed)?;
    if raw.contains(&b'\n') {
        return Err(FrameError::Malformed);
    }
    let mut m = object(parse(
        core::str::from_utf8(raw).map_err(|_| FrameError::NotUtf8)?,
    )?)?;
    if text(&mut m, "jsonrpc")? != "2.0" {
        return Err(FrameError::InvalidValue("jsonrpc"));
    }
    let id = m.remove("id").map(string).transpose()?;
    let method = m.remove("method").map(string).transpose()?;
    let params = m.remove("params");
    let result = m.remove("result");
    let error = m.remove("error");
    if let Some(method) = method {
        if result.is_some() || error.is_some() {
            return Err(FrameError::Malformed);
        }
        let params = params.ok_or(FrameError::MissingField("params"))?;
        if method == "eve/handshake" {
            let mut p = object(params)?;
            if p.contains_key("data") {
                return Err(FrameError::Malformed);
            }
            return Frame::new(
                FrameKind::HandshakeRequest,
                Payload::Handshake {
                    id: id.ok_or(FrameError::MissingField("id"))?,
                    protocol: text(&mut p, "protocol")?,
                },
            );
        }
        let bytes = data(params)?;
        return if let Some(id) = id {
            Frame::new(
                FrameKind::Request,
                Payload::Call {
                    id,
                    method,
                    params: bytes,
                },
            )
        } else {
            Frame::new(
                FrameKind::Notification,
                Payload::Event {
                    name: method,
                    body: bytes,
                },
            )
        };
    }
    if params.is_some() || result.is_some() == error.is_some() {
        return Err(FrameError::Malformed);
    }
    let id = id.ok_or(FrameError::MissingField("id"))?;
    if let Some(result) = result {
        let mut r = object(result)?;
        if let Some(version) = r.remove("protocol") {
            if r.contains_key("data") {
                return Err(FrameError::Malformed);
            }
            return Frame::new(
                FrameKind::HandshakeResponse,
                Payload::Handshake {
                    id,
                    protocol: string(version)?,
                },
            );
        }
        return Frame::new(
            FrameKind::Response,
            Payload::Result {
                id,
                outcome: Ok(decode64(&text(&mut r, "data")?)?),
            },
        );
    }
    let mut e = object(error.ok_or(FrameError::Malformed)?)?;
    let Value::Number(code) = required(&mut e, "code")? else {
        return Err(FrameError::InvalidValue("code"));
    };
    let code = code
        .parse::<i32>()
        .map_err(|_| FrameError::InvalidValue("code"))?;
    let message = text(&mut e, "message")?;
    Frame::new(
        FrameKind::Response,
        Payload::Result {
            id,
            outcome: Err(RpcError { code, message }),
        },
    )
}
