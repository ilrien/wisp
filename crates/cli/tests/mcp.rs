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

/// SEP-2640 discovery: a server declaring the skills extension shows
/// its skills in the probe report; listing fetches metadata only.
#[test]
fn mcp_probe_lists_skills_from_a_skills_server() {
    let output = Command::new(wisp())
        .args(["mcp", "probe", "--"])
        .arg(fixture_mcp())
        .arg("skills")
        .output()
        .expect("wisp runs");
    let stdout = String::from_utf8(output.stdout).expect("probe output is text");
    assert!(
        output.status.success(),
        "probe succeeds against a skills fixture: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("skills=1"), "{stdout}");
    assert!(
        stdout.contains("skill skill://demo/SKILL.md — Demo MCP skill"),
        "{stdout}"
    );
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

/// RD-27: every supported entry point checks policy before calling a
/// tool. `wisp mcp probe --call` builds the same policy catalog the
/// session merge uses, so the operator's `policy.deny_tools` exact
/// name refuses the call before `tools/call` reaches the server.
#[test]
fn mcp_probe_call_refuses_a_configured_deny_before_the_server() {
    let config = std::env::temp_dir().join(format!(
        "wisp-mcp-probe-deny-config-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::write(&config, "policy.deny_tools = mcp/fixture-mcp/echo\n").expect("config writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).expect("private");
    }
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
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", std::env::temp_dir())
        .env("WISP_CONFIG_FILE", &config)
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            std::env::temp_dir().join("wisp-mcp-probe-missing-project-config"),
        )
        .env(
            "WISP_TRUST_FILE",
            std::env::temp_dir().join("wisp-mcp-probe-missing-trust"),
        )
        .output()
        .expect("wisp runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "denied probe call exits 1: {stderr}"
    );
    assert!(
        stderr.contains("policy refused") && stderr.contains("mcp/fixture-mcp/echo"),
        "{stderr}"
    );
    let _ = std::fs::remove_file(&config);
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
