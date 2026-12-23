use corelib::envelope::DecodeError;
use corelib::{
    decode_envelope, encode_envelope, BranchId, CoreError, ErrorCategory, EventEnvelope, EventKind,
    SchemaVersion, Sequence, SessionId,
};

fn event() -> EventEnvelope {
    EventEnvelope {
        session: SessionId::new("session").unwrap(),
        branch: BranchId::new("branch").unwrap(),
        sequence: Sequence::new(2).unwrap(),
        parent: Some(Sequence::FIRST),
        kind: EventKind::Message,
        call: None,
        plugin: None,
        schema: SchemaVersion::V0,
        payload: vec![0, 255],
    }
}

#[test]
fn branch_ancestry_round_trips_and_rejects_future_parent() {
    let e = event();
    let raw = encode_envelope(&e);
    assert_eq!(decode_envelope(raw.as_bytes()).unwrap(), e);
    for parent in ["0", "2", "3"] {
        let bad = raw.replace("\"parent\":1", &format!("\"parent\":{parent}"));
        assert!(decode_envelope(bad.as_bytes()).is_err());
    }
}

#[test]
fn bounded_decode_rejects_large_and_deep_inputs() {
    let large = vec![b' '; corelib::envelope::MAX_ENVELOPE_BYTES + 1];
    assert!(decode_envelope(&large).is_err());
    let nested = format!("{{\"extra\":{}0{}}}", "[".repeat(64), "]".repeat(64));
    assert!(decode_envelope(nested.as_bytes()).is_err());
}

#[test]
fn unknown_number_grammar_and_json_controls() {
    let raw = encode_envelope(&event());
    for value in ["1e9999", "-0.001E+2", "184467440737095516160"] {
        let extended = format!("{{\"extra\":{value},{}", &raw[1..]);
        assert_eq!(decode_envelope(extended.as_bytes()).unwrap(), event());
    }
    for value in ["01", "1e", "1.", "-", "\"raw\ncontrol\""] {
        let extended = format!("{{\"extra\":{value},{}", &raw[1..]);
        assert!(decode_envelope(extended.as_bytes()).is_err(), "{value}");
    }
}

#[test]
fn bad_base64_and_noncanonical_numeric_fields_are_rejected() {
    let raw = encode_envelope(&event());
    for encoded in ["AB==", "AAB=", "A===", "!!!!", "AA"] {
        let bad = raw.replace("AP8=", encoded);
        assert!(decode_envelope(bad.as_bytes()).is_err(), "{encoded}");
    }
    for bad in [
        raw.replace("\"sequence\":2", "\"sequence\":02"),
        raw.replace("0.1", "+0.1"),
        raw.replace("0.1", "0.01"),
        raw.replace("0.1", "0.2"),
    ] {
        assert!(decode_envelope(bad.as_bytes()).is_err());
    }
}

#[test]
fn payload_byte_values_and_padding_round_trip() {
    for n in 0..=256 {
        let mut e = event();
        e.payload = (0..n).map(|i| i as u8).collect();
        assert_eq!(decode_envelope(encode_envelope(&e).as_bytes()).unwrap(), e);
    }
}

