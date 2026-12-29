//! Hook wire contract (v0/v1): strict flat-object JSON, padded
//! base64 for byte payloads, exact-keys shapes with a small set
//! of optional keys. Shared by the host dispatcher and the
//! scripted fixture so the two can never drift apart.
//!
//! v1 adds fact frames (`fact_event`), the extended `hook/session`
//! reply parser (`parse_session_reply`, which accepts v0 note-only
//! replies and the optional retire verdict), and the `eve/hook-retire-v0`
//! journal payload codec.

use crate::fact::{FactName, HookFact};
use crate::retire::Retirement;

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
/// bits are unchecked (same documented superset as the provider
/// wire; the only encoder here is [`b64encode`]).
pub fn b64decode(text: &str) -> Result<Vec<u8>, String> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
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
    Err(format!("malformed hook frame: {what}"))
}

/// Parses one flat object (`{...}` only, no nesting).
/// Duplicate keys: last wins (exact-keys checks below make
/// duplicates fail by length). Trailing non-space bytes fail.
fn parse_flat(input: &[u8]) -> Result<Vec<(String, Val)>, String> {
    let text = std::str::from_utf8(input).map_err(|_| "malformed hook frame: utf8".to_string())?;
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
                    .map_err(|_| "malformed hook frame: integer".to_string())?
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
            .ok_or_else(|| "malformed hook frame: string".to_string())?;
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
                        // parse_unit already advanced past the four
                        // hex digits (twice for a surrogate pair), so
                        // the shared `*pos += 1` below must not run:
                        // it ate the character after every \u escape.
                        *pos -= 1;
                    }
                    _ => return Err("malformed hook frame: escape".to_string()),
                };
                *pos += 1;
            }
            0x00..=0x1F => return Err("malformed hook frame: control".to_string()),
            _ => {
                let rest = std::str::from_utf8(&bytes[*pos..])
                    .map_err(|_| "malformed hook frame: utf8".to_string())?;
                let ch = rest.chars().next().ok_or("malformed hook frame: string")?;
                out.push(ch);
                *pos += ch.len_utf8();
            }
        }
    }
}

fn hex4(bytes: &[u8], pos: &mut usize) -> Result<u32, String> {
    if *pos + 4 > bytes.len() {
        return Err("malformed hook frame: unicode".to_string());
    }
    let mut unit: u32 = 0;
    for i in 0..4 {
        let digit = bytes[*pos + i];
        let value = match digit {
            b'0'..=b'9' => (digit - b'0') as u32,
            b'a'..=b'f' => (digit - b'a' + 10) as u32,
            b'A'..=b'F' => (digit - b'A' + 10) as u32,
            _ => return Err("malformed hook frame: unicode".to_string()),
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
                return Err("malformed hook frame: surrogate".to_string());
            }
            char::from_u32(0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00))
                .ok_or_else(|| "malformed hook frame: scalar".to_string())
        } else {
            Err("malformed hook frame: surrogate".to_string())
        }
    } else if (0xDC00..0xE000).contains(&unit) {
        Err("malformed hook frame: surrogate".to_string())
    } else {
        char::from_u32(unit).ok_or_else(|| "malformed hook frame: scalar".to_string())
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
    pairs.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn take_str(pairs: &[(String, Val)], key: &str) -> Result<String, String> {
    match get(pairs, key) {
        Some(Val::Str(s)) => Ok(s.clone()),
        _ => Err(format!("malformed hook frame: {key}")),
    }
}

fn opt_str(pairs: &[(String, Val)], key: &str) -> Result<Option<String>, String> {
    match get(pairs, key) {
        None => Ok(None),
        Some(Val::Str(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("malformed hook frame: {key}")),
    }
}

fn take_int(pairs: &[(String, Val)], key: &str) -> Result<u64, String> {
    match get(pairs, key) {
        Some(Val::Int(n)) => Ok(*n),
        _ => Err(format!("malformed hook frame: {key}")),
    }
}

/// Exact required keys plus optional keys: no unknown fields,
/// no duplicates, all required present.
fn exact_keys_opt(
    pairs: &[(String, Val)],
    required: &[&str],
    optional: &[&str],
) -> Result<(), String> {
    if pairs.len() > required.len() + optional.len() {
        return Err("malformed hook frame: keys".to_string());
    }
    let mut seen = 0u64;
    for (name, _) in pairs {
        let slot = required
            .iter()
            .chain(optional.iter())
            .position(|key| *key == name)
            .ok_or_else(|| "malformed hook frame: keys".to_string())?;
        if seen & (1 << slot) != 0 {
            return Err("malformed hook frame: keys".to_string());
        }
        seen |= 1 << slot;
    }
    for key in required {
        if !pairs.iter().any(|(name, _)| name == key) {
            return Err("malformed hook frame: keys".to_string());
        }
    }
    Ok(())
}

/// `hook/pre_tool` verdict from the plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreVerdict {
    Allow {
        note: Option<String>,
    },
    Deny {
        reason: String,
        note: Option<String>,
    },
}

/// `hook/turn` steering from the plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnReply {
    Continue { note: Option<String> },
    Stop { note: Option<String> },
}

