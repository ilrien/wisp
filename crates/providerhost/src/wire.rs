//! Provider-plugin wire contract (v0): strict flat-object JSON,
//! padded base64 for byte payloads, exact-keys shapes.
//! Shared by the host driver and the scripted fixture so the two
//! can never drift apart.

/// Base64 alphabet (padded; the encoder always emits canonical
/// output).
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encodes bytes as canonical padded base64.
pub fn b64encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for piece in bytes.chunks(3) {
        let mut unit: u32 = 0;
        for (i, byte) in piece.iter().enumerate() {
            unit |= (*byte as u32) << (16 - 8 * i);
        }
        let width = match piece.len() {
            1 => 2,
            2 => 3,
            _ => 4,
        };
        for i in 0..width {
            out.push(ALPHABET[((unit >> (18 - 6 * i)) & 63) as usize] as char);
        }
        for _ in width..4 {
            out.push('=');
        }
    }
    out
}

/// Decodes padded base64. Rejects whitespace, misplaced or
/// missing padding, and any out-of-alphabet byte. Trailing pad
/// bits are unchecked: the decoder accepts a superset of
/// canonical encodings (harmless here — the only encoder is
/// [`b64encode`], which always emits canonical).
pub fn b64decode(text: &str) -> Result<Vec<u8>, String> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err("base64 length".to_string());
    }
    let mut out = Vec::new();
    for piece in bytes.chunks(4) {
        let mut unit: u32 = 0;
        let mut pad = 0;
        for byte in piece {
            if *byte == b'=' {
                pad += 1;
                unit <<= 6;
            } else {
                if pad > 0 {
                    return Err("base64 padding".to_string());
                }
                let value = ALPHABET
                    .iter()
                    .position(|a| a == byte)
                    .ok_or_else(|| "base64 alphabet".to_string())?
                    as u32;
                unit = (unit << 6) | value;
            }
        }
        if pad > 2 {
            return Err("base64 padding".to_string());
        }
        out.push(((unit >> 16) & 0xFF) as u8);
        if pad < 2 {
            out.push(((unit >> 8) & 0xFF) as u8);
        }
        if pad < 1 {
            out.push((unit & 0xFF) as u8);
        }
    }
    Ok(out)
}

/// Flat JSON value: the contract needs strings and counters only.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Val {
    Str(String),
    Int(u64),
}

fn fail(what: &str) -> Result<Vec<(String, Val)>, String> {
    Err(format!("malformed event: {what}"))
}

/// Parses one flat object (`{...}` only, no nesting, no escapes
/// beyond strings). Duplicate keys are refused (see
/// [`exact_keys`]): a duplicate would make the object ambiguous,
/// and the exact-keys contract downstream rejects it anyway.
/// Trailing bytes fail.
fn parse_flat(input: &[u8]) -> Result<Vec<(String, Val)>, String> {
    let text = std::str::from_utf8(input).map_err(|_| "malformed event: utf8".to_string())?;
    let bytes = text.as_bytes();
    let mut pos = 0;
    let ws = |pos: &mut usize| {
        while matches!(bytes.get(*pos), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            *pos += 1;
        }
    };
    let mut pairs = Vec::new();
    ws(&mut pos);
    if bytes.get(pos) != Some(&b'{') {
        return fail("object");
    }
    pos += 1;
    ws(&mut pos);
    if bytes.get(pos) == Some(&b'}') {
        pos += 1;
        ws(&mut pos);
        if pos != bytes.len() {
            return fail("trailing");
        }
        return Ok(pairs);
    }
    loop {
        ws(&mut pos);
        if bytes.get(pos) != Some(&b'"') {
            return fail("key");
        }
        let key = parse_string(bytes, &mut pos)?;
        ws(&mut pos);
        if bytes.get(pos) != Some(&b':') {
            return fail("colon");
        }
        pos += 1;
        ws(&mut pos);
        let value = match bytes.get(pos) {
            Some(b'"') => Val::Str(parse_string(bytes, &mut pos)?),
            Some(c) if c.is_ascii_digit() => {
                let start = pos;
                while bytes.get(pos).is_some_and(|c| c.is_ascii_digit()) {
                    pos += 1;
                }
                text[start..pos]
                    .parse::<u64>()
                    .map(Val::Int)
                    .map_err(|_| "malformed event: integer".to_string())?
            }
            _ => return fail("value"),
        };
        pairs.push((key, value));
        ws(&mut pos);
        match bytes.get(pos) {
            Some(b',') => pos += 1,
            Some(b'}') => {
                pos += 1;
                ws(&mut pos);
                if pos != bytes.len() {
                    return fail("trailing");
                }
                return Ok(pairs);
            }
            _ => return fail("comma"),
        }
    }
}

