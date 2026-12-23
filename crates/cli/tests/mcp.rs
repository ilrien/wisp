//! MCP argv gate: `wisp mcp probe` negotiates the fixture server,
//! lists its capabilities, optionally calls a tool, and fails closed
//! everywhere else.

use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn fixture_mcp() -> PathBuf {
    testsupport::binaries::sibling_bin("fixture-mcp")
}

#[test]
fn mcp_probe_negotiates_and_lists_the_fixture() {
    let output = Command::new(wisp())
        .args(["mcp", "probe", "--"])
        .arg(fixture_mcp())
        .arg("good")
        .output()
        .expect("wisp runs");
    let stdout = String::from_utf8(output.stdout).expect("probe output is text");
    assert!(
        output.status.success(),
        "probe succeeds against the fixture: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("negotiated"), "{stdout}");
    assert!(stdout.contains("mcp/fixture-mcp/echo"), "{stdout}");
}

#[test]
fn mcp_probe_call_invokes_one_tool() {
    let output = Command::new(wisp())
        .args([
            "mcp",
            "probe",
            "--call",
            "echo",
            "--args",
            "{\"text\":\"alpha-ok\"}",
            "--",
        ])
        .arg(fixture_mcp())
        .arg("good")
        .output()
        .expect("wisp runs");
    let stdout = String::from_utf8(output.stdout).expect("probe output is text");
    assert!(
        output.status.success(),
        "probe --call succeeds: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("call mcp/fixture-mcp/echo"), "{stdout}");
    assert!(stdout.contains("alpha-ok"), "{stdout}");
}

#[test]
fn mcp_probe_fails_closed() {
    // A missing binary names the spawn step and exits 1.
    let output = Command::new(wisp())
        .args(["mcp", "probe", "--", "/nonexistent/fixture-mcp"])
        .output()
        .expect("wisp runs");
    assert_eq!(output.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("spawn"),
        "spawn step named: {output:?}"
    );
    // Bad verbs exit 2 with usage.
    for args in [
        vec!["mcp"],
        vec!["mcp", "probe"],
        vec!["mcp", "probe", "--", "rel/bin"],
        vec!["mcp", "poke", "--", "/bin/fx"],
    ] {
        let output = Command::new(wisp())
            .args(&args)
            .output()
            .expect("wisp runs");
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?} exits 2: {output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("wisp mcp probe"),
            "{args:?} shows usage"
        );
    }
}
