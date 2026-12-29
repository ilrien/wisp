//! Pinned payload validation for dynamic schedules
//! (`docs/design/dynamic-schedules-v0.md`): `wisp-dynamic-payload-v0`.
//!
//! A payload is UTF-8 JSON text for a strict object with a required
//! `task` string (1..=4096 bytes after trimming) and an optional
//! `context` string (0..=2048 bytes). No other keys, duplicate keys,
//! non-string values, control characters other than newline and tab, or
//! trailing bytes are accepted. The parser is deliberately small and
//! owned here rather than borrowed from a provider module, so the
//! schedules crate stays free of network/provider dependencies.

use crate::dynamic::{MAX_CONTEXT_BYTES, MAX_PAYLOAD_BYTES, MAX_TASK_BYTES};

/// Validates payload text against `wisp-dynamic-payload-v0`.
pub fn validate_payload(payload: &str) -> Result<(), String> {
    if payload.len() < 2 {
        return Err("payload must be a JSON object of at least 2 bytes".to_string());
    }
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(format!(
            "payload exceeds {MAX_PAYLOAD_BYTES} bytes (got {})",
            payload.len()
        ));
    }
    let mut parser = Parser::new(payload.as_bytes());
    parser.skip_ws();
    parser.expect(b'{')?;
    let mut task: Option<String> = None;
    let mut context: Option<String> = None;
    parser.skip_ws();
    if parser.peek() != Some(b'}') {
        loop {
            parser.skip_ws();
            let key = parser.string()?;
            if key != "task" && key != "context" {
                return Err(format!(
                    "unknown payload field {key:?} (allowed: task, context)"
                ));
            }
            parser.skip_ws();
            parser.expect(b':')?;
            parser.skip_ws();
            let value = parser.string()?;
            if key == "task" {
                if task.is_some() {
                    return Err("duplicate payload field \"task\"".to_string());
                }
                task = Some(value);
            } else {
                if context.is_some() {
                    return Err("duplicate payload field \"context\"".to_string());
                }
                context = Some(value);
            }
            parser.skip_ws();
            match parser.peek() {
                Some(b',') => {
                    parser.pos += 1;
                }
                Some(b'}') => break,
                _ => return Err(format!("expected ',' or '}}' at byte {}", parser.pos)),
            }
        }
    }
    parser.expect(b'}')?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing bytes at byte {}", parser.pos));
    }
    let Some(task) = task else {
        return Err("missing required payload field \"task\"".to_string());
    };
    if task.trim().is_empty() {
        return Err("task must not be empty".to_string());
    }
    if task.len() > MAX_TASK_BYTES {
        return Err(format!("task exceeds {MAX_TASK_BYTES} bytes"));
    }
    check_chars(&task, "task")?;
    if let Some(context) = context {
        if context.len() > MAX_CONTEXT_BYTES {
            return Err(format!("context exceeds {MAX_CONTEXT_BYTES} bytes"));
        }
        check_chars(&context, "context")?;
    }
    Ok(())
}