fn parse_string(bytes: &[u8], pos: &mut usize) -> Result<String, String> {
    *pos += 1; // opening quote
    let mut out = String::new();
    loop {
        let byte = *bytes
            .get(*pos)
            .ok_or_else(|| "malformed event: string".to_string())?;
        match byte {
            b'"' => {
                *pos += 1;
                return Ok(out);
            }
            b'\\' => {
                *pos += 1;
                match bytes.get(*pos) {
                    Some(b'"') => out.push('"'),
                    Some(b'\\') => out.push('\\'),
                    Some(b'/') => out.push('/'),
                    Some(b'b') => out.push('\u{0008}'),
                    Some(b'f') => out.push('\u{000C}'),
                    Some(b'n') => out.push('\n'),
                    Some(b'r') => out.push('\r'),
                    Some(b't') => out.push('\t'),
                    Some(b'u') => {
                        *pos += 1;
                        out.push(parse_unit(bytes, pos)?);
                    }
                    _ => return Err("malformed event: escape".to_string()),
                };
                *pos += 1;
            }
            0x00..=0x1F => return Err("malformed event: control".to_string()),
            _ => {
                let rest = std::str::from_utf8(&bytes[*pos..])
                    .map_err(|_| "malformed event: utf8".to_string())?;
                let ch = rest.chars().next().ok_or("malformed event: string")?;
                out.push(ch);
                *pos += ch.len_utf8();
            }
        }
    }
}

fn hex4(bytes: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > bytes.len() {
        return Err("malformed event: unicode".to_string());
    }
    let mut unit: u32 = 0;
    for i in 0..4 {
        let digit = bytes[*pos + i];
        let value = match digit {
            b'0'..=b'9' => (digit - b'0') as u32,
            b'a'..=b'f' => (digit - b'a' + 10) as u32,
            b'A'..=b'F' => (digit - b'A' + 10) as u32,
            _ => return Err("malformed event: unicode".to_string()),
        };
        unit = unit * 16 + value;
    }
    *pos += 4;
    Ok(unit)
}

fn parse_unit(bytes: &[u8], pos: &mut usize) -> Result<char, String> {
    let unit = hex4(bytes, pos)?;
    if (0xD800..0xDC00).contains(&unit) {
        if bytes.get(*pos) == Some(&b'\\') && bytes.get(*pos + 1) == Some(&b'u') {
            *pos += 2;
            let low = hex4(bytes, pos)?;
            if !(0xDC00..0xE000).contains(&low) {
                return Err("malformed event: surrogate".to_string());
            }
            char::from_u32(0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00))
                .ok_or_else(|| "malformed event: scalar".to_string())
        } else {
            Err("malformed event: surrogate".to_string())
        }
    } else if (0xDC00..0xE000).contains(&unit) {
        Err("malformed event: surrogate".to_string())
    } else {
        char::from_u32(unit).ok_or_else(|| "malformed event: scalar".to_string())
    }
}

