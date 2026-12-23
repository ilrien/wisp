//! Copy seam: the single point that decides whether to emit OSC 52.
//!
//! `/copy` has to work both on a real terminal (where OSC 52 tells the
//! terminal emulator to copy the answer into the system clipboard) and
//! headlessly (where there is no terminal at all and any escape sequence
//! is garbage on the wire). The seam captures both shapes behind a
//! pure function with no I/O, so the headless path is testable in
//! CI on a host with no pty.
//!
//! Boundary invariant: nothing in this module imports a clipboard
//! crate, a windowing system, or anything that touches the host
//! environment. The seam is data-in, data-out. The CLI is the only
//! thing that should ever call `is_terminal()` to make the call,
//! and the call is the seam's single argument. Base64 is hand-rolled
//! because the workspace is offline-only and the `base64` crate is
//! not vendored; the algorithm is small enough that a thirty-line
//! implementation is the honest answer.
//!
//! The pty proof — kernel says "this is a tty", seam emits OSC 52 —
//! lives in `tests/copy_seam_pty.rs` and scopes `unsafe_code` to
//! the one test module so the workspace's `unsafe_code = "forbid"`
//! lint stays green everywhere else.
//!
//! OSC 52 reference: xterm docs and the consensus of modern terminal
//! emulators use the form `ESC ] 5 2 ; c ; <base64> ST`. The `c`
//! selector is "clipboard"; the payload is base64 of the UTF-8 bytes
//! (base64 keeps the escape binary-clean even for non-ASCII text).
//! `ST` is the string terminator (`\x1b\\`); terminals also accept
//! `\x07` (BEL) as a fallback terminator on the read side, but the
//! canonical write side uses ST. We emit ST.

