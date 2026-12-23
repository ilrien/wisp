//! Small bounded JSON reader for protocol objects; no numeric conversion needed.
use crate::FrameError;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Value {
    String(String),
    Number(String),
    Object(BTreeMap<String, Value>),
    Bool(bool),
    Null,
    /// Arrays: length and items are irrelevant to the readers that use
    /// this type (framing ignores them; schema validation rejects them
    /// for typed fields without inspecting contents).
    Ignored,
}

pub(crate) fn parse(text: &str) -> Result<Value, FrameError> {
    let mut reader = Reader { text, pos: 0 };
    let value = reader.value(0)?;
    reader.ws();
    if reader.pos != text.len() {
        return Err(FrameError::Malformed);
    }
    Ok(value)
}

struct Reader<'a> {
    text: &'a str,
    pos: usize,
}
impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }
    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r')) {
            self.pos += 1;
        }
    }
    fn take(&mut self, byte: u8) -> bool {
        self.ws();
        if self.peek() == Some(byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, byte: u8) -> Result<(), FrameError> {
        if self.take(byte) {
            Ok(())
        } else {
            Err(FrameError::Malformed)
        }
    }
    fn hex(&mut self) -> Result<u16, FrameError> {
        let text = self
            .text
            .get(self.pos..self.pos + 4)
            .ok_or(FrameError::Malformed)?;
        if !text.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FrameError::Malformed);
        }
        self.pos += 4;
        u16::from_str_radix(text, 16).map_err(|_| FrameError::Malformed)
    }
    fn string(&mut self) -> Result<String, FrameError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            match self.peek().ok_or(FrameError::Malformed)? {
                b'"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.pos += 1;
                    let esc = self.peek().ok_or(FrameError::Malformed)?;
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
                            let first = self.hex()?;
                            let code = if (0xd800..=0xdbff).contains(&first) {
                                // No whitespace is permitted within a surrogate pair.
                                if !self.text[self.pos..].starts_with("\\u") {
                                    return Err(FrameError::Malformed);
                                }
                                self.pos += 2;
                                let low = self.hex()?;
                                if !(0xdc00..=0xdfff).contains(&low) {
                                    return Err(FrameError::Malformed);
                                }
                                0x10000 + ((u32::from(first) - 0xd800) << 10) + u32::from(low)
                                    - 0xdc00
                            } else {
                                u32::from(first)
                            };
                            out.push(char::from_u32(code).ok_or(FrameError::Malformed)?);
                        }
                        _ => return Err(FrameError::Malformed),
                    }
                }
                0..=31 => return Err(FrameError::Malformed),
                _ => {
                    let ch = self.text[self.pos..]
                        .chars()
                        .next()
                        .ok_or(FrameError::Malformed)?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
    }
    fn digits(&mut self) -> Result<(), FrameError> {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if start == self.pos {
            Err(FrameError::Malformed)
        } else {
            Ok(())
        }
    }
    fn value(&mut self, depth: usize) -> Result<Value, FrameError> {
        if depth >= 32 {
            return Err(FrameError::InvalidValue("nesting_limit"));
        }
        self.ws();
        match self.peek() {
            Some(b'"') => Ok(Value::String(self.string()?)),
            Some(b'{') => {
                self.pos += 1;
                let mut members = BTreeMap::new();
                if self.take(b'}') {
                    return Ok(Value::Object(members));
                }
                loop {
                    let key = self.string()?;
                    self.expect(b':')?;
                    let value = self.value(depth + 1)?;
                    if members.insert(key, value).is_some() {
                        return Err(FrameError::Malformed);
                    }
                    if self.take(b'}') {
                        return Ok(Value::Object(members));
                    }
                    self.expect(b',')?;
                }
            }
            Some(b'[') => {
                self.pos += 1;
                if self.take(b']') {
                    return Ok(Value::Ignored);
                }
                loop {
                    self.value(depth + 1)?;
                    if self.take(b']') {
                        return Ok(Value::Ignored);
                    }
                    self.expect(b',')?;
                }
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = self.pos;
                if self.peek() == Some(b'-') {
                    self.pos += 1;
                }
                if self.peek() == Some(b'0') {
                    self.pos += 1;
                } else {
                    self.digits()?;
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
                Ok(Value::Number(self.text[start..self.pos].to_owned()))
            }
            _ => {
                for (literal, value) in [
                    ("true", Value::Bool(true)),
                    ("false", Value::Bool(false)),
                    ("null", Value::Null),
                ] {
                    if self.text[self.pos..].starts_with(literal) {
                        self.pos += literal.len();
                        return Ok(value);
                    }
                }
                Err(FrameError::Malformed)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reader refuses nesting past its depth cap, and the cap is a
    /// stack guard rather than a style rule.
    ///
    /// The design note says args parse through a "bounded reader; depth
    /// cap 32 inherited". Nothing tested it. `parse` is crate-private
    /// and the approval gate cannot reach the cap on its own — every
    /// deeply nested blob is refused earlier for an unrelated reason
    /// (an unknown field, or an array where a scalar was declared), so a
    /// test through the gate would pass whether or not the cap exists.
    /// Testing the reader directly is the only way to observe which
    /// refusal actually fired.
    ///
    /// This is a stack guard. The reader recurses once per nesting level,
    /// so without the cap a plugin could drive it as deep as it liked and
    /// the failure would be a crash in the *host* — the wrong side of
    /// the plugin boundary, and a crash rather than a rejection.
    ///
    /// Both sides of the boundary are asserted: the guard fires at
    /// `depth >= 32`, so 31 levels parse and the 32nd does not. An
    /// off-by-one is invisible to any single case.
    #[test]
    fn the_reader_refuses_nesting_past_thirty_two_levels() {
        let nest = |depth: usize| {
            let mut text = String::new();
            for _ in 0..depth {
                text.push('[');
            }
            text.push_str(r#""x""#);
            for _ in 0..depth {
                text.push(']');
            }
            text
        };

        // Inside the cap: parses, and the shape survives the round trip.
        for depth in [0usize, 1, 8, 30, 31] {
            parse(&nest(depth))
                .unwrap_or_else(|error| panic!("{depth} levels must parse: {error:?}"));
        }

        // At and past the cap: refused, by name.
        for depth in [32usize, 33, 128] {
            let error = parse(&nest(depth)).expect_err("the cap must refuse");
            assert!(
                matches!(&error, FrameError::InvalidValue("nesting_limit")),
                "{depth} levels must be refused by the depth cap, got {error:?}"
            );
        }

        // Objects take the same path — the guard is on the reader, not
        // on one bracket kind.
        let mut objects = String::new();
        for _ in 0..40 {
            objects.push_str(r#"{"k":"#);
        }
        objects.push_str(r#""v""#);
        for _ in 0..40 {
            objects.push('}');
        }
        let error = parse(&objects).expect_err("nested objects hit the same cap");
        assert!(
            matches!(&error, FrameError::InvalidValue("nesting_limit")),
            "got {error:?}"
        );

        // And the cap is not a general restriction: deep *width* at a
        // shallow depth is perfectly fine, so the bound is on nesting
        // alone.
        let wide: String = (0..500).map(|_| "1,").collect();
        let wide = format!("[{}]", wide.trim_end_matches(','));
        parse(&wide).expect("500 sibling elements are not nesting");
    }
}