/// Escapes a string as a JSON string body (quotes included).
pub fn esc(body: &str) -> String {
    let mut out = String::with_capacity(body.len() + 2);
    out.push('"');
    for ch in body.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn get<'a>(pairs: &'a [(String, Val)], key: &str) -> Option<&'a Val> {
    // Duplicates are refused by exact_keys, so the first (only)
    // match is the value; there is no last-wins to resolve.
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn take_str(pairs: &[(String, Val)], key: &str) -> Result<String, String> {
    match get(pairs, key) {
        Some(Val::Str(s)) => Ok(s.clone()),
        _ => Err(format!("malformed event: {key}")),
    }
}

fn take_int(pairs: &[(String, Val)], key: &str) -> Result<u64, String> {
    match get(pairs, key) {
        Some(Val::Int(n)) => Ok(*n),
        _ => Err(format!("malformed event: {key}")),
    }
}

fn exact_keys(pairs: &[(String, Val)], keys: &[&str]) -> Result<(), String> {
    if pairs.len() != keys.len() || !keys.iter().all(|k| pairs.iter().any(|(name, _)| name == k)) {
        return Err("malformed event: keys".to_string());
    }
    Ok(())
}

/// Terminal reason on the wire (superset of loop outcomes: the
/// driver decides what `cancelled` means for its own state).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    Stop,
    Length,
    ToolCalls,
    Cancelled,
}

/// One message in the neutral request: what was said, and by whom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestMessage {
    /// `system`, `user`, `assistant` or `tool`.
    pub role: String,
    pub content: String,
    /// The call a tool result answers; absent for anything else.
    pub tool_call_id: Option<String>,
}

/// One tool the model may call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestTool {
    pub name: String,
    pub description: String,
    /// The tool's JSON schema, carried as a document.
    pub schema: String,
}

/// The request the host hands a provider plugin.
///
/// The shape is neutral on purpose: it says what the model is asked,
/// not how the request is written down. A contributed provider writes
/// it in its own shape and puts it on its own wire — that is the whole
/// point of contributing one, and the reason the host never renders a
/// request for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    /// Provider-side model id.
    pub model: String,
    /// The conversation, oldest first.
    pub messages: Vec<RequestMessage>,
    /// The tools the model may call.
    pub tools: Vec<RequestTool>,
}

/// Encodes the request as the `provider/request` body.
///
/// Three flat keys, each a base64 payload: the wire carries bytes
/// rather than structure, so a plugin reads it without a JSON library
/// and the host never has to parse it back.
pub fn encode_request(request: &Request) -> Vec<u8> {
    let messages = request
        .messages
        .iter()
        .map(|message| {
            format!(
                "{} {} {}",
                b64encode(message.role.as_bytes()),
                b64encode(message.content.as_bytes()),
                match &message.tool_call_id {
                    Some(id) => b64encode(id.as_bytes()),
                    None => "-".to_string(),
                }
            )
        })
        .collect::<Vec<String>>()
        .join("\n");
    let tools = request
        .tools
        .iter()
        .map(|tool| {
            format!(
                "{} {} {}",
                b64encode(tool.name.as_bytes()),
                b64encode(tool.description.as_bytes()),
                b64encode(tool.schema.as_bytes())
            )
        })
        .collect::<Vec<String>>()
        .join("\n");
    format!(
        "{{\"model\":\"{}\",\"messages\":\"{}\",\"tools\":\"{}\"}}",
        b64encode(request.model.as_bytes()),
        b64encode(messages.as_bytes()),
        b64encode(tools.as_bytes())
    )
    .into_bytes()
}

/// Parses the `provider/request` body.
pub fn parse_request(input: &[u8]) -> Result<Request, String> {
    let pairs = parse_flat(input)?;
    exact_keys(&pairs, &["model", "messages", "tools"])?;
    let model = decode_field(&take_str(&pairs, "model")?, "model")?;
    let messages = decode_field(&take_str(&pairs, "messages")?, "messages")?;
    let tools = decode_field(&take_str(&pairs, "tools")?, "tools")?;
    Ok(Request {
        model,
        messages: parse_messages(&messages)?,
        tools: parse_tools(&tools)?,
    })
}