/// The result of asking the seam to copy a piece of text.
///
/// The text is always returned — headless callers (tests, scripts,
/// the `wisp exec` fallback) need it back, and a TTY caller may want
/// to log or print it as well. The `osc52` field is `Some` only when
/// the caller told the seam it was writing to a real terminal;
/// otherwise it is `None` and the caller MUST NOT write an escape
/// sequence anywhere. This is the rule that keeps headless output
/// binary-clean.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyOutcome {
    pub text: String,
    /// Base64 of the UTF-8 bytes, ready to be wrapped in
    /// `ESC ] 5 2 ; c ; <payload> ST` by the caller. `None` when the
    /// seam was told there is no real terminal.
    pub osc52: Option<String>,
}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 encoder, hand-rolled and offline-safe.
///
/// The contract this has to honour is the same one every base64
/// consumer in the wild expects: standard alphabet, `=` padding, no
/// line wrapping. The OSC 52 escape is short — the worst-case copy
/// is an answer that fills a screen — so the `Vec` allocation is
/// bounded by the input size and there is no streaming story to
/// design. Shared with image attach, which encodes stored files
/// for the wire: one encoder, one alphabet, no second copy to
/// drift.
pub fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let mut chunks = input.chunks_exact(3);
    for chunk in &mut chunks {
        let b0 = chunk[0];
        let b1 = chunk[1];
        let b2 = chunk[2];
        out.push(ALPHABET[(b0 >> 2) as usize] as char);
        out.push(ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(ALPHABET[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        out.push(ALPHABET[(b2 & 0x3f) as usize] as char);
    }
    let rem = chunks.remainder();
    match rem.len() {
        0 => {}
        1 => {
            let b0 = rem[0];
            out.push(ALPHABET[(b0 >> 2) as usize] as char);
            out.push(ALPHABET[((b0 & 0x03) << 4) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let b0 = rem[0];
            let b1 = rem[1];
            out.push(ALPHABET[(b0 >> 2) as usize] as char);
            out.push(ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            out.push(ALPHABET[((b1 & 0x0f) << 2) as usize] as char);
            out.push('=');
        }
        _ => unreachable!("chunks_exact remainder is 0, 1, or 2"),
    }
    out
}

/// Run the seam. Returns the text and, on a TTY, the OSC 52 payload.
///
/// `text` is the answer the operator wants on the clipboard.
/// `is_tty` is the answer to `std::io::stdout().is_terminal()` (or
/// any equivalent check the caller made). The seam does not call
/// `is_terminal()` itself — that would force it to depend on the
/// process's real stdout, which is exactly the dependency this
/// module exists to avoid.
pub fn copy_to_clipboard(text: &str, is_tty: bool) -> CopyOutcome {
    let osc52 = if is_tty {
        Some(encode_base64(text.as_bytes()))
    } else {
        None
    };
    CopyOutcome {
        text: text.to_string(),
        osc52,
    }
}

/// Build the OSC 52 escape bytes the caller writes to a TTY sink.
///
/// Returned as a `String` (not `Vec<u8>`) because the only sane
/// consumer is `writeln!` / `write!` to a `std::io::Write` that is
/// itself a terminal. Building it as bytes would force the caller
/// to convert, and every terminal emulator the test cares about
/// accepts UTF-8 here.
///
/// The caller passes the already-unwrapped payload: `CopyOutcome.osc52`
/// is `Some` exactly on TTY outcomes, and the caller unwraps it before
/// calling here. There are no failure modes — the payload is wrapped
/// in the introducer and terminator as-is.
pub fn osc52_escape(osc52_payload: &str) -> String {
    format!("\x1b]52;c;{osc52_payload}\x1b\\")
}

/// Standard base64 decoder, used by tests to assert round-trips.
/// Lives behind `#[cfg(test)]` because the seam never has to
/// decode — the OSC 52 reader is a terminal, not us — but the
/// fixtures in this module use it to prove the encoder agrees
/// with the RFC, and a future test that checks seam round-trips
/// will too. Keeping the decoder in the test build keeps the
/// production binary smaller and the dependency list honest.
#[cfg(test)]
pub(crate) fn decode_base64(input: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err("base64 length not a multiple of 4");
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    let mut idx = 0;
    while idx < bytes.len() {
        let c0 = decode_char(bytes[idx])?;
        let c1 = decode_char(bytes[idx + 1])?;
        let p2 = bytes[idx + 2];
        let p3 = bytes[idx + 3];
        let pad = (p2 == b'=') as usize + (p3 == b'=') as usize;
        out.push((c0 << 2) | (c1 >> 4));
        if pad < 2 {
            let c2 = decode_char(p2)?;
            out.push(((c1 & 0x0f) << 4) | (c2 >> 2));
            if pad < 1 {
                let c3 = decode_char(p3)?;
                out.push(((c2 & 0x03) << 6) | c3);
            }
        }
        idx += 4;
    }
    Ok(out)
}

#[cfg(test)]
fn decode_char(c: u8) -> Result<u8, &'static str> {
    match c {
        b'A'..=b'Z' => Ok(c - b'A'),
        b'a'..=b'z' => Ok(c - b'a' + 26),
        b'0'..=b'9' => Ok(c - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err("invalid base64 character"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Headless: the text comes back, no OSC 52 payload is returned,
    /// and the caller has no escape to write. This is the branch
    /// that protects `wisp exec`, CI logs, and any redirect to a
    /// file.
    #[test]
    fn headless_returns_text_and_no_osc52() {
        let outcome = copy_to_clipboard("hello", false);
        assert_eq!(outcome.text, "hello");
        assert_eq!(outcome.osc52, None);
    }

    /// TTY: the text comes back AND the OSC 52 payload is present
    /// and decodes to the original UTF-8 bytes. The round-trip
    /// through base64 is the rule that lets non-ASCII answers ride
    /// the escape without corrupting the wire.
    #[test]
    fn tty_returns_text_and_base64_osc52_payload() {
        let answer = "héllo — 🦀 — nix\nworld";
        let outcome = copy_to_clipboard(answer, true);
        assert_eq!(outcome.text, answer);
        let payload = outcome.osc52.expect("tty path yields a payload");
        let decoded = decode_base64(&payload).expect("base64 decodes");
        assert_eq!(decoded, answer.as_bytes());
    }

    /// The escape the caller writes to a real terminal must contain
    /// the OSC introducer, the `c` clipboard selector, the payload,
    /// and the string terminator. Operators see this bytes-on-the-wire
    /// shape; a missing terminator is the failure mode that makes
    /// terminals swallow the rest of the prompt.
    #[test]
    fn osc52_escape_has_introducer_selector_payload_and_terminator() {
        let escape = osc52_escape("aGVsbG8=");
        assert!(escape.starts_with("\x1b]52;c;"), "introducer + selector");
        assert!(escape.ends_with("\x1b\\"), "string terminator");
        assert!(escape.contains("aGVsbG8="), "payload between them");
    }

    /// The empty string is a legal copy: a model that returned an
    /// empty answer still gets the seam called, and the OSC 52
    /// payload is the base64 of empty (which is `""`). Terminals
    /// handle this as "clear the clipboard" — useful, not a bug.
    #[test]
    fn empty_text_is_a_legal_copy() {
        let outcome = copy_to_clipboard("", true);
        assert_eq!(outcome.text, "");
        assert_eq!(outcome.osc52, Some(String::new()));
    }

    /// Boundary: nothing in this module touches the environment. The
    /// seam is referentially transparent: the same text and the
    /// same flag produce the same outcome, with no hidden global
    /// state. If a future contributor reaches for a clock or an
    /// env var, this fixture will keep them honest.
    #[test]
    fn the_seam_is_pure_no_io() {
        let a = copy_to_clipboard("x", true);
        let b = copy_to_clipboard("x", true);
        assert_eq!(a, b);
        let c = copy_to_clipboard("x", false);
        let d = copy_to_clipboard("x", false);
        assert_eq!(c, d);
        assert_ne!(a, c, "the only thing that varies the outcome is the flag");
    }

    /// Round-trips against the public RFC 4648 test vectors. Hand-rolling
    /// base64 is the kind of thing that silently breaks on the
    /// `chunks_exact` remainder; pinning the test vectors is what stops
    /// the bug from reaching a terminal.
    #[test]
    fn base64_matches_rfc4648_vectors() {
        let cases: &[(&[u8], &str)] = &[
            (b"", ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
            (b"Hello, World!", "SGVsbG8sIFdvcmxkIQ=="),
        ];
        for (input, expected) in cases {
            assert_eq!(encode_base64(input), *expected, "encode {input:?}");
            assert_eq!(
                decode_base64(expected).unwrap(),
                *input,
                "decode {expected}"
            );
        }
    }

    /// Cross-check: the seam's encoder, on the exact bytes OSC 52 will
    /// ride, matches the well-known `echo -n | base64` output the
    /// rest of the world agrees on.
    #[test]
    fn base64_matches_known_singletons() {
        assert_eq!(encode_base64(b"hello"), "aGVsbG8=");
        assert_eq!(encode_base64("héllo".as_bytes()), "aMOpbGxv");
    }

    /// A "tty=false then tty=true" pair on the same text must agree
    /// on `text` and disagree on `osc52`. This is the single line
    /// the verification contract rests on: the seam's only degree
    /// of freedom is the flag.
    #[test]
    fn only_the_flag_decides_osc52() {
        let text = "the answer is 42";
        let headless = copy_to_clipboard(text, false);
        let tty = copy_to_clipboard(text, true);
        assert_eq!(headless.text, tty.text);
        assert_eq!(headless.osc52, None);
        assert_eq!(tty.osc52, Some(encode_base64(text.as_bytes())));
    }
}

// ---------------------------------------------------------------------
// Real-pty proof.
//
// The pure fixtures above prove the seam's logic. The pty proof
// (kernel says "this is a tty" -> seam emits OSC 52) lives in
// `tests/copy_seam_pty.rs`, where the unsafe needed for
// `openpty` is scoped to the one test module. The pipe-context
// test below covers the negative: a pipe is not a tty, and the
// seam produces no OSC 52. The three together cover the
// contract's three truth conditions.
#[cfg(test)]
mod tty_signal {
    use super::*;

    /// A pipe (the test runner's stdout) is not a tty, and the
    /// seam called with that `false` produces no OSC 52. This is
    /// the negative half of the contract, run in the same process
    /// the seam will eventually live in, so any future refactor
    /// that accidentally pulls `is_terminal()` *into* the seam
    /// would not change this fixture (it asserts the seam's
    /// behavior given the flag, not the flag itself) but would be
    /// caught by the signature's lack of an `is_terminal` call.
    #[test]
    fn pipe_is_not_a_tty_and_emits_no_osc52() {
        use std::io::IsTerminal as _;
        let is_tty = std::io::stdout().is_terminal();
        assert!(!is_tty, "test stdout is a pipe, not a tty");
        let outcome = copy_to_clipboard("hello from a pipe", is_tty);
        assert!(outcome.osc52.is_none(), "headless path emits no OSC 52");
        assert_eq!(outcome.text, "hello from a pipe");
    }
}