/// `hook/session` reply from an advisory hook.
///
/// v0's `{}` and `{"note":s}` remain valid and mean continue; v1 adds
/// `{"verdict":"continue"}` and `{"verdict":"retire","reason"?:s,"note"?:s}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionReply {
    Continue {
        note: Option<String>,
    },
    Retire {
        reason: Option<String>,
        note: Option<String>,
    },
}

/// Builds `hook/pre_tool` params.
pub fn pre_tool_params(tool: &str, args: &[u8]) -> Vec<u8> {
    format!(
        "{{\"tool\":{},\"args\":{}}}",
        esc(tool),
        esc(&b64encode(args))
    )
    .into_bytes()
}

/// Parses a `hook/pre_tool` reply.
pub fn parse_pre_reply(input: &[u8]) -> Result<PreVerdict, String> {
    let pairs = parse_flat(input)?;
    exact_keys_opt(&pairs, &["verdict"], &["reason", "note"])?;
    match take_str(&pairs, "verdict")?.as_str() {
        "allow" => Ok(PreVerdict::Allow {
            note: opt_str(&pairs, "note")?,
        }),
        "deny" => {
            let reason = take_str(&pairs, "reason")?;
            if reason.is_empty() {
                return Err("malformed hook frame: reason".to_string());
            }
            Ok(PreVerdict::Deny {
                reason,
                note: opt_str(&pairs, "note")?,
            })
        }
        _ => Err("malformed hook frame: verdict".to_string()),
    }
}

/// Builds `hook/post_tool` params (`ok`: 1 settled, 0 failed).
pub fn post_tool_params(tool: &str, ok: bool, output: &[u8]) -> Vec<u8> {
    format!(
        "{{\"tool\":{},\"ok\":{},\"output\":{}}}",
        esc(tool),
        u64::from(ok),
        esc(&b64encode(output))
    )
    .into_bytes()
}

/// Parses a `hook/post_tool` reply (optional note only).
pub fn parse_post_reply(input: &[u8]) -> Result<Option<String>, String> {
    let pairs = parse_flat(input)?;
    exact_keys_opt(&pairs, &[], &["note"])?;
    opt_str(&pairs, "note")
}

/// Builds `hook/turn` params.
pub fn turn_params(turn: u32, outcome: &str) -> Vec<u8> {
    format!("{{\"turn\":{turn},\"outcome\":{}}}", esc(outcome)).into_bytes()
}

/// Parses a `hook/turn` reply.
pub fn parse_turn_reply(input: &[u8]) -> Result<TurnReply, String> {
    let pairs = parse_flat(input)?;
    exact_keys_opt(&pairs, &["steer"], &["note"])?;
    match take_str(&pairs, "steer")?.as_str() {
        "continue" => Ok(TurnReply::Continue {
            note: opt_str(&pairs, "note")?,
        }),
        "stop" => Ok(TurnReply::Stop {
            note: opt_str(&pairs, "note")?,
        }),
        _ => Err("malformed hook frame: steer".to_string()),
    }
}

/// Builds a `hook/observe` event body.
pub fn observe_event(
    point: &str,
    tool: Option<&str>,
    turn: Option<u32>,
    note: Option<&str>,
) -> Vec<u8> {
    let mut out = format!("{{\"point\":{}", esc(point));
    if let Some(tool) = tool {
        out.push_str(&format!(",\"tool\":{}", esc(tool)));
    }
    if let Some(turn) = turn {
        out.push_str(&format!(",\"turn\":{turn}"));
    }
    if let Some(note) = note {
        out.push_str(&format!(",\"note\":{}", esc(note)));
    }
    out.push('}');
    out.into_bytes()
}