/// Parses the `provider/request` acknowledgement: the plugin took the
/// request (`true`) or refused it (`false`).
pub fn parse_request_ack(input: &[u8]) -> Result<bool, String> {
    let pairs = parse_flat(input)?;
    exact_keys(&pairs, &["accepted"])?;
    Ok(take_int(&pairs, "accepted")? == 1)
}

/// The acknowledgement a plugin sends when it took the request.
pub fn request_ack() -> Vec<u8> {
    b"{\"accepted\":1}".to_vec()
}

/// The acknowledgement a plugin sends when it will not take the
/// request.
pub fn request_refused() -> Vec<u8> {
    b"{\"accepted\":0}".to_vec()
}

fn decode_field(raw: &str, what: &str) -> Result<String, String> {
    let bytes = b64decode(raw).map_err(|_| format!("malformed request: {what}"))?;
    String::from_utf8(bytes).map_err(|_| format!("malformed request: {what}"))
}

fn parse_messages(block: &str) -> Result<Vec<RequestMessage>, String> {
    let mut out = Vec::new();
    for line in block.lines() {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(' ');
        let role = decode_field(next_field(&mut fields, "role")?, "role")?;
        let content = decode_field(next_field(&mut fields, "content")?, "content")?;
        let raw_id = next_field(&mut fields, "tool_call_id")?;
        let tool_call_id = if raw_id == "-" {
            None
        } else {
            Some(decode_field(raw_id, "tool_call_id")?)
        };
        if fields.next().is_some() {
            return Err("malformed request: message fields".to_string());
        }
        out.push(RequestMessage {
            role,
            content,
            tool_call_id,
        });
    }
    Ok(out)
}

fn parse_tools(block: &str) -> Result<Vec<RequestTool>, String> {
    let mut out = Vec::new();
    for line in block.lines() {
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(' ');
        let name = decode_field(next_field(&mut fields, "name")?, "name")?;
        let description = decode_field(next_field(&mut fields, "description")?, "description")?;
        let schema = decode_field(next_field(&mut fields, "schema")?, "schema")?;
        if fields.next().is_some() {
            return Err("malformed request: tool fields".to_string());
        }
        out.push(RequestTool {
            name,
            description,
            schema,
        });
    }
    Ok(out)
}

fn next_field<'a>(
    fields: &mut impl Iterator<Item = &'a str>,
    what: &str,
) -> Result<&'a str, String> {
    fields
        .next()
        .ok_or_else(|| format!("malformed request: {what}"))
}

/// One polled provider event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireEvent {
    Text(Vec<u8>),
    ToolCall {
        id: String,
        name: String,
        args: Vec<u8>,
    },
    Finish(FinishReason),
    Usage {
        prompt: u64,
        completion: u64,
        total: u64,
        /// Cached-input tokens the request re-read cheaply. Today's
        /// backends usually count these inside `prompt`; reporting
        /// the split lets the host journal cache instead of zeroing
        /// it, and lets cost price cached input separately.
        cache_read: u64,
        /// Cached-input tokens the request wrote into cache.
        cache_write: u64,
    },
    Idle,
    /// End of run (implies the turn's finish; the loop closes a
    /// dirty turn as completed before stopping).
    RunEnd,
}

/// Parses `provider/poll` params, returning `now_ms`.
pub fn parse_poll_params(input: &[u8]) -> Result<u64, String> {
    let pairs = parse_flat(input)?;
    exact_keys(&pairs, &["now_ms"])?;
    take_int(&pairs, "now_ms")
}

