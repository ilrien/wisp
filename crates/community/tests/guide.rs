//! EVE-48 gate: the community guide quotes exact implemented
//! contracts, and the example catalog validates. The codec generates
//! the canonical frames; the test asserts the guide contains them
//! byte-for-byte, so contract drift fails here until the guide
//! follows.

use std::path::PathBuf;

use cli::command_registry::{CommandId, CommandRegistry};
use community::validate_catalog;
use conformance::{RunnerConfig, PROVIDER_MISSING_NOW_MS};
use corelib::ids::MAX_ID_LEN;
use install::{BUILD_TIMEOUT, MAX_FILES, MAX_FILE_BYTES, MAX_MANIFEST_BYTES, MAX_PATH_BYTES};
use pluginapi::{
    encode_frame, Frame, FrameKind, HostHandshake, Payload, RpcError, MAX_CALL_OUTPUT_BYTES,
    MAX_FRAME_BYTES, PROTOCOL_VERSION,
};

fn guide() -> String {
    let path: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("docs")
        .join("community")
        .join("plugin-guide.md");
    std::fs::read_to_string(&path).expect("guide readable")
}

fn example_catalog() -> Vec<u8> {
    let path: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("docs")
        .join("community")
        .join("catalog.example.json");
    std::fs::read(&path).expect("example catalog readable")
}

fn line(frame: &Frame) -> String {
    encode_frame(frame).expect("example frame encodes")
}

#[test]
fn guide_quotes_exact_wire_frames() {
    let text = guide();

    let (_, request) = HostHandshake::begin("h1").expect("handshake builds");
    let request_line = line(&request);
    assert!(
        text.contains(request_line.trim_end()),
        "guide quotes the handshake request"
    );

    let response = Frame::new(
        FrameKind::HandshakeResponse,
        Payload::Handshake {
            id: "h1".to_string(),
            protocol: PROTOCOL_VERSION.to_string(),
        },
    )
    .expect("handshake response builds");
    assert!(
        text.contains(line(&response).trim_end()),
        "guide quotes the handshake response"
    );

    let call = Frame::new(
        FrameKind::Request,
        Payload::Call {
            id: "c-1".to_string(),
            method: "tool/echo".to_string(),
            params: b"{\"msg\":\"hi\"}".to_vec(),
        },
    )
    .expect("echo call builds");
    assert!(
        text.contains(line(&call).trim_end()),
        "guide quotes the echo call"
    );

    let reply = Frame::new(
        FrameKind::Response,
        Payload::Result {
            id: "c-1".to_string(),
            outcome: Ok(b"{\"msg\":\"hi\"}".to_vec()),
        },
    )
    .expect("echo reply builds");
    assert!(
        text.contains(line(&reply).trim_end()),
        "guide quotes the echo reply"
    );

    let denied = Frame::new(
        FrameKind::Response,
        Payload::Result {
            id: "c-1".to_string(),
            outcome: Err(RpcError::unknown_method()),
        },
    )
    .expect("unknown-method builds");
    assert!(
        text.contains(line(&denied).trim_end()),
        "guide quotes the unknown-method error"
    );
}