#[test]
fn unicode_escapes_require_four_ascii_hex_digits() {
    let raw = encode_envelope(&event());
    for escape in [r"\u+061", r"\u-061", r"\u00g1", r"\u061", r"\u６１"] {
        let identity = raw.replace(
            "\"session\":\"session\"",
            &format!("\"session\":\"{escape}\""),
        );
        let metadata = format!("{{\"extra\":\"{escape}\",{}", &raw[1..]);
        for input in [identity, metadata] {
            assert!(
                decode_envelope(input.as_bytes()).is_err(),
                "accepted {escape}"
            );
        }
    }
    // Valid escapes normalize on decode, while ID syntax still requires ASCII.
    let identity = raw.replace("\"session\":\"session\"", r#""session":"\u0073ession""#);
    assert_eq!(decode_envelope(identity.as_bytes()).unwrap(), event());
    for escape in [r"\u0061", r"\u00e9", r"\u00E9", r"\u4e16"] {
        let metadata = format!("{{\"extra\":\"{escape}\",{}", &raw[1..]);
        assert_eq!(decode_envelope(metadata.as_bytes()).unwrap(), event());
    }
}

#[test]
fn error_validation_is_private_and_machine_readable() {
    for code in [
        "".to_owned(),
        "a".repeat(65),
        "UPPER".to_owned(),
        "a\nb".to_owned(),
    ] {
        assert_eq!(
            CoreError::new(ErrorCategory::StorageFailure, code, "detail"),
            Err(ErrorCategory::InvalidInput)
        );
    }
    let e = CoreError::new(ErrorCategory::StorageFailure, "io_failure", "disk full").unwrap();
    assert_eq!(e.category(), ErrorCategory::StorageFailure);
    assert_eq!(e.code(), "io_failure");
    assert_eq!(e.detail(), "disk full");
}

/// The compatibility matrix names a reader/record grid for the core
/// journal schema, and the `accepts` predicate is unit-tested against
/// it. The predicate is not the whole claim, though: a real record has
/// to survive `parse_schema`, canonical-form checking, and the decode
/// path before `accepts` is ever consulted — and every envelope fixture
/// in the suite encodes `SchemaVersion::V0`, so the V1 and `1.x` rows
/// had never been through the real decoder. A parser that dropped the
/// minor, or one that accepted a non-canonical version string, would
/// leave the unit matrix green and the wire behaviour wrong.
///
/// The grid below is the document's, driven end to end through
/// `encode_envelope` and `decode_envelope`. The two rows that matter
/// most are asymmetric and easy to generalise away: a V1 reader accepts
/// the previous V0 record, and a V0 record does **not** accept V1. A
/// "be liberal" rewrite — comparing majors with `>=` instead of
/// equality plus one exception — would admit the second and silently
/// claim compatibility that does not exist.
#[test]
fn the_core_schema_matrix_holds_through_the_real_decoder() {
    let at = |major: u16, minor: u16| {
        let mut envelope = event();
        envelope.schema = SchemaVersion { major, minor };
        let raw = encode_envelope(&envelope).into_bytes();
        let decoded = decode_envelope(&raw);
        (raw, decoded)
    };

    // Accepted, for the reader that actually exists. The shipped decoder
    // is a V1 reader and nothing else, so these are the only rows of the
    // matrix the wire can express: its own version, and the
    // previous-version exception it makes for V0. The `1.y` reader rows
    // belong to the `accepts` predicate, which is already unit-tested
    // against the grid; asserting them here would test a reader that
    // does not ship.
    for record in [SchemaVersion::V0, SchemaVersion::V1] {
        let (raw, decoded) = at(record.major, record.minor);
        let decoded = decoded.unwrap_or_else(|error| {
            panic!("the v1 reader must accept a {record} record: {error:?} (raw {raw:?})")
        });
        assert_eq!(
            decoded.schema, record,
            "and the accepted record keeps the version it was written with"
        );
    }

    // Refused, by name: these are the rows where a liberal rewrite
    // would do damage.
    for record in [
        SchemaVersion { major: 2, minor: 0 },
        SchemaVersion { major: 1, minor: 1 },
        SchemaVersion { major: 1, minor: 3 },
        SchemaVersion { major: 0, minor: 2 },
    ] {
        let (_, decoded) = at(record.major, record.minor);
        assert!(
            matches!(decoded, Err(DecodeError::IncompatibleSchema(ref seen)) if *seen == record),
            "a {record} record is refused by name, not partially decoded: {decoded:?}"
        );
    }

    // The asymmetry the shipped wire *can* express is that V0 is a
    // one-way door: the v1 reader takes a V0 record, and a V0 record is
    // what every existing fixture on disk contains. The opposite
    // direction — a V0 reader refusing V1 — has no shipped reader to
    // exercise, so it stays with the predicate's unit matrix rather than
    // being asserted against a reader that does not exist.

    // The version string is parsed and canonicalised before any of the
    // above: a non-canonical spelling must not slip through as a
    // different version.
    for spelling in ["1", "1.0.0", "01.0", "1.00", "v1.0", " 1.0"] {
        let raw = encode_envelope(&event()).into_bytes().to_vec();
        let text = String::from_utf8_lossy(&raw).into_owned();
        let patched = text.replace("\"0.1\"", &format!("\"{spelling}\""));
        assert_ne!(
            patched, text,
            "the fixture really carries a schema field to patch"
        );
        let outcome = decode_envelope(patched.as_bytes());
        assert!(
            outcome.is_err(),
            "a non-canonical schema spelling {spelling:?} is refused outright, \\
             not normalised into a version that happens to be acceptable"
        );
    }
}

/// The decoder contract is explicit about its record boundary: internal
/// and leading JSON whitespace is accepted, but "no trailing bytes
/// (including whitespace)" and "duplicate known members" are refused.
///
/// Nothing exercised either refusal. Every fixture in this file feeds the
/// encoder's own canonical bytes, or splices one member in front of them,
/// so each known member appears exactly once and the input ends exactly
/// at the closing brace. Both guards are single-line, both are
/// droppable, and a canonical-form test suite cannot see either go: a
/// reader that accepted a duplicate `sequence`, or one that stopped
/// insisting the object ended the input, would pass everything here.
///
/// The "known" in "duplicate known members" is the sharp part, so both
/// sides of it are measured: a repeated *unknown* member is skipped and
/// accepted, exactly as the contract says, and a repeated known one is
/// refused naming the field it repeated.
#[test]
fn duplicate_known_members_and_trailing_bytes_are_refused() {
    let text = encode_envelope(&event());

    // --- the record boundary: nothing may follow the object ---------
    for trailing in [" ", "\n", "\t", "{}", "x", "\u{0}"] {
        let mut input = text.clone().into_bytes();
        input.extend_from_slice(trailing.as_bytes());
        assert_eq!(
            decode_envelope(&input),
            Err(DecodeError::TrailingBytes),
            "trailing {trailing:?} after the object is refused"
        );
    }

    // --- leading and internal whitespace is accepted ----------------
    // The contract distinguishes the two, so a decoder that simply
    // demanded canonical bytes would fail here, and one that skipped all
    // whitespace would fail the cases above.
    let spaced = text
        .replace("{\"branch\"", "  {\t\"branch\"")
        .replace("\"branch\":\"branch\"", "\"branch\" :  \"branch\"");
    assert_eq!(
        decode_envelope(spaced.as_bytes()).unwrap(),
        event(),
        "leading and internal whitespace is accepted: only trailing is not"
    );

    // --- a duplicate *known* member is refused, naming the field ----
    for name in [
        "branch", "call", "kind", "parent", "payload", "plugin", "schema", "sequence", "session",
    ] {
        // Splice the member in a second time, carrying the value the
        // first occurrence used so the duplicate is well formed.
        let (key, value) = match name {
            "branch" => ("branch", "\"branch\""),
            "call" => ("call", "null"),
            "kind" => ("kind", "\"message\""),
            "parent" => ("parent", "1"),
            "payload" => ("payload", "\"AP8=\""),
            "plugin" => ("plugin", "null"),
            "schema" => ("schema", "\"0.1.0\""),
            "sequence" => ("sequence", "2"),
            _ => ("session", "\"session\""),
        };
        // The encoder omits an absent optional member, so for those the
        // first occurrence is the spliced one and a second copy is what
        // makes the pair.
        let needle = format!("\"{key}\":");
        let copies = if text.contains(&needle) { 1 } else { 2 };
        let spliced = format!("\"{key}\":{value},").repeat(copies);
        let input = text.replacen('{', &format!("{{{spliced}"), 1);
        match decode_envelope(input.as_bytes()) {
            Err(DecodeError::InvalidValue { field, .. }) => {
                assert_eq!(field, name, "the refusal names the member that repeated")
            }
            other => panic!("a duplicate {name} is refused: {other:?}"),
        }
    }

    // --- a duplicate *unknown* member is skipped, and accepted ------
    // The contract says "known", and the reader has no bit for an
    // unknown name, so it skips the value and carries on. That is the
    // other half of the same sentence, and the reason a blanket
    // "reject any repeated key" change would be a contract change
    // rather than a fix.
    let with_dupe = format!("{{\"extra\":1,\"extra\":2,{}", &text[1..]);
    assert_eq!(
        decode_envelope(with_dupe.as_bytes()).unwrap(),
        event(),
        "a repeated unknown member is skipped, not refused"
    );
}