/// Parses one polled event object (exact-keys per shape).
pub fn parse_event(input: &[u8]) -> Result<WireEvent, String> {
    let pairs = parse_flat(input)?;
    let kind = take_str(&pairs, "event")?;
    match kind.as_str() {
        "text" => {
            exact_keys(&pairs, &["event", "data"])?;
            Ok(WireEvent::Text(b64decode(&take_str(&pairs, "data")?)?))
        }
        "tool_call" => {
            exact_keys(&pairs, &["event", "id", "name", "args"])?;
            Ok(WireEvent::ToolCall {
                id: take_str(&pairs, "id")?,
                name: take_str(&pairs, "name")?,
                args: b64decode(&take_str(&pairs, "args")?)?,
            })
        }
        "finish" => {
            exact_keys(&pairs, &["event", "reason"])?;
            Ok(WireEvent::Finish(
                match take_str(&pairs, "reason")?.as_str() {
                    "stop" => FinishReason::Stop,
                    "length" => FinishReason::Length,
                    "tool_calls" => FinishReason::ToolCalls,
                    "cancelled" => FinishReason::Cancelled,
                    _ => return Err("malformed event: reason".to_string()),
                },
            ))
        }
        "usage" => {
            exact_keys(
                &pairs,
                &[
                    "event",
                    "prompt",
                    "completion",
                    "total",
                    "cache_read",
                    "cache_write",
                ],
            )?;
            Ok(WireEvent::Usage {
                prompt: take_int(&pairs, "prompt")?,
                completion: take_int(&pairs, "completion")?,
                total: take_int(&pairs, "total")?,
                cache_read: take_int(&pairs, "cache_read")?,
                cache_write: take_int(&pairs, "cache_write")?,
            })
        }
        "idle" => {
            exact_keys(&pairs, &["event"])?;
            Ok(WireEvent::Idle)
        }
        "run_end" => {
            exact_keys(&pairs, &["event"])?;
            Ok(WireEvent::RunEnd)
        }
        _ => Err("malformed event: kind".to_string()),
    }
}

/// One human-written script line: same shapes as the wire but
/// `data`/`args` are plain strings (the fixture base64-encodes
/// them onto the wire).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptEvent {
    Text(String),
    ToolCall {
        id: String,
        name: String,
        args: String,
    },
    Finish(String),
    Usage {
        prompt: u64,
        completion: u64,
        total: u64,
        cache_read: u64,
        cache_write: u64,
    },
    Idle,
    RunEnd,
}

/// Parses one script line (exact-keys per shape, like the wire).
pub fn parse_script(input: &[u8]) -> Result<ScriptEvent, String> {
    let pairs = parse_flat(input)?;
    let kind = take_str(&pairs, "event")?;
    match kind.as_str() {
        "text" => {
            exact_keys(&pairs, &["event", "data"])?;
            Ok(ScriptEvent::Text(take_str(&pairs, "data")?))
        }
        "tool_call" => {
            exact_keys(&pairs, &["event", "id", "name", "args"])?;
            Ok(ScriptEvent::ToolCall {
                id: take_str(&pairs, "id")?,
                name: take_str(&pairs, "name")?,
                args: take_str(&pairs, "args")?,
            })
        }
        "finish" => {
            exact_keys(&pairs, &["event", "reason"])?;
            let reason = take_str(&pairs, "reason")?;
            match reason.as_str() {
                "stop" | "length" | "tool_calls" | "cancelled" => {}
                _ => return Err("malformed event: reason".to_string()),
            }
            Ok(ScriptEvent::Finish(reason))
        }
        "usage" => {
            exact_keys(
                &pairs,
                &[
                    "event",
                    "prompt",
                    "completion",
                    "total",
                    "cache_read",
                    "cache_write",
                ],
            )?;
            Ok(ScriptEvent::Usage {
                prompt: take_int(&pairs, "prompt")?,
                completion: take_int(&pairs, "completion")?,
                total: take_int(&pairs, "total")?,
                cache_read: take_int(&pairs, "cache_read")?,
                cache_write: take_int(&pairs, "cache_write")?,
            })
        }
        "idle" => {
            exact_keys(&pairs, &["event"])?;
            Ok(ScriptEvent::Idle)
        }
        "run_end" => {
            exact_keys(&pairs, &["event"])?;
            Ok(ScriptEvent::RunEnd)
        }
        _ => Err("malformed event: kind".to_string()),
    }
}

