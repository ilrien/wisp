//! Hermetic protocol-loop tests for `pluginsdk`.
//!
//! Every case drives [`run_on`] over in-memory pipes: no stdin,
//! no stdout, no subprocess, no network.

use pluginsdk::{
    decode64, encode64, run_on, Action, Call, Handler, Plugin, CANCELLED_CODE, UNKNOWN_METHOD_CODE,
};
use std::io::Write;

struct Echo {
    notified: Vec<String>,
}

impl Echo {
    fn new() -> Self {
        Echo {
            notified: Vec::new(),
        }
    }
}

impl<W: Write> Handler<W> for Echo {
    fn on_call(&mut self, _plug: &mut Plugin<W>, call: &Call) -> Action {
        match call.method.as_str() {
            "tool/echo" => match call.data() {
                Some(raw) => Action::Reply(raw),
                None => Action::Abort(64),
            },
            _ => Action::Error(UNKNOWN_METHOD_CODE, "unknown_method".to_string()),
        }
    }

    fn on_notify(&mut self, _plug: &mut Plugin<W>, method: &str) {
        self.notified.push(method.to_string());
    }
}

fn drive(input: &str) -> (i32, String, Echo) {
    let mut handler = Echo::new();
    let mut out = Vec::new();
    let code = run_on(input.as_bytes(), &mut out, &mut handler);
    (
        code,
        String::from_utf8(out).expect("frames are UTF-8"),
        handler,
    )
}

const HANDSHAKE: &str =
    "{\"id\":\"h1\",\"jsonrpc\":\"2.0\",\"method\":\"eve/handshake\",\"params\":{\"protocol\":\"0.1.0\"}}\n";
const HANDSHAKE_REPLY: &str =
    "{\"id\":\"h1\",\"jsonrpc\":\"2.0\",\"result\":{\"protocol\":\"0.1.0\"}}\n";

#[test]
fn handshake_then_echo_round_trip() {
    let call = "{\"id\":\"c1\",\"jsonrpc\":\"2.0\",\"method\":\"tool/echo\",\"params\":{\"data\":\"aGk=\"}}\n";
    let (code, out, _) = drive(&format!("{HANDSHAKE}{call}"));
    assert_eq!(code, 0);
    assert_eq!(
        out,
        format!("{HANDSHAKE_REPLY}{{\"id\":\"c1\",\"jsonrpc\":\"2.0\",\"result\":{{\"data\":\"aGk=\"}}}}\n")
    );
}

#[test]
fn unknown_method_answers_correlated_error() {
    let call =
        "{\"id\":\"c9\",\"jsonrpc\":\"2.0\",\"method\":\"tool/nope\",\"params\":{\"data\":\"\"}}\n";
    let (code, out, _) = drive(&format!("{HANDSHAKE}{call}"));
    assert_eq!(code, 0);
    assert_eq!(
        out,
        format!(
            "{HANDSHAKE_REPLY}{{\"error\":{{\"code\":-32601,\"message\":\"unknown_method\"}},\"id\":\"c9\",\"jsonrpc\":\"2.0\"}}\n"
        )
    );
}

#[test]
fn notify_without_id_calls_on_notify_and_replies_nothing() {
    let note = "{\"jsonrpc\":\"2.0\",\"method\":\"eve/cancel\",\"params\":{\"data\":\"\"}}\n";
    let (code, out, handler) = drive(&format!("{HANDSHAKE}{note}"));
    assert_eq!(code, 0);
    assert_eq!(out, HANDSHAKE_REPLY);
    assert_eq!(handler.notified, vec!["eve/cancel".to_string()]);
}

#[test]
fn strict_parser_rejects_duplicate_nested_and_trailing_shapes() {
    let cases = [
        "{\"jsonrpc\":\"2.0\",\"jsonrpc\":\"2.0\",\"method\":\"eve/cancel\",\"params\":{\"data\":\"\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"eve/cancel\",\"params\":{\"data\":\"\"},\"x\":{\"method\":\"a\",\"method\":\"b\"}}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"eve/cancel\",\"params\":{\"data\":\"\"}} {\"x\":1}\n",
        "{\"jsonrpc\":\"2.0\",\"method\":\"eve/cancel\",\"params\":{\"data\":\"\"},\"result\":{}}\n",
    ];
    for input in cases {
        let (code, out, _) = drive(&format!("{HANDSHAKE}{input}"));
        assert_eq!(code, 64, "malformed shape must fail: {input}");
        assert_eq!(out, HANDSHAKE_REPLY);
    }
}

#[test]
fn malformed_line_aborts_64_with_no_output() {
    let (code, out, _) = drive(&format!("{HANDSHAKE}not json\n"));
    assert_eq!(code, 64);
    assert_eq!(out, HANDSHAKE_REPLY);
}

#[test]
fn second_handshake_aborts() {
    let (code, _, _) = drive(&format!("{HANDSHAKE}{HANDSHAKE}"));
    assert_eq!(code, 64);
}