#[test]
fn guide_states_exact_limits_and_codes() {
    let text = guide();
    let config = RunnerConfig::default();
    let unknown = RpcError::unknown_method();
    let output_limit_error = RpcError::call_output_limit();
    let handler_output_error = RpcError::invalid_handler_output();
    let output_limit = format!("{MAX_CALL_OUTPUT_BYTES}");
    let exact_claims = [
        format!("(`MAX_FRAME_BYTES = {MAX_FRAME_BYTES}` including LF)"),
        format!("Per-call success payload: {output_limit} decoded bytes"),
        format!(
            "| {} | `{}` | Valid call, unsupported method. Ordinary; child stays alive. |",
            unknown.code, unknown.message
        ),
        format!(
            "| {} | `{}` | Success bytes exceeded {output_limit}; never truncated, child reaped. |",
            output_limit_error.code, output_limit_error.message
        ),
        format!(
            "| {} | `{}` | Handler returned an unusable marker; original id kept. |",
            handler_output_error.code, handler_output_error.message
        ),
        format!(
            "| {} | provider `{}` (fixture convention) | Poll without its clock field; resend correctly. |",
            PROVIDER_MISSING_NOW_MS.0, PROVIDER_MISSING_NOW_MS.1
        ),
        format!("at most {MAX_ID_LEN} bytes"),
        format!("Protocol string: `\"{PROTOCOL_VERSION}\"`"),
        format!(
            "shutdown_grace` ({} ms in the conformance\nrunner)",
            config.shutdown_grace.as_millis()
        ),
        format!(
            "Stderr: last-N-bytes ring ({} in the conformance runner);",
            config.stderr_cap_bytes
        ),
        format!(
            "Build timeout: {} seconds",
            BUILD_TIMEOUT.as_secs()
        ),
        format!(
            "Limits: single file {} MiB, at most {MAX_FILES} files, manifest {} KiB,\n  path {MAX_PATH_BYTES} bytes.",
            MAX_FILE_BYTES / (1024 * 1024),
            MAX_MANIFEST_BYTES / 1024
        ),
        "Build scripts run **only** after explicit `approve_build(name)`".to_string(),
        "changed after approval voids it (`BuildDenied`, re-approval needed).".to_string(),
    ];
    for claim in exact_claims {
        assert!(text.contains(&claim), "guide states exact claim: {claim}");
    }
    assert!(
        !text.to_lowercase().contains("security certif") || text.contains("No certification"),
        "no certification language without the disclaimer"
    );
    assert!(
        text.contains("Remote git installation is disabled"),
        "guide states remote installation is disabled"
    );
    assert!(
        text.contains("not replaceable through the protocol"),
        "guide states library loadout members are not ABI-replaceable"
    );
    assert!(
        !text.contains("nothing is\nreserved"),
        "guide must not claim all built-ins are unreserved"
    );
    let registry = CommandRegistry::builtins().expect("command registry builds");
    let plugin_usage = registry
        .spec(CommandId::Plugin)
        .expect("plugin command exists")
        .usage;
    assert!(
        text.contains(plugin_usage),
        "guide documents the production plugin usage: {plugin_usage}"
    );
}

#[test]
fn example_catalog_validates() {
    let catalog = validate_catalog(&example_catalog()).expect("example catalog valid");
    let names: Vec<&str> = catalog.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["echo-tool", "echo-bundle"]);
}

#[test]
fn catalog_refuses_known_bad_shapes() {
    let base = String::from_utf8(example_catalog()).expect("example is UTF-8");

    let bad_version = base.replace("\"catalog_version\": 1", "\"catalog_version\": 2");
    assert!(validate_catalog(bad_version.as_bytes()).is_err());

    // Remote Git sources are not accepted by the local catalog contract.
    let remote_git = base.replace(
        "\"source\": {\"kind\": \"local-path\", \"path\": \"/opt/plugins/echo-bundle\"}",
        "\"source\": {\"kind\": \"git\", \"remote\": \"/srv/plugins/echo-tool\", \"commit\": \"0123456789abcdef0123456789abcdef01234567\"}",
    );
    assert!(validate_catalog(remote_git.as_bytes()).is_err());

    // Uppercase/short hashes are not 64-lowercase-hex.
    let bad_sha = base.replace("aaaa", "AAAA");
    assert!(validate_catalog(bad_sha.as_bytes()).is_err());

    // Entry must be listed in files.
    let bad_entry = base.replace("\"entry\": \"bin/echo-tool\"", "\"entry\": \"bin/other\"");
    assert!(validate_catalog(bad_entry.as_bytes()).is_err());

    // Unknown source kinds are refused.
    let bad_kind = base.replace("\"kind\": \"local-path\"", "\"kind\": \"registry\"");
    assert!(validate_catalog(bad_kind.as_bytes()).is_err());

    // Duplicate plugin names are refused.
    let bad_dupe = base.replace("\"name\": \"echo-bundle\"", "\"name\": \"echo-tool\"");
    assert!(validate_catalog(bad_dupe.as_bytes()).is_err());

    // Absolute entry paths are refused.
    let bad_abs = base.replace(
        "\"entry\": \"bin/echo-tool\"",
        "\"entry\": \"/bin/echo-tool\"",
    );
    assert!(validate_catalog(bad_abs.as_bytes()).is_err());
}
