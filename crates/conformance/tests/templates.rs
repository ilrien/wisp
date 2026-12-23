//! The frozen protocol label, bound across every carrier of it.
//!
//! `plugin-abi-stability-v0.md` freezes protocol v0 and says the starter
//! templates "always target the frozen ABI through their SDKs", with the
//! Rust template held byte-identical to the SDK crate by
//! `pluginsdk`'s own `tests/sync.rs`.
//!
//! That leaves the label itself unguarded. It lives in four places —
//! `PROTOCOL_V0` in `pluginapi`, the SDK crate's own `PROTOCOL`
//! literal (it is dependency-free, so it cannot import the API's), and the
//! Python and TypeScript templates' literals — and only the Rust pair is
//! tied together. The other two templates are exercised by their own
//! `test.sh` scripts, which `verify.sh`, `test-gates.sh`, and CI never
//! run, so a template edited to a different protocol label — or one that
//! declares the right label and then never compares an inbound
//! handshake against it — leaves `cargo test --workspace` completely
//! green. That is precisely the drift the freeze exists to prevent, in
//! the place the freeze names.
//!
//! This gate is hermetic: it reads the carriers and compares them, with no
//! interpreter required, so it runs in every gate rather than only where
//! Python or Node happen to be installed.
//!
//! It binds both frozen scalars the policy names: the protocol label and
//! the 1 MiB frame cap. The cap is the worse of the two to drift — a
//! template with a stale `MAX_LINE` refuses frames the host considers
//! legal, and one with a raised one would read a frame the host never
//! writes, so "the cap is fixed" would hold only for the Rust template.
use pluginapi::{MAX_FRAME_BYTES, PROTOCOL_V0};
use std::path::{Path, PathBuf};

/// Every carrier of the frame cap, with the declaration that binds it.
const CAP_CARRIERS: [(&str, &str); 3] = [
    (
        "templates/plugin-rust/src/sdk.rs",
        "pub const MAX_LINE: usize =",
    ),
    ("templates/plugin-python/wisp_sdk.py", "MAX_LINE ="),
    (
        "templates/plugin-typescript/wisp_sdk.mjs",
        "export const MAX_LINE =",
    ),
];

/// The first integer literal on the line declaring `constant`, with
/// `_` digit separators removed.
fn declared_number(text: &str, line_prefix: &str) -> u64 {
    let line = text
        .lines()
        .find(|line| line.trim_start().starts_with(line_prefix.trim()))
        .unwrap_or_else(|| panic!("no declaration starting {line_prefix:?}"));
    let digits: String = line
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit() || *c == '_')
        .filter(|c| *c != '_')
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("declaration has no integer literal: {line:?}"))
}

#[test]
fn every_starter_template_bounds_a_line_at_the_frozen_frame_cap() {
    // The SDK crate reads through `pluginapi`, so it cannot drift;
    // the three templates each carry their own `MAX_LINE` literal, and a
    // mismatch is invisible to every gate that does not compare them.
    for (relative, prefix) in CAP_CARRIERS {
        let text = read(relative);
        assert_eq!(
            declared_number(&text, prefix),
            u64::from(MAX_FRAME_BYTES),
            "{relative} must bound a line at the frozen frame cap ({MAX_FRAME_BYTES} bytes); \
             a stale cap refuses frames the host writes, a raised one reads frames it does not"
        );
    }
}

/// Every starter SDK: its path, the declaration that binds it to the
/// label, and the identifier it compares an inbound handshake against.
const CARRIERS: [(&str, &str); 4] = [
    ("crates/pluginsdk/src/lib.rs", "pub const PROTOCOL: &str ="),
    (
        "templates/plugin-rust/src/sdk.rs",
        "pub const PROTOCOL: &str =",
    ),
    ("templates/plugin-python/wisp_sdk.py", "PROTOCOL ="),
    (
        "templates/plugin-typescript/wisp_sdk.mjs",
        "export const PROTOCOL =",
    ),
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace layout")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let path = repo_root().join(relative);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// The first `"…"` literal on the line declaring `constant`.
fn declared_label(text: &str, line_prefix: &str) -> String {
    let line = text
        .lines()
        .find(|line| line.trim_start().starts_with(line_prefix.trim()))
        .unwrap_or_else(|| panic!("no declaration starting {line_prefix:?}"));
    let open = line
        .find('"')
        .unwrap_or_else(|| panic!("declaration has no string literal: {line:?}"));
    let rest = &line[open + 1..];
    let close = rest.find('"').expect("literal is closed");
    rest[..close].to_string()
}

#[test]
fn every_starter_sdk_declares_the_frozen_protocol_label() {
    for (relative, prefix) in CARRIERS {
        let text = read(relative);
        assert_eq!(
            declared_label(&text, prefix),
            PROTOCOL_V0,
            "{relative} must declare the frozen v0 label ({PROTOCOL_V0}); a different \
             label makes the template talk a protocol the host does not speak"
        );
    }
}

#[test]
fn every_starter_sdk_compares_an_inbound_handshake_against_that_label() {
    // A declared constant nobody compares is decoration: the template
    // would accept any protocol version the host offered, which is the
    // "silently downgraded" outcome the freeze names as a new-version
    // event rather than a v0 change.
    for (relative, _) in CARRIERS {
        let text = read(relative);
        let compares = text.lines().any(|line| {
            line.contains("protocol")
                && line.contains("PROTOCOL")
                && (line.contains("!=") || line.contains("!=="))
        });
        assert!(
            compares,
            "{relative} declares PROTOCOL but never compares an inbound handshake \
             against it"
        );
    }
}

#[test]
fn the_non_rust_templates_answer_the_frozen_handshake_method() {
    // The Rust SDK is the reference carrier: `tests/sync.rs` in the SDK
    // crate holds it byte-identical to the crate source, so the method it
    // answers is the frozen one. The other two templates are not tied to
    // it by anything a gate runs.
    let reference = read("templates/plugin-rust/src/sdk.rs");
    let method = reference
        .lines()
        .find_map(|line| {
            let open = line.find("\"eve/")?;
            let rest = &line[open + 1..];
            let close = rest.find('"')?;
            Some(rest[..close].to_string())
        })
        .expect("the reference SDK names the handshake method");
    assert_eq!(
        method, "eve/handshake",
        "the frozen handshake method is the contract's, not a template's choice"
    );
    for relative in [
        "templates/plugin-python/wisp_sdk.py",
        "templates/plugin-typescript/wisp_sdk.mjs",
    ] {
        let text = read(relative);
        assert!(
            text.contains(&format!("\"{method}\"")),
            "{relative} does not answer the frozen handshake method {method:?}"
        );
    }
}