/// Builds one lifecycle event body for `hook/session` and
/// `hook/observe`. The event shape is deliberately flat and bounded:
/// task output stays host-owned and is represented by its byte count.
pub fn session_event(event: &crate::SessionEvent) -> Result<Vec<u8>, String> {
    let mut out = String::from("{\"event\":");
    match event {
        crate::SessionEvent::Started { session } => {
            out.push_str(&esc("session_started"));
            out.push_str(",\"session\":");
            out.push_str(&bounded_text(
                session.as_str(),
                crate::MAX_SESSION_FIELD_BYTES,
            )?);
        }
        crate::SessionEvent::TurnStarted { session, turn } => {
            out.push_str(&esc("turn_started"));
            out.push_str(",\"session\":");
            out.push_str(&bounded_text(
                session.as_str(),
                crate::MAX_SESSION_FIELD_BYTES,
            )?);
            out.push_str(&format!(",\"turn\":{turn}"));
        }
        crate::SessionEvent::ToolCompleted { session, tool, ok } => {
            out.push_str(&esc("tool_completed"));
            out.push_str(",\"session\":");
            out.push_str(&bounded_text(
                session.as_str(),
                crate::MAX_SESSION_FIELD_BYTES,
            )?);
            out.push_str(",\"tool\":");
            out.push_str(&bounded_text(tool, crate::MAX_SESSION_FIELD_BYTES)?);
            out.push_str(&format!(",\"ok\":{}", u64::from(*ok)));
        }
        crate::SessionEvent::TurnCompleted {
            session,
            turn,
            outcome,
        } => {
            out.push_str(&esc("turn_completed"));
            out.push_str(",\"session\":");
            out.push_str(&bounded_text(
                session.as_str(),
                crate::MAX_SESSION_FIELD_BYTES,
            )?);
            out.push_str(&format!(",\"turn\":{turn},\"outcome\":"));
            out.push_str(&bounded_text(outcome, crate::MAX_SESSION_FIELD_BYTES)?);
        }
        crate::SessionEvent::TaskCompleted {
            session,
            task,
            label,
            status,
            output_bytes,
            error,
        } => {
            out.push_str(&esc("task_completed"));
            out.push_str(",\"session\":");
            out.push_str(&bounded_text(
                session.as_str(),
                crate::MAX_SESSION_FIELD_BYTES,
            )?);
            out.push_str(",\"task\":");
            out.push_str(&bounded_text(
                task.as_str(),
                crate::MAX_SESSION_FIELD_BYTES,
            )?);
            out.push_str(",\"label\":");
            out.push_str(&bounded_text(label, crate::MAX_SESSION_FIELD_BYTES)?);
            out.push_str(",\"status\":");
            out.push_str(&esc(status.as_str()));
            out.push_str(&format!(",\"bytes\":{output_bytes}"));
            if let Some(error) = error {
                out.push_str(",\"error\":");
                out.push_str(&bounded_text(error, crate::MAX_SESSION_ERROR_BYTES)?);
            }
        }
        crate::SessionEvent::Finished { session, outcome } => {
            out.push_str(&esc("session_finished"));
            out.push_str(",\"session\":");
            out.push_str(&bounded_text(
                session.as_str(),
                crate::MAX_SESSION_FIELD_BYTES,
            )?);
            out.push_str(",\"outcome\":");
            out.push_str(&bounded_text(outcome, crate::MAX_SESSION_FIELD_BYTES)?);
        }
    }
    out.push('}');
    Ok(out.into_bytes())
}

/// Extracts only the event discriminator for a fixture or host observer.
/// Unknown event fields remain forward-compatible at this inspection seam.
pub fn parse_session_event_name(input: &[u8]) -> Result<String, String> {
    let pairs = parse_flat(input)?;
    take_str(&pairs, "event")
}

fn bounded_text(text: &str, max: usize) -> Result<String, String> {
    if text.is_empty() || text.len() > max || text.chars().any(char::is_control) {
        return Err("session event field exceeds its bound".to_string());
    }
    Ok(esc(text))
}

/// Builds one v1 fact frame: flat object with `event` first, `session`
/// second, optional `channel`, and bounded flat string fields. Field
/// names are lowercase `[a-z0-9_]`, at most 32 bytes, unique, and not
/// `event`, `session`, or `channel`.
pub fn fact_event(fact: &HookFact) -> Result<Vec<u8>, String> {
    let mut out = format!(
        "{{\"event\":{},\"session\":{}",
        esc(fact.event.as_str()),
        bounded_text(fact.session.as_str(), crate::MAX_SESSION_FIELD_BYTES)?,
    );
    if let Some(channel) = &fact.channel {
        out.push_str(",\"channel\":");
        out.push_str(&bounded_text(channel, crate::MAX_SESSION_FIELD_BYTES)?);
    }
    let mut seen: Vec<&str> = Vec::new();
    for (key, value) in &fact.fields {
        if key.is_empty()
            || key.len() > 32
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(format!("malformed fact field name {key:?}"));
        }
        if matches!(key.as_str(), "event" | "session" | "channel") {
            return Err(format!("fact field {key:?} is reserved"));
        }
        if seen.contains(&key.as_str()) {
            return Err(format!("duplicate fact field {key:?}"));
        }
        seen.push(key.as_str());
        out.push(',');
        out.push_str(&esc(key));
        out.push(':');
        out.push_str(&bounded_text(value, crate::MAX_SESSION_FIELD_BYTES)?);
    }
    out.push('}');
    Ok(out.into_bytes())
}