/// Fixture-side builders (script strings → wire bytes).
pub fn text_event(data: &str) -> Vec<u8> {
    format!(
        "{{\"event\":\"text\",\"data\":{}}}",
        esc(&b64encode(data.as_bytes()))
    )
    .into_bytes()
}

pub fn tool_call_event(id: &str, name: &str, args: &str) -> Vec<u8> {
    format!(
        "{{\"event\":\"tool_call\",\"id\":{},\"name\":{},\"args\":{}}}",
        esc(id),
        esc(name),
        esc(&b64encode(args.as_bytes()))
    )
    .into_bytes()
}

pub fn finish_event(reason: &str) -> Vec<u8> {
    format!("{{\"event\":\"finish\",\"reason\":{}}}", esc(reason)).into_bytes()
}

pub fn usage_event(
    prompt: u64,
    completion: u64,
    total: u64,
    cache_read: u64,
    cache_write: u64,
) -> Vec<u8> {
    format!(
        "{{\"event\":\"usage\",\"prompt\":{prompt},\"completion\":{completion},\"total\":{total},\"cache_read\":{cache_read},\"cache_write\":{cache_write}}}"
    )
    .into_bytes()
}

pub fn idle_event() -> Vec<u8> {
    "{\"event\":\"idle\"}".as_bytes().to_vec()
}

pub fn run_end_event() -> Vec<u8> {
    "{\"event\":\"run_end\"}".as_bytes().to_vec()
}

