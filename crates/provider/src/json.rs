//! Minimal JSON subset: a bounded value parser for provider
//! responses and a string escaper for request building. Full
//! fidelity is unnecessary — responses need objects, strings, and
//! integers; requests embed caller-supplied schema JSON verbatim.

use std::fmt;

/// Parsed JSON value (duplicate object keys: last wins).
/// `Float` only appears through [`parse_floats`]: the strict
/// [`parse`] entry point still rejects non-integers, so provider
/// and protocol paths keep their exact current behavior and only
/// registry/metadata parsing opts into decimals.
#[derive(Debug, Clone, PartialEq)]
pub enum JVal {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<JVal>),
    Obj(Vec<(String, JVal)>),
}

impl JVal {
    /// Object member lookup.
    pub fn get(&self, key: &str) -> Option<&JVal> {
        match self {
            JVal::Obj(pairs) => pairs.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// Array element lookup.
    pub fn nth(&self, index: usize) -> Option<&JVal> {
        match self {
            JVal::Arr(items) => items.get(index),
            _ => None,
        }
    }

    /// String projection.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            JVal::Str(s) => Some(s),
            _ => None,
        }
    }

    /// Non-negative integer projection.
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            JVal::Int(n) if *n >= 0 => Some(*n as u64),
            _ => None,
        }
    }

    /// Numeric projection. Integers convert exactly when small
    /// (registry costs live far below 2^53); non-finite floats
    /// never parse, so this cannot yield NaN or infinity.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            JVal::Float(f) => Some(*f),
            JVal::Int(n) => Some(*n as f64),
            _ => None,
        }
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Opaque parse-failure carrier (message only, no input echo — the
/// caller wraps it in `ProviderError::Protocol`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError(pub String);

/// Maximum object/array nesting (responses are shallow; anything
/// deeper is hostile or corrupt).
pub const MAX_DEPTH: usize = 32;

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    /// True when fractional/exponent numbers decode as
    /// [`JVal::Float`] (registry metadata); false keeps the
    /// strict integer-only subset for protocol paths.
    floats: bool,
}