/// Parses a `hook/session` reply. v0 note-only shapes stay valid; the
/// retire verdict carries an optional non-empty reason and note, and no
/// other keys are accepted.
pub fn parse_session_reply(input: &[u8]) -> Result<SessionReply, String> {
    let pairs = parse_flat(input)?;
    if get(&pairs, "verdict").is_none() {
        exact_keys_opt(&pairs, &[], &["note"])?;
        return Ok(SessionReply::Continue {
            note: opt_str(&pairs, "note")?,
        });
    }
    exact_keys_opt(&pairs, &["verdict"], &["reason", "note"])?;
    match take_str(&pairs, "verdict")?.as_str() {
        "continue" => {
            if get(&pairs, "reason").is_some() {
                return Err("malformed hook frame: reason".to_string());
            }
            Ok(SessionReply::Continue {
                note: opt_str(&pairs, "note")?,
            })
        }
        "retire" => {
            let reason = opt_str(&pairs, "reason")?;
            if reason.as_deref() == Some("") {
                return Err("malformed hook frame: reason".to_string());
            }
            Ok(SessionReply::Retire {
                reason,
                note: opt_str(&pairs, "note")?,
            })
        }
        _ => Err("malformed hook frame: verdict".to_string()),
    }
}

/// Encodes one retirement as the flat JSON payload body stored after
/// the `eve/hook-retire-v0` schema line. Empty optional fields encode as
/// empty strings; the decoder maps empty back to `None`.
pub fn retire_payload(record: &Retirement) -> Vec<u8> {
    format!(
        "{{\"v\":1,\"hook\":{},\"reason\":{},\"note\":{},\"event\":{}}}",
        esc(&record.hook),
        esc(record.reason.as_deref().unwrap_or("")),
        esc(record.note.as_deref().unwrap_or("")),
        esc(record.event.as_str()),
    )
    .into_bytes()
}

/// Parses one retirement payload body (exact keys, version 1, event
/// from the closed vocabulary).
pub fn parse_retire_payload(input: &[u8]) -> Result<Retirement, String> {
    let pairs = parse_flat(input)?;
    exact_keys_opt(&pairs, &["v", "hook", "reason", "note", "event"], &[])?;
    if take_int(&pairs, "v")? != 1 {
        return Err("malformed retire record: version".to_string());
    }
    let hook = take_str(&pairs, "hook")?;
    if hook.is_empty() {
        return Err("malformed retire record: hook".to_string());
    }
    let reason = take_str(&pairs, "reason")?;
    let note = take_str(&pairs, "note")?;
    let event_text = take_str(&pairs, "event")?;
    let Some(event) = FactName::parse(&event_text) else {
        return Err("malformed retire record: event".to_string());
    };
    Ok(Retirement {
        hook,
        reason: (!reason.is_empty()).then_some(reason),
        note: (!note.is_empty()).then_some(note),
        event,
    })
}

/// Encodes one hook receipt payload (flat JSON, exact keys).
pub fn receipt_payload(receipt: &crate::receipt::HookReceipt) -> Vec<u8> {
    format!(
        "{{\"v\":{},\"hook\":{},\"kind\":{},\"fact\":{},\"scope\":{},\"outcome\":{},\"order\":{},\"text\":{}}}",
        crate::receipt::RECEIPT_VERSION,
        esc(&receipt.hook),
        esc(receipt.kind.as_str()),
        esc(&receipt.fact),
        esc(&receipt.scope),
        esc(receipt.outcome.as_str()),
        receipt.order,
        esc(&receipt.text),
    )
    .into_bytes()
}

/// Parses one receipt payload body (exact keys, version 1, closed
/// kind/outcome vocabularies, every field within its contract bound).
pub fn parse_receipt_payload(input: &[u8]) -> Result<crate::receipt::HookReceipt, String> {
    let pairs = parse_flat(input)?;
    exact_keys_opt(
        &pairs,
        &[
            "v", "hook", "kind", "fact", "scope", "outcome", "order", "text",
        ],
        &[],
    )?;
    if take_int(&pairs, "v")? != crate::receipt::RECEIPT_VERSION {
        return Err("malformed receipt record: version".to_string());
    }
    let hook = take_str(&pairs, "hook")?;
    let kind_text = take_str(&pairs, "kind")?;
    let Some(kind) = crate::receipt::ReceiptKind::parse(&kind_text) else {
        return Err("malformed receipt record: kind".to_string());
    };
    let fact = take_str(&pairs, "fact")?;
    let scope = take_str(&pairs, "scope")?;
    let outcome_text = take_str(&pairs, "outcome")?;
    let Some(outcome) = crate::receipt::ReceiptOutcome::parse(&outcome_text) else {
        return Err("malformed receipt record: outcome".to_string());
    };
    let order = u32::try_from(take_int(&pairs, "order")?)
        .map_err(|_| "malformed receipt record: order".to_string())?;
    let text = take_str(&pairs, "text")?;
    let receipt = crate::receipt::HookReceipt {
        hook,
        kind,
        fact,
        scope,
        outcome,
        order,
        text,
    };
    crate::receipt::validate_receipt(&receipt)?;
    Ok(receipt)
}

/// Parses a `hook/observed` reply (fixture test seam).
pub fn parse_observed(input: &[u8]) -> Result<u64, String> {
    let pairs = parse_flat(input)?;
    exact_keys_opt(&pairs, &["count"], &[])?;
    take_int(&pairs, "count")
}

/// Builds a `hook/observed` reply body.
pub fn observed_reply(count: u64) -> Vec<u8> {
    format!("{{\"count\":{count}}}").into_bytes()
}