pub fn cancel_ack() -> Vec<u8> {
    b"{\"cancelled\":true}".to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_roundtrip_and_rejections() {
        for body in [&b""[..], b"f", b"fo", b"foo", b"foob", b"\x00\xff binary"] {
            assert_eq!(b64decode(&b64encode(body)).expect("roundtrip"), body);
        }
        for bad in ["AB", "AB=C", "====", "****", "abc", "abcde==="] {
            assert!(b64decode(bad).is_err(), "rejects {bad:?}");
        }
        // Whitespace is never legal, even around valid output.
        assert!(b64decode(" Zm9v").is_err());
    }

    /// The request round-trips: the host encodes it, the plugin reads
    /// it, and neither side has to know the other's shape.
    #[test]
    fn the_request_round_trips_through_the_wire() {
        let request = Request {
            model: "a-model".to_string(),
            messages: vec![
                RequestMessage {
                    role: "system".to_string(),
                    content: "the rules".to_string(),
                    tool_call_id: None,
                },
                RequestMessage {
                    role: "user".to_string(),
                    content: "a question with \"quotes\" and a newline\n".to_string(),
                    tool_call_id: None,
                },
                RequestMessage {
                    role: "tool".to_string(),
                    content: "the answer".to_string(),
                    tool_call_id: Some("call-7".to_string()),
                },
            ],
            tools: vec![RequestTool {
                name: "read".to_string(),
                description: "read a file".to_string(),
                schema: "{\"type\":\"object\"}".to_string(),
            }],
        };
        let encoded = encode_request(&request);
        assert_eq!(parse_request(&encoded).expect("roundtrip"), request);
    }

    /// The request body is exact-keys: a missing key, an extra key or a
    /// value that is not base64 is refused rather than half-read.
    #[test]
    fn the_request_body_is_exact_keys() {
        let request = Request::default();
        let encoded = encode_request(&request);
        assert!(parse_request(&encoded).is_ok());
        for bad in [
            &b"{}"[..],
            b"{\"model\":\"\",\"messages\":\"\",\"tools\":\"\",\"x\":1}",
            b"{\"model\":\"\",\"messages\":\"\"}",
            b"{\"model\":\"not base64!\",\"messages\":\"\",\"tools\":\"\"}",
            b"{\"model\":\"\",\"messages\":\"\",\"tools\":\"\"} trailing",
        ] {
            assert!(parse_request(bad).is_err(), "rejects {bad:?}");
        }
    }

    /// The acknowledgement is exact-keys too: a plugin that says
    /// something else has not taken the request.
    #[test]
    fn the_request_acknowledgement_is_exact_keys() {
        assert_eq!(parse_request_ack(&request_ack()), Ok(true));
        assert_eq!(parse_request_ack(&request_refused()), Ok(false));
        for bad in [
            &b"{}"[..],
            b"{\"accepted\":1,\"x\":1}",
            b"{\"accepted\":\"yes\"}",
            b"{\"accepted\":true}",
        ] {
            assert!(parse_request_ack(bad).is_err(), "rejects {bad:?}");
        }
    }

    #[test]
    fn poll_params_require_exact_now_ms() {
        assert_eq!(parse_poll_params(b"{\"now_ms\":7}"), Ok(7));
        for bad in [
            &b"{}"[..],
            b"{\"now_ms\":-1}",
            b"{\"now_ms\":1.5}",
            b"{\"now_ms\":true}",
            b"{\"now_ms\":\"7\"}",
            b"{\"now_ms\":7,\"x\":1}",
            b"{\"now_ms\":7}x",
            b"[]",
        ] {
            assert!(parse_poll_params(bad).is_err(), "rejects {bad:?}");
        }
        // Trailing whitespace is skipped by the parser (only
        // trailing non-space bytes fail).
        assert_eq!(parse_poll_params(b"{\"now_ms\":7} "), Ok(7));
    }

    #[test]
    fn events_reject_unknown_fields_duplicates_and_bad_values() {
        // Happy shapes parse.
        assert!(parse_event(&text_event("hi")).is_ok());
        assert!(parse_event(b"{\"event\":\"idle\"}").is_ok());
        assert!(parse_event(b"{\"event\":\"run_end\"}").is_ok());
        assert_eq!(
            parse_event(&usage_event(10, 2, 12, 7, 3)),
            Ok(WireEvent::Usage {
                prompt: 10,
                completion: 2,
                total: 12,
                cache_read: 7,
                cache_write: 3,
            })
        );
        // Unknown fields, duplicates, and missing keys fail.
        for bad in [
            &b"{\"event\":\"idle\",\"x\":1}"[..],
            b"{\"event\":\"idle\",\"event\":\"idle\"}",
            b"{\"event\":\"finish\"}",
            b"{\"event\":\"bogus\"}",
            b"{\"event\":\"finish\",\"reason\":\"soon\"}",
            b"{\"event\":\"text\",\"data\":\"!!!\"}",
            b"{\"event\":\"usage\",\"prompt\":1,\"completion\":2,\"total\":\"3\",\"cache_read\":4,\"cache_write\":5}",
            b"{\"event\":\"usage\",\"prompt\":1,\"completion\":2,\"total\":3}",
        ] {
            assert!(parse_event(bad).is_err(), "rejects {bad:?}");
        }
        // Empty text data decodes (the driver treats it as idle).
        assert_eq!(
            parse_event(&text_event("")),
            Ok(WireEvent::Text(Vec::new()))
        );
    }

    #[test]
    fn script_shapes_mirror_wire_without_base64() {
        assert_eq!(
            parse_script(b"{\"event\":\"text\",\"data\":\"plain\"}"),
            Ok(ScriptEvent::Text("plain".to_string()))
        );
        assert_eq!(
            parse_script(b"{\"event\":\"finish\",\"reason\":\"cancelled\"}"),
            Ok(ScriptEvent::Finish("cancelled".to_string()))
        );
        assert_eq!(
            parse_script(
                b"{\"event\":\"usage\",\"prompt\":10,\"completion\":2,\"total\":12,\"cache_read\":7,\"cache_write\":3}"
            ),
            Ok(ScriptEvent::Usage {
                prompt: 10,
                completion: 2,
                total: 12,
                cache_read: 7,
                cache_write: 3,
            })
        );
        assert!(parse_script(b"{\"event\":\"finish\",\"reason\":\"soon\"}").is_err());
        // The cancel ack is a fixed-shape bool object (asserted as
        // raw bytes; the flat parser has no bool values).
        assert_eq!(cancel_ack(), b"{\"cancelled\":true}");
    }
}