impl<'a> Parser<'a> {
    fn fail(&self, what: &str) -> Result<JVal, JsonError> {
        Err(JsonError(format!(
            "invalid JSON at byte {}: {what}",
            self.pos.min(self.bytes.len())
        )))
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8, what: &str) -> Result<(), JsonError> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(JsonError(format!(
                "invalid JSON at byte {}: expected {what}",
                self.pos.min(self.bytes.len())
            )))
        }
    }

    fn literal(&mut self, word: &str, value: JVal) -> Result<JVal, JsonError> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            self.fail("bad literal")
        }
    }

    fn value(&mut self, depth: usize) -> Result<JVal, JsonError> {
        if depth > MAX_DEPTH {
            return Err(JsonError("JSON nesting too deep".to_string()));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => Ok(JVal::Str(self.string()?)),
            Some(b't') => self.literal("true", JVal::Bool(true)),
            Some(b'f') => self.literal("false", JVal::Bool(false)),
            Some(b'n') => self.literal("null", JVal::Null),
            Some(c) if c == b'-' || c.is_ascii_digit() => self.number(),
            _ => self.fail("unexpected value"),
        }
    }

    fn object(&mut self, depth: usize) -> Result<JVal, JsonError> {
        self.pos += 1; // consume '{'
        let mut pairs = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JVal::Obj(pairs));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return self.fail("expected object key");
            }
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':', "':'")?;
            let value = self.value(depth + 1)?;
            pairs.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JVal::Obj(pairs));
                }
                _ => return self.fail("expected ',' or '}'"),
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<JVal, JsonError> {
        self.pos += 1; // consume '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JVal::Arr(items));
        }
        loop {
            items.push(self.value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JVal::Arr(items));
                }
                _ => return self.fail("expected ',' or ']'"),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, JsonError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(JsonError("truncated \\u escape".to_string()));
        }
        let mut unit: u32 = 0;
        for i in 0..4 {
            let digit = self.bytes[self.pos + i];
            let value = match digit {
                b'0'..=b'9' => (digit - b'0') as u32,
                b'a'..=b'f' => (digit - b'a' + 10) as u32,
                b'A'..=b'F' => (digit - b'A' + 10) as u32,
                _ => return Err(JsonError("bad \\u escape".to_string())),
            };
            unit = unit * 16 + value;
        }
        self.pos += 4;
        Ok(unit)
    }

    fn string(&mut self) -> Result<String, JsonError> {
        self.pos += 1; // consume opening quote
        let mut out = String::new();
        loop {
            let byte = match self.bytes.get(self.pos) {
                Some(b) => *b,
                None => return Err(JsonError("unterminated string".to_string())),
            };
            match byte {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    match self.bytes.get(self.pos) {
                        Some(b'"') => out.push('"'),
                        Some(b'\\') => out.push('\\'),
                        Some(b'/') => out.push('/'),
                        Some(b'b') => out.push('\u{0008}'),
                        Some(b'f') => out.push('\u{000C}'),
                        Some(b'n') => out.push('\n'),
                        Some(b'r') => out.push('\r'),
                        Some(b't') => out.push('\t'),
                        Some(b'u') => {
                            self.pos += 1;
                            let unit = self.hex4()?;
                            // Surrogate pair handling (same shape as wisp-fs).
                            let ch = if (0xD800..0xDC00).contains(&unit) {
                                if self.bytes.get(self.pos) == Some(&b'\\')
                                    && self.bytes.get(self.pos + 1) == Some(&b'u')
                                {
                                    self.pos += 2;
                                    let low = self.hex4()?;
                                    if !(0xDC00..0xE000).contains(&low) {
                                        return Err(JsonError("bad low surrogate".to_string()));
                                    }
                                    let scalar = 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
                                    char::from_u32(scalar)
                                        .ok_or_else(|| JsonError("bad scalar".to_string()))?
                                } else {
                                    return Err(JsonError("lone high surrogate".to_string()));
                                }
                            } else if (0xDC00..0xE000).contains(&unit) {
                                return Err(JsonError("lone low surrogate".to_string()));
                            } else {
                                char::from_u32(unit)
                                    .ok_or_else(|| JsonError("bad scalar".to_string()))?
                            };
                            out.push(ch);
                            continue;
                        }
                        _ => {
                            return Err(JsonError("bad escape".to_string()));
                        }
                    };
                    self.pos += 1;
                }
                0x00..=0x1F => {
                    return Err(JsonError("bare control in string".to_string()));
                }
                _ => {
                    // Multi-byte UTF-8: find the char boundary run.
                    let rest = &self.bytes[self.pos..];
                    let text = std::str::from_utf8(rest)
                        .map_err(|_| JsonError("bad UTF-8".to_string()))?;
                    let ch = text
                        .chars()
                        .next()
                        .ok_or_else(|| JsonError("unterminated string".to_string()))?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }

    fn number(&mut self) -> Result<JVal, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits = |p: &Parser<'a>| {
            p.bytes
                .get(p.pos)
                .copied()
                .is_some_and(|c| c.is_ascii_digit())
        };
        if !digits(self) {
            return self.fail("bad number");
        }
        while digits(self) {
            self.pos += 1;
        }
        if self.floats {
            return self.float_tail(start);
        }
        // Fractional/exponent forms are outside the strict subset:
        // the provider vocabulary needs integers only.
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err(JsonError("non-integer number".to_string()));
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| JsonError("bad UTF-8".to_string()))?;
        text.parse::<i64>()
            .map(JVal::Int)
            .map_err(|_| JsonError("integer out of range".to_string()))
    }

    /// Optional fraction/exponent tail after the integer part
    /// (only reached when `floats` is set). Strict JSON number
    /// grammar: a dot needs digits on both sides, an exponent
    /// needs digits after the optional sign. Non-finite results
    /// (`1e999`) are rejected — [`JVal::as_f64`] can never yield
    /// NaN or infinity.
    fn float_tail(&mut self, start: usize) -> Result<JVal, JsonError> {
        let digits = |p: &Parser<'a>| {
            p.bytes
                .get(p.pos)
                .copied()
                .is_some_and(|c| c.is_ascii_digit())
        };
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !digits(self) {
                return self.fail("bad fraction");
            }
            while digits(self) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !digits(self) {
                return self.fail("bad exponent");
            }
            while digits(self) {
                self.pos += 1;
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| JsonError("bad UTF-8".to_string()))?;
        if !is_float {
            return text
                .parse::<i64>()
                .map(JVal::Int)
                .map_err(|_| JsonError("integer out of range".to_string()));
        }
        match text.parse::<f64>() {
            Ok(value) if value.is_finite() => Ok(JVal::Float(value)),
            _ => Err(JsonError("non-finite number".to_string())),
        }
    }
}

/// Parses one complete JSON document. Trailing bytes after the value
/// are a protocol error (callers pass exactly one SSE payload).
pub fn parse(input: &[u8]) -> Result<JVal, JsonError> {
    let mut parser = Parser {
        bytes: input,
        pos: 0,
        floats: false,
    };
    let value = parser.value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(JsonError("trailing bytes".to_string()));
    }
    Ok(value)
}

/// Parses one complete JSON document with decimals enabled
/// (fractional and exponent numbers decode as [`JVal::Float`]).
/// Registry/metadata use only: protocol paths stay on the strict
/// [`parse`] entry point.
pub fn parse_floats(input: &[u8]) -> Result<JVal, JsonError> {
    let mut parser = Parser {
        bytes: input,
        pos: 0,
        floats: true,
    };
    let value = parser.value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(JsonError("trailing bytes".to_string()));
    }
    Ok(value)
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