/// Builds a bounded ordered event-name reply (fixture test seam).
pub fn events_reply(events: &[String]) -> Vec<u8> {
    let joined = events.join(",");
    format!("{{\"events\":{}}}", esc(&joined)).into_bytes()
}

/// Parses the event-name reply used by the supervised fixture.
pub fn parse_events(input: &[u8]) -> Result<Vec<String>, String> {
    let pairs = parse_flat(input)?;
    let value = take_str(&pairs, "events")?;
    if value.is_empty() {
        Ok(Vec::new())
    } else {
        Ok(value.split(',').map(str::to_string).collect())
    }
}

/// Builds a `hook/calls` reply body (fixture test seam:
/// per-point call counters).
pub fn calls_reply(pre: u64, post: u64, turn: u64) -> Vec<u8> {
    format!("{{\"pre\":{pre},\"post\":{post},\"turn\":{turn}}}").into_bytes()
}

/// Parses a `hook/calls` reply body.
pub fn parse_calls(input: &[u8]) -> Result<(u64, u64, u64), String> {
    let pairs = parse_flat(input)?;
    exact_keys_opt(&pairs, &["pre", "post", "turn"], &[])?;
    Ok((
        take_int(&pairs, "pre")?,
        take_int(&pairs, "post")?,
        take_int(&pairs, "turn")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `\u` escape must not eat the character after it.
    ///
    /// The escape arm used to advance once more than the hex digits
    /// consumed: `parse_unit` moved past the four digits, and the
    /// shared increment then skipped a fifth byte. `\u0041B` read as
    /// `A` (the `B` vanished), and a surrogate pair ate the char
    /// after its second unit. Both now round-trip exactly.
    #[test]
    fn unicode_escapes_do_not_eat_the_next_character() {
        assert_eq!(
            parse_pre_reply(b"{\"verdict\":\"allow\",\"note\":\"a\\u0041b\"}"),
            Ok(PreVerdict::Allow {
                note: Some("aAb".to_string())
            })
        );
        assert_eq!(
            parse_pre_reply(b"{\"verdict\":\"allow\",\"note\":\"\\u00e9xy\"}"),
            Ok(PreVerdict::Allow {
                note: Some("\u{e9}xy".to_string())
            })
        );
        assert_eq!(
            parse_pre_reply(b"{\"verdict\":\"allow\",\"note\":\"\\ud83d\\ude00z\"}"),
            Ok(PreVerdict::Allow {
                note: Some("\u{1f600}z".to_string())
            })
        );
    }

    #[test]
    fn pre_reply_shapes() {
        assert_eq!(
            parse_pre_reply(b"{\"verdict\":\"allow\"}"),
            Ok(PreVerdict::Allow { note: None })
        );
        assert_eq!(
            parse_pre_reply(b"{\"verdict\":\"allow\",\"note\":\"n\"}"),
            Ok(PreVerdict::Allow {
                note: Some("n".to_string())
            })
        );
        assert_eq!(
            parse_pre_reply(b"{\"verdict\":\"deny\",\"reason\":\"no\"}"),
            Ok(PreVerdict::Deny {
                reason: "no".to_string(),
                note: None
            })
        );
        for bad in [
            &b"{\"verdict\":\"deny\"}"[..],
            b"{\"verdict\":\"deny\",\"reason\":\"\"}",
            b"{\"verdict\":\"maybe\"}",
            b"{\"verdict\":\"allow\",\"x\":1}",
            b"{\"verdict\":\"allow\",\"verdict\":\"allow\"}",
            b"{\"reason\":\"x\"}",
        ] {
            assert!(parse_pre_reply(bad).is_err(), "rejects {bad:?}");
        }
    }

    /// The post-tool and turn wire shapes, request and reply.
    ///
    /// The design note gives both halves exactly — `{"tool":s,"ok":u,
    /// "output":"<base64>"}` with **`ok`: 1/0**, answered by exactly
    /// `{"note"?:s}`; and `{"turn":u,"outcome":s}` answered by exactly
    /// `{"steer":"continue"|"stop","note"?:s}`. Neither encoder had a
    /// single assertion: `pre_tool_params` had a round-trip check and
    /// these two had nothing, so a change to either would have been
    /// caught by no test in the tree.
    ///
    /// `ok` as `1`/`0` rather than `true`/`false` is the sharp part. It
    /// looks like a mistake someone would tidy up, and tidying it would
    /// break every hook written against v0: the plugin parses the
    /// number, gets a boolean, and either rejects the frame or silently
    /// misreads it. Nothing in the protocol would complain — the wire
    /// would still be valid JSON.
    ///
    /// The reply side is the other half. "Exactly" means the reply
    /// parsers accept a known key set and refuse anything else, which is
    /// what keeps a hook from smuggling fields past a host that dispatches
    /// on what it understands. A permissive parser would accept a reply
    /// carrying a `steer` where no `steer` belongs.
    #[test]
    fn post_tool_and_turn_wire_shapes_are_exact_on_both_sides() {
        use super::{parse_post_reply, parse_turn_reply, post_tool_params, turn_params};

        // Request: exact keys, ok as 1/0, output base64.
        let sent = String::from_utf8(post_tool_params("fs_read", true, b"hi")).expect("ascii");
        assert_eq!(
            sent, r#"{"tool":"fs_read","ok":1,"output":"aGk="}"#,
            "the request carries exactly these fields, with ok as the \
             number 1 and the output base64-encoded"
        );
        let sent_fail = String::from_utf8(post_tool_params("fs_read", false, b"")).expect("ascii");
        assert!(
            sent_fail.contains(r#""ok":0"#),
            "and failure is 0, not a quoted boolean: {sent_fail}"
        );

        // Reply: note is optional, and nothing else is admitted.
        assert_eq!(parse_post_reply(b"{}").expect("empty reply"), None);
        assert_eq!(
            parse_post_reply(br#"{"note":"seen"}"#).expect("noted"),
            Some("seen".to_string())
        );
        for extra in [
            r#"{"note":"a","extra":1}"#,
            r#"{"steer":"stop"}"#,
            r#"{"ok":1}"#,
        ] {
            assert!(
                parse_post_reply(extra.as_bytes()).is_err(),
                "a post-tool reply carrying {extra} must be refused"
            );
        }

        // Turn: exact request keys, and a reply that must say which way.
        let turn = String::from_utf8(turn_params(3, "completed")).expect("ascii");
        assert_eq!(
            turn, r#"{"turn":3,"outcome":"completed"}"#,
            "the turn request carries exactly turn and outcome"
        );
        assert!(
            matches!(
                parse_turn_reply(br#"{"steer":"continue"}"#).expect("continue"),
                TurnReply::Continue { .. }
            ),
            "continue parses"
        );
        assert!(
            matches!(
                parse_turn_reply(br#"{"steer":"stop","note":"end"}"#).expect("stop"),
                TurnReply::Stop { .. }
            ),
            "stop with a note parses"
        );
        for bad in [
            r#"{"steer":"maybe"}"#,
            r#"{}"#,
            r#"{"steer":"stop","extra":1}"#,
        ] {
            assert!(
                parse_turn_reply(bad.as_bytes()).is_err(),
                "a turn reply of {bad} must be refused"
            );
        }
    }

    /// A task completion frame carries a byte *count*, never the result.
    ///
    /// The design note says task results "are represented by bounded
    /// `bytes` metadata, not copied into a hook frame". Today that is
    /// structural — `SessionEvent::TaskCompleted` has no result field
    /// to copy — which is exactly why it needs a test. The plausible
    /// future change is not a leak; it is a feature: giving hooks the
    /// first few hundred bytes of output because that would be useful
    /// for progress reporting. That change would hand every hook in the
    /// chain a slice of task output, and nothing else would notice.
    ///
    /// Asserting the frame's exact key set is what holds the line. A
    /// narrower check — that the byte count is right, or that no
    /// `output` key appears — passes against an addition named `result`,
    /// `preview`, or `snippet`. Naming every key that *is* allowed means
    /// any new one has to be a deliberate edit to this test.
    ///
    /// The count itself is also worth pinning as a number rather than a
    /// quoted string: `bytes:4` and `bytes:"4"` both "look" right in a
    /// diff, and only one of them is the shape a parser expects.
    #[test]
    fn a_task_completion_frame_carries_a_count_and_no_result_payload() {
        use crate::{SessionEvent, SessionId};
        let sid = || SessionId::new("s").expect("a valid session id");
        let body = String::from_utf8(
            session_event(&SessionEvent::TaskCompleted {
                session: sid(),
                task: tasks::TaskId::new("task-1").expect("a task id"),
                label: "build".to_string(),
                status: tasks::TaskStatus::Succeeded,
                output_bytes: 4,
                error: None,
            })
            .expect("frame builds"),
        )
        .expect("ascii body");

        // The count is present, unquoted, and equal to what the caller
        // declared.
        assert!(
            body.contains("\"bytes\":4"),
            "the frame carries the byte count as a number: {body}"
        );

        // The exact key set, so an added field cannot slip through.
        let keys: Vec<&str> = body
            .match_indices("\":")
            .filter_map(|(index, _)| {
                let start = body[..index].rfind(',').map(|c| c + 1).unwrap_or(1);
                Some(
                    body[start..index]
                        .trim_start_matches('{')
                        .split(':')
                        .next()
                        .unwrap_or("")
                        .trim_matches('"'),
                )
            })
            .collect();
        assert_eq!(
            keys,
            vec!["event", "session", "task", "label", "status", "bytes"],
            "the frame carries exactly these keys and no result payload: {body}"
        );

        // Spelled out as well, because a key-set comparison reports a
        // missing/extra pair without saying which side is which.
        for forbidden in ["output", "result", "payload", "preview", "snippet", "text"] {
            assert!(
                !body.contains(&format!("\"{forbidden}\"")),
                "a result payload key {forbidden:?} must not appear: {body}"
            );
        }

        // The optional error is the one field that legitimately carries
        // host text, and it is bounded separately from the rest.
        let with_error = String::from_utf8(
            session_event(&SessionEvent::TaskCompleted {
                session: sid(),
                task: tasks::TaskId::new("task-2").expect("a task id"),
                label: "build".to_string(),
                status: tasks::TaskStatus::Failed,
                output_bytes: 0,
                error: Some("boom".to_string()),
            })
            .expect("frame builds"),
        )
        .expect("ascii body");
        assert!(
            with_error.contains("\"error\":\"boom\""),
            "a failure carries its diagnostic head: {with_error}"
        );
        assert!(
            with_error.contains("\"bytes\":0"),
            "and still reports a byte count, zero included: {with_error}"
        );
        assert!(
            !with_error.contains("\"output\"") && !with_error.contains("\"result\""),
            "the error is a diagnostic, not the result: {with_error}"
        );
    }

    /// The six v0 event names, exactly as spelled on the wire.
    ///
    /// The design note lists them as a closed set — `session_started`,
    /// `turn_started`, `tool_completed`, `turn_completed`,
    /// `task_completed`, `session_finished` — and that enumeration *is*
    /// the contract. These names cross the process boundary to plugins
    /// that were written against a frozen v0 protocol, so a rename is an
    /// ABI break: the host would emit a name no third-party hook
    /// dispatches on, and the failure shows up as a hook that silently
    /// stops firing rather than as an error.
    ///
    /// Only one of the six was asserted. The shape test beside this one
    /// checks `task_completed` and the refusal path; the other five were
    /// visible only indirectly, through `hook_events` in the integration
    /// suite, which needs a live subprocess and a real hook binary. The
    /// mapping itself is a pure function, so the whole ABI surface is
    /// assertable here with no process anywhere.
    ///
    /// The round trip matters as much as the literals: the encoder emits
    /// the name and `parse_session_event_name` reads it back, so a
    /// change to one side of that pair cannot pass while the other
    /// disagrees. There is deliberately no allowlist in the parser — it
    /// returns whatever it was given — so this test is the only thing
    /// holding the enumeration closed.
    #[test]
    fn the_six_v0_session_event_names_are_exactly_as_documented() {
        use crate::{SessionEvent, SessionId};
        let sid = || SessionId::new("s").expect("a valid session id");
        let event = |variant: SessionEvent| {
            let body = session_event(&variant).expect("frame builds");
            let name = parse_session_event_name(&body).expect("the name round-trips out");
            let text = String::from_utf8(body).expect("ascii body");
            // The name must be the first field, so a reader can dispatch
            // on it before parsing anything else.
            assert!(
                text.starts_with(&format!("{{\"event\":\"{name}\"")),
                "the event name leads the frame: {text}"
            );
            name
        };

        assert_eq!(
            event(SessionEvent::Started { session: sid() }),
            "session_started"
        );
        assert_eq!(
            event(SessionEvent::TurnStarted {
                session: sid(),
                turn: 1
            }),
            "turn_started"
        );
        assert_eq!(
            event(SessionEvent::ToolCompleted {
                session: sid(),
                tool: "t".to_string(),
                ok: true,
            }),
            "tool_completed"
        );
        assert_eq!(
            event(SessionEvent::TurnCompleted {
                session: sid(),
                turn: 1,
                outcome: "done".to_string(),
            }),
            "turn_completed"
        );
        assert_eq!(
            event(SessionEvent::TaskCompleted {
                session: sid(),
                task: tasks::TaskId::new("task-1").expect("a task id"),
                label: "job".to_string(),
                status: tasks::TaskStatus::Succeeded,
                output_bytes: 4,
                error: None,
            }),
            "task_completed"
        );
        assert_eq!(
            event(SessionEvent::Finished {
                session: sid(),
                outcome: "done".to_string(),
            }),
            "session_finished"
        );
    }

    #[test]
    fn session_event_shapes_and_event_names() {
        let session = corelib::ids::SessionId::new("s-1").unwrap();
        let body = session_event(&crate::SessionEvent::TaskCompleted {
            session,
            task: tasks::TaskId::new("task-1").unwrap(),
            label: "job".to_string(),
            status: tasks::TaskStatus::Succeeded,
            output_bytes: 4,
            error: None,
        })
        .unwrap();
        assert_eq!(
            parse_session_event_name(&body),
            Ok("task_completed".to_string())
        );
        assert!(session_event(&crate::SessionEvent::Finished {
            session: corelib::ids::SessionId::new("s-1").unwrap(),
            outcome: "x".repeat(crate::MAX_SESSION_FIELD_BYTES + 1),
        })
        .is_err());
    }

    #[test]
    fn post_and_turn_shapes() {
        assert_eq!(parse_post_reply(b"{}"), Ok(None));
        assert_eq!(
            parse_post_reply(b"{\"note\":\"p\"}"),
            Ok(Some("p".to_string()))
        );
        assert!(parse_post_reply(b"{\"note\":1}").is_err());
        assert_eq!(
            parse_turn_reply(b"{\"steer\":\"continue\",\"note\":\"s\"}"),
            Ok(TurnReply::Continue {
                note: Some("s".to_string())
            })
        );
        assert_eq!(
            parse_turn_reply(b"{\"steer\":\"stop\"}"),
            Ok(TurnReply::Stop { note: None })
        );
        assert!(parse_turn_reply(b"{\"steer\":\"later\"}").is_err());
        assert!(parse_turn_reply(b"{\"steer\":\"stop\",\"turn\":1}").is_err());
    }

    #[test]
    fn observe_and_seams_roundtrip() {
        let body = observe_event("post_tool", Some("fs_read"), None, Some("n"));
        let pairs = parse_flat(&body).expect("builds flat");
        exact_keys_opt(&pairs, &["point"], &["tool", "turn", "note"]).expect("shape");
        assert_eq!(parse_observed(&observed_reply(7)), Ok(7));
        assert_eq!(parse_calls(&calls_reply(1, 2, 3)), Ok((1, 2, 3)));
        assert!(parse_calls(b"{\"pre\":1,\"post\":2}").is_err());
        // Payloads survive base64: params builders parse back.
        let params = pre_tool_params("t", b"\x00\xff");
        let pairs = parse_flat(&params).expect("flat");
        assert_eq!(take_str(&pairs, "tool"), Ok("t".to_string()));
        assert_eq!(
            b64decode(&take_str(&pairs, "args").expect("args")).expect("b64"),
            vec![0u8, 255u8]
        );
    }

    #[test]
    fn session_reply_accepts_v0_and_retire_and_refuses_other_shapes() {
        assert_eq!(
            parse_session_reply(b"{}"),
            Ok(SessionReply::Continue { note: None })
        );
        assert_eq!(
            parse_session_reply(br#"{"note":"seen"}"#),
            Ok(SessionReply::Continue {
                note: Some("seen".to_string())
            })
        );
        assert_eq!(
            parse_session_reply(br#"{"verdict":"continue","note":"n"}"#),
            Ok(SessionReply::Continue {
                note: Some("n".to_string())
            })
        );
        assert_eq!(
            parse_session_reply(br#"{"verdict":"retire"}"#),
            Ok(SessionReply::Retire {
                reason: None,
                note: None
            })
        );
        assert_eq!(
            parse_session_reply(br#"{"verdict":"retire","reason":"policy","note":"n"}"#),
            Ok(SessionReply::Retire {
                reason: Some("policy".to_string()),
                note: Some("n".to_string())
            })
        );
        for bad in [
            r#"{"verdict":"retire","reason":""}"#,
            r#"{"verdict":"continue","reason":"x"}"#,
            r#"{"verdict":"maybe"}"#,
            r#"{"verdict":"retire","reason":"r","extra":1}"#,
            r#"{"verdict":1}"#,
            r#"{"reason":"x"}"#,
        ] {
            assert!(
                parse_session_reply(bad.as_bytes()).is_err(),
                "a session reply of {bad} must be refused"
            );
        }
    }

    #[test]
    fn retire_payload_round_trips_and_fact_frames_are_flat_and_bounded() {
        use corelib::SessionId;
        let sid = SessionId::new("s").expect("session id");
        let fact = HookFact::new(FactName::ChannelTurn, sid.clone())
            .with_channel("slack:dm:C1")
            .with_field("receipt", "slack:E1");
        let body = fact_event(&fact).expect("fact frame");
        let text = String::from_utf8(body).expect("utf8");
        assert_eq!(
            text,
            r#"{"event":"channel_turn","session":"s","channel":"slack:dm:C1","receipt":"slack:E1"}"#
        );
        assert!(fact_event(
            &HookFact::new(FactName::ChannelTurn, sid.clone()).with_field("event", "x")
        )
        .is_err());
        assert!(fact_event(
            &HookFact::new(FactName::ChannelTurn, sid.clone())
                .with_field("receipt", "r".repeat(crate::MAX_SESSION_FIELD_BYTES + 1))
        )
        .is_err());
        let record = Retirement {
            hook: "audit".to_string(),
            reason: Some("why".to_string()),
            note: None,
            event: FactName::ToolCompleted,
        };
        let payload = retire_payload(&record);
        assert_eq!(parse_retire_payload(&payload), Ok(record));
        for bad in [
            r#"{"v":2,"hook":"a","reason":"","note":"","event":"tool_completed"}"#,
            r#"{"v":1,"hook":"","reason":"","note":"","event":"tool_completed"}"#,
            r#"{"v":1,"hook":"a","reason":"","note":"","event":"nope"}"#,
            r#"{"v":1,"hook":"a","reason":"","note":""}"#,
        ] {
            assert!(
                parse_retire_payload(bad.as_bytes()).is_err(),
                "a retire payload of {bad} must be refused"
            );
        }
    }
}