#[test]
fn call_before_handshake_aborts() {
    let call =
        "{\"id\":\"c1\",\"jsonrpc\":\"2.0\",\"method\":\"tool/echo\",\"params\":{\"data\":\"\"}}\n";
    let (code, out, _) = drive(call);
    assert_eq!(code, 64);
    assert!(out.is_empty());
}

/// A host that offers the v1 label is accepted: the wire accepts
/// both labels and says they mean the same framing. The SDK accepted
/// only the v0 label, so a host offering v1 killed every SDK-based
/// plugin at startup with exit 64 — a silent plugin death instead of
/// a named version mismatch.
#[test]
fn the_v1_protocol_label_is_accepted() {
    let handshake_v1 =
        "{\"id\":\"h1\",\"jsonrpc\":\"2.0\",\"method\":\"eve/handshake\",\"params\":{\"protocol\":\"1.0.0\"}}\n";
    let call = "{\"id\":\"c1\",\"jsonrpc\":\"2.0\",\"method\":\"tool/echo\",\"params\":{\"data\":\"aGk=\"}}\n";
    let (code, out, _) = drive(&format!("{handshake_v1}{call}"));
    assert_eq!(code, 0, "the v1 label is a supported label");
    assert_eq!(
        out,
        format!("{HANDSHAKE_REPLY}{{\"id\":\"c1\",\"jsonrpc\":\"2.0\",\"result\":{{\"data\":\"aGk=\"}}}}\n")
    );
}

#[test]
fn wrong_protocol_version_aborts() {
    let bad =
        "{\"id\":\"h1\",\"jsonrpc\":\"2.0\",\"method\":\"eve/handshake\",\"params\":{\"protocol\":\"9.9.9\"}}\n";
    let (code, out, _) = drive(bad);
    assert_eq!(code, 64);
    assert!(out.is_empty());
}

#[test]
fn empty_input_exits_zero_silently() {
    let (code, out, _) = drive("");
    assert_eq!(code, 0);
    assert!(out.is_empty());
}

#[test]
fn unterminated_final_line_aborts() {
    let (code, _, _) = drive("{\"id\":\"h1\"");
    assert_eq!(code, 64);
}

#[test]
fn oversize_line_aborts() {
    let big = format!("{}\n", "x".repeat(pluginsdk::MAX_LINE + 1));
    let (code, _, _) = drive(&big);
    assert_eq!(code, 64);
}

#[test]
fn base64_round_trip_and_strict_rejection() {
    assert_eq!(encode64(b""), "");
    assert_eq!(encode64(b"hi"), "aGk=");
    assert_eq!(decode64(b"aGk="), Some(b"hi".to_vec()));
    assert_eq!(decode64(b""), Some(Vec::new()));
    // Bad padding bits are non-canonical and must fail.
    assert_eq!(decode64(b"ab=="), None);
    assert_eq!(decode64(b"===="), None);
    assert_eq!(decode64(b"abc"), None);
    // Error-code constants match the protocol profile.
    assert_eq!(UNKNOWN_METHOD_CODE, -32601);
    assert_eq!(CANCELLED_CODE, -32000);
}

/// A handler that answers every call with a fixed error, so the
/// tests below can drive [`Plugin::reply_error`] with arbitrary
/// `code` and `message` inputs and read back the produced frame.
struct FixedError {
    code: i64,
    message: String,
}

impl FixedError {
    fn new(code: i64, message: &str) -> Self {
        FixedError {
            code,
            message: message.to_string(),
        }
    }
}

impl<W: Write> Handler<W> for FixedError {
    fn on_call(&mut self, _plug: &mut Plugin<W>, _call: &Call) -> Action {
        Action::Error(self.code, self.message.clone())
    }
    fn on_notify(&mut self, _plug: &mut Plugin<W>, _method: &str) {}
}

fn drive_error(input: &str, code: i64, message: &str) -> (i32, String) {
    let mut handler = FixedError::new(code, message);
    let mut out = Vec::new();
    let code = run_on(input.as_bytes(), &mut out, &mut handler);
    (code, String::from_utf8(out).expect("frames are UTF-8"))
}

/// Drive a `reply_error` and parse the produced frame through the
/// consuming codec. The round-trip is the contract: a frame the
/// SDK emits must be a frame the host accepts. If the codec
/// returns `InvalidValue` or `Malformed`, the SDK has emitted
/// something the host will refuse, and the connection is
/// poisoned.
fn drive_error_and_decode(code: i64, message: &str) -> pluginapi::framing::Frame {
    let call =
        "{\"id\":\"c1\",\"jsonrpc\":\"2.0\",\"method\":\"tool/echo\",\"params\":{\"data\":\"aGk=\"}}\n";
    let (exit, out) = drive_error(&format!("{HANDSHAKE}{call}"), code, message);
    assert_eq!(
        exit, 0,
        "the loop must stay alive after a reply_error: {out}"
    );
    let frame_line = out
        .lines()
        .nth(1)
        .expect("reply_error produces a second line after the handshake reply");
    // The consuming codec expects a trailing LF, which `lines()`
    // stripped. Re-attach it so `decode_frame` accepts the input.
    let frame_line = format!("{frame_line}\n");
    let frame = match pluginapi::framing::decode_frame(frame_line.as_bytes()) {
        Ok(f) => f,
        Err(e) => panic!("decode failed: {:?} for frame: {:?}", e, frame_line),
    };
    frame
}