#[cfg(test)]
mod tests {
    use super::{parse, parse_floats, JVal};

    /// The compatibility matrix claims the provider wire refuses
    /// "unknown fields, duplicates, bad values" under an exact struct
    /// match. Two of those three are not what the parser does, and the
    /// difference is not cosmetic: a duplicate key is resolved *silently*
    /// to the last occurrence, and an unknown field is retained rather
    /// than rejected. The document promises refusals "never a silent
    /// hang, never a silent downgrade", so the behaviour is pinned here
    /// and the document corrected to match it, rather than the parser
    /// changed to match the document.
    ///
    /// Duplicates are not even deduplicated: both pairs survive in the
    /// value and only *lookup* collapses them. That is observable, and it
    /// is why reading the same key twice gives the same answer every
    /// time. A first-wins lookup would disagree with itself depending on
    /// order, which is the failure mode worth excluding.
    #[test]
    fn duplicate_keys_and_unknown_fields_are_retained_not_refused() {
        let json = |text: &str| parse(text.as_bytes()).expect("the document parses");
        let object = |text: &str| match json(text) {
            JVal::Obj(pairs) => pairs,
            other => panic!("expected an object, got {other:?}"),
        };

        // Duplicates survive as separate pairs...
        let pairs = object("{\"a\":1,\"a\":2}");
        assert_eq!(
            pairs.len(),
            2,
            "a duplicate key is not collapsed at parse time: {pairs:?}"
        );
        // ...and lookup resolves to the last one, deterministically.
        assert_eq!(
            json("{\"a\":1,\"a\":2}").get("a"),
            Some(&JVal::Int(2)),
            "the last occurrence wins"
        );
        assert_eq!(
            json("{\"a\":1,\"a\":2,\"a\":3}").get("a"),
            Some(&JVal::Int(3)),
            "and it is the last, not the first or the middle"
        );
        let repeated = json("{\"a\":1,\"a\":2}");
        assert_eq!(
            repeated.get("a"),
            repeated.get("a"),
            "a repeated lookup agrees with itself"
        );

        // The same holds inside a nested object, so a shape validator
        // reading a nested response body gets no duplicate detection.
        let nested = json("{\"o\":{\"k\":1,\"k\":2}}");
        let inner = nested.get("o").expect("the nested object is present");
        assert_eq!(
            inner.get("k"),
            Some(&JVal::Int(2)),
            "nested duplicates resolve the same way"
        );

        // Unknown fields are retained rather than refused.
        let unknown = object("{\"id\":\"x\",\"surprise\":1}");
        assert_eq!(
            unknown.len(),
            2,
            "an unknown field is kept, not rejected: {unknown:?}"
        );
        assert_eq!(
            json("{\"id\":\"x\",\"surprise\":1}").get("id"),
            Some(&JVal::Str("x".to_string())),
            "and the known field beside it still reads back"
        );

        // Bad values are the half that does fail, so the distinction is
        // real rather than the parser being uniformly permissive.
        assert!(parse(b"{\"a\":1.5}").is_err(), "a non-integer is refused");
        assert!(parse(b"{\"a\":").is_err(), "a truncated object is refused");
    }

    #[test]
    fn strict_path_still_rejects_decimals() {
        // Protocol paths keep integer-only behavior: a decimal
        // anywhere is a whole-document error, as before.
        assert!(parse(br#"{"n":1.25}"#).is_err());
        assert!(parse(br#"[1e3]"#).is_err());
        assert!(parse(br#"{"n":7}"#).is_ok());
    }

    #[test]
    fn floats_parse_decimals_exponents_and_integers() {
        assert_eq!(
            parse_floats(br#"{"n":1.25}"#).expect("parses").get("n"),
            Some(&JVal::Float(1.25))
        );
        assert_eq!(
            parse_floats(br#"[1e3]"#).expect("parses").nth(0),
            Some(&JVal::Float(1000.0))
        );
        assert_eq!(
            parse_floats(br#"[-2.5E-2]"#).expect("parses").nth(0),
            Some(&JVal::Float(-0.025))
        );
        // Integers still decode as integers on the floats path.
        assert_eq!(
            parse_floats(br#"{"n":7}"#).expect("parses").get("n"),
            Some(&JVal::Int(7))
        );
    }

    #[test]
    fn floats_reject_malformed_and_nonfinite() {
        for bad in [
            br"1.".as_slice(),
            br".5",
            br"1e",
            br"1e+",
            br"1e999",
            br"--1",
        ] {
            assert!(parse_floats(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn numeric_projection_covers_both_kinds() {
        assert_eq!(JVal::Float(1.25).as_f64(), Some(1.25));
        assert_eq!(JVal::Int(7).as_f64(), Some(7.0));
        assert_eq!(JVal::Str("x".to_string()).as_f64(), None);
        assert_eq!(JVal::Float(1.25).as_u64(), None);
    }
}