fn check_chars(value: &str, what: &str) -> Result<(), String> {
    if value
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
    {
        return Err(format!("{what} contains a control character"));
    }
    Ok(())
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!(
                "expected '{}' at byte {}",
                byte as char,
                self.pos.min(self.bytes.len())
            ))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(byte) = self.peek() else {
                return Err("unterminated JSON string".to_string());
            };
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(escape) = self.peek() else {
                        return Err("unterminated JSON escape".to_string());
                    };
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&first) {
                                if self.peek() != Some(b'\\') {
                                    return Err("lone high surrogate in JSON string".to_string());
                                }
                                self.pos += 1;
                                if self.peek() != Some(b'u') {
                                    return Err("lone high surrogate in JSON string".to_string());
                                }
                                self.pos += 1;
                                let second = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&second) {
                                    return Err("bad low surrogate in JSON string".to_string());
                                }
                                let scalar = 0x10000
                                    + ((u32::from(first) - 0xD800) << 10)
                                    + (u32::from(second) - 0xDC00);
                                char::from_u32(scalar)
                                    .ok_or_else(|| "bad unicode scalar".to_string())?
                            } else if (0xDC00..=0xDFFF).contains(&first) {
                                return Err("lone low surrogate in JSON string".to_string());
                            } else {
                                char::from_u32(u32::from(first))
                                    .ok_or_else(|| "bad unicode scalar".to_string())?
                            };
                            out.push(ch);
                        }
                        _ => return Err(format!("bad JSON escape at byte {}", self.pos)),
                    }
                }
                byte if byte < 0x20 => {
                    return Err(format!(
                        "unescaped control byte in JSON string at byte {}",
                        self.pos - 1
                    ));
                }
                byte if byte < 0x80 => out.push(byte as char),
                _ => {
                    // A multi-byte UTF-8 sequence: validate it as one
                    // scalar from the original string bytes.
                    let start = self.pos - 1;
                    let rest = std::str::from_utf8(&self.bytes[start..])
                        .map_err(|_| "invalid UTF-8 in JSON string".to_string())?;
                    let ch = rest
                        .chars()
                        .next()
                        .ok_or_else(|| "invalid UTF-8 in JSON string".to_string())?;
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
    }

    fn hex4(&mut self) -> Result<u16, String> {
        let end = self.pos + 4;
        let Some(slice) = self.bytes.get(self.pos..end) else {
            return Err("truncated \\u escape".to_string());
        };
        let text = std::str::from_utf8(slice).map_err(|_| "bad \\u escape".to_string())?;
        let value = u16::from_str_radix(text, 16).map_err(|_| "bad \\u escape".to_string())?;
        self.pos = end;
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::validate_payload;

    #[test]
    fn valid_task_only_and_task_plus_context_pass() {
        assert!(validate_payload("{\"task\":\"Summarize open issues.\"}").is_ok());
        assert!(validate_payload(
            "{\"task\":\"Draft notes\",\"context\":\"line one\\nline two\\tend\"}"
        )
        .is_ok());
        assert!(validate_payload("{\"context\":\"\",\"task\":\"x\"}").is_ok());
    }

    #[test]
    fn missing_task_and_empty_task_refuse() {
        let missing = validate_payload("{}").expect_err("missing task refuses");
        assert!(missing.contains("task"), "{missing}");
        let empty = validate_payload("{\"task\":\"   \"}").expect_err("empty task refuses");
        assert!(empty.contains("task"), "{empty}");
    }

    #[test]
    fn unknown_and_duplicate_keys_refuse() {
        let unknown = validate_payload("{\"task\":\"x\",\"extra\":\"y\"}")
            .expect_err("unknown field refuses");
        assert!(unknown.contains("extra"), "{unknown}");
        let duplicate = validate_payload("{\"task\":\"x\",\"task\":\"y\"}")
            .expect_err("duplicate field refuses");
        assert!(duplicate.contains("duplicate"), "{duplicate}");
    }

    #[test]
    fn non_string_values_and_bad_json_refuse() {
        for bad in [
            "[]",
            "\"text\"",
            "{\"task\":1}",
            "{\"task\":null}",
            "{\"task\":\"x\"",
            "{\"task\":\"x\"} trailing",
            "{\"task\":\"unterminated}",
            "{\"task\":\"x\",}",
        ] {
            assert!(
                validate_payload(bad).is_err(),
                "payload {bad:?} must refuse"
            );
        }
    }

    #[test]
    fn controls_and_size_caps_refuse() {
        let control = validate_payload("{\"task\":\"bad\\u0001\"}").expect_err("control refuses");
        assert!(control.contains("control"), "{control}");
        let raw = validate_payload("{\"task\":\"bad\u{0001}\"}").expect_err("raw control refuses");
        assert!(!raw.is_empty());
        let long_task = format!("{{\"task\":\"{}\"}}", "a".repeat(4097));
        let error = validate_payload(&long_task).expect_err("long task refuses");
        assert!(error.contains("4096"), "{error}");
        let long_context = format!("{{\"task\":\"x\",\"context\":\"{}\"}}", "a".repeat(2049));
        let error = validate_payload(&long_context).expect_err("long context refuses");
        assert!(error.contains("2048"), "{error}");
        let huge = format!("{{\"task\":\"{}\"}}", "a".repeat(9000));
        let error = validate_payload(&huge).expect_err("payload cap refuses");
        assert!(error.contains("8192"), "{error}");
    }

    #[test]
    fn unicode_escapes_and_raw_utf8_validate() {
        assert!(validate_payload("{\"task\":\"\\u2713 café\"}").is_ok());
        assert!(validate_payload("{\"task\":\"\\ud83d\\ude00\"}").is_ok());
        assert!(validate_payload("{\"task\":\"\\ud800\"}").is_err());
    }
}