/// A message containing the JSON string delimiter `"` is
/// sanitized to `?` so the produced frame stays well-formed JSON
/// the consuming codec can parse. Without sanitization, the
/// `"` would close the message string and the rest of the
/// message would be parsed as JSON, which the codec rejects as
/// `Malformed` and the connection is poisoned.
#[test]
fn reply_error_sanitizes_double_quote_in_message() {
    let frame = drive_error_and_decode(-32601, "bad \"path\" here");
    let pluginapi::framing::Payload::Result { outcome, .. } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.message, "bad ?path? here");
    assert_eq!(err.code, -32601);
}

/// A message containing the JSON escape character `\` is
/// sanitized to `?` for the same reason as the `"` case.
#[test]
fn reply_error_sanitizes_backslash_in_message() {
    let frame = drive_error_and_decode(-32601, "bad \\path");
    let pluginapi::framing::Payload::Result { outcome, .. } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.message, "bad ?path");
}

/// A message containing bytes above 0x7e (non-ASCII) is
/// sanitized to `?` so the produced frame stays printable
/// ASCII, which is what the consuming codec's
/// `token(..., 1024)` check requires.
#[test]
fn reply_error_sanitizes_non_ascii_bytes_in_message() {
    let mut msg = String::from("bad ");
    msg.push('\u{ff}');
    msg.push('\u{80}');
    msg.push_str(" path");
    let frame = drive_error_and_decode(-32601, &msg);
    let pluginapi::framing::Payload::Result { outcome, .. } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.message, "bad ???? path");
}

/// A message containing control characters (newline, tab, etc.)
/// is sanitized to `?` so the produced frame stays printable
/// ASCII.
#[test]
fn reply_error_sanitizes_control_bytes_in_message() {
    let frame = drive_error_and_decode(-32601, "line1\nline2\tend");
    let pluginapi::framing::Payload::Result { outcome, .. } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.message, "line1?line2?end");
}

/// A message longer than 1024 bytes is truncated to 1024 bytes
/// so the produced frame passes the consuming codec's
/// `token(..., 1024)` length check.
#[test]
fn reply_error_truncates_message_to_1024_bytes() {
    let big = "a".repeat(2048);
    let frame = drive_error_and_decode(-32601, &big);
    let pluginapi::framing::Payload::Result { outcome, .. } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.message.len(), 1024);
    assert!(err.message.chars().all(|c| c == 'a'));
}

/// An empty message is replaced with `"error"` so the
/// consuming codec's `!s.is_empty()` check (framing.rs:95)
/// still passes.
#[test]
fn reply_error_replaces_empty_message_with_error() {
    let frame = drive_error_and_decode(-32601, "");
    let pluginapi::framing::Payload::Result { outcome, .. } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.message, "error");
}

/// A code outside the `i32` range is clamped to the closest
/// representable value so the produced frame passes the
/// consuming codec's `parse::<i32>()` check. A code of
/// `i64::MAX` becomes `i32::MAX`; a code of `i64::MIN`
/// becomes `i32::MIN`. The clamp is saturating, not wrapping.
#[test]
fn reply_error_clamps_code_to_i32_range() {
    let frame = drive_error_and_decode(i64::MAX, "overflow");
    let pluginapi::framing::Payload::Result { outcome, .. } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.code, i32::MAX);
    let frame = drive_error_and_decode(i64::MIN, "underflow");
    let pluginapi::framing::Payload::Result { outcome, .. } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.code, i32::MIN);
}

/// A code inside the `i32` range is passed through unchanged.
#[test]
fn reply_error_passes_through_i32_range_code() {
    let frame = drive_error_and_decode(-32601, "ordinary");
    let pluginapi::framing::Payload::Result { outcome, .. } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.code, -32601);
}

/// The combined round-trip: a message that is a realistic
/// plugin-supplied error (a path with a `"` and a backslash)
/// produces a frame the host accepts, the child stays alive,
/// and the error reaches the caller. Without the fix, this
/// would poison the connection.
#[test]
fn reply_error_combined_round_trip_with_realistic_path() {
    let frame = drive_error_and_decode(-32603, r#"open "/etc/hosts\n" failed: bad path"#);
    let pluginapi::framing::Payload::Result { id, outcome } = &frame.payload else {
        panic!("expected a Result payload, got {:?}", frame.payload);
    };
    assert_eq!(id, "c1");
    let err = outcome.as_ref().expect_err("the answer is an error");
    assert_eq!(err.code, -32603);
    // The `"` and `\` are sanitized to `?`, and the literal
    // `\n` (two characters) becomes `??` (two `?`s).
    assert_eq!(err.message, r#"open ?/etc/hosts?n? failed: bad path"#);
    // The `"` characters are sanitized to `?` (twice), and the
    // literal `\n` (backslash + n) has the `\` sanitized to `?`
    // while the `n` passes the token check and is kept.
}
