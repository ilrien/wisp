//! Share argv gate: `wisp share` round-trips export→verify→import
//! against the real coding loadout with no central registry code,
//! and refuses tampered envelopes, unknown signers, and collisions.

use std::path::{Path, PathBuf};
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "wisp-share-argv-test-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn share_command(dir: &Path) -> Command {
    let mut command = Command::new(wisp());
    // Isolated trust file per test: no HOME, no cross-test trust.
    command.env("WISP_SHARE_TRUST_FILE", dir.join("share-trust"));
    command
}

fn run(command: &mut Command) -> (bool, String, String) {
    let output = command.output().expect("wisp runs");
    (
        output.status.success(),
        String::from_utf8(output.stdout).expect("stdout is text"),
        String::from_utf8(output.stderr).expect("stderr is text"),
    )
}

/// Re-running keygen over an existing pair is refused, not silently
/// allowed to destroy a signing identity.
///
/// `run_keygen` renames a finished temp file over the destination, and
/// `rename` replaces: a second `wisp share keygen --out op.key` used to
/// overwrite the private key with exit 0. Envelopes exported under the
/// old identity can then never be signed again, and every peer's
/// `trust-add` entry for the old public half is permanently unusable
/// while `trust-list` still lists it.
#[test]
fn keygen_refuses_to_overwrite_an_existing_identity() {
    let dir = scratch("keygen-refuse");
    let (ok, stdout, stderr) = run(share_command(&dir)
        .args(["share", "keygen"])
        .arg("--out")
        .arg(dir.join("op.key")));
    assert!(ok, "the first keygen succeeds: {stdout} {stderr}");
    let private_before = std::fs::read(dir.join("op.key")).expect("the private key reads");
    let public_before = std::fs::read(dir.join("op.key.pub")).expect("the public key reads");

    let (ok, stdout, stderr) = run(share_command(&dir)
        .args(["share", "keygen"])
        .arg("--out")
        .arg(dir.join("op.key")));
    assert!(!ok, "the second keygen is refused: {stdout} {stderr}");
    assert!(
        stderr.contains("refusing to overwrite"),
        "the refusal says why: {stderr}"
    );
    assert_eq!(
        std::fs::read(dir.join("op.key")).expect("the private key reads"),
        private_before,
        "the existing private key is untouched"
    );
    assert_eq!(
        std::fs::read(dir.join("op.key.pub")).expect("the public key reads"),
        public_before,
        "and so is the public half the peers trust"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn share_round_trips_export_verify_and_import() {
    let dir = scratch("roundtrip");
    // Keygen a pair for the exporting operator.
    let (ok, stdout, stderr) = run(share_command(&dir)
        .args(["share", "keygen"])
        .arg("--out")
        .arg(dir.join("op.key")));
    assert!(ok, "keygen succeeds: {stdout} {stderr}");
    assert!(stdout.contains("keypair written"), "{stdout}");
    // Trust the new public key before verifying anything from it.
    let (ok, stdout, stderr) = run(share_command(&dir)
        .args(["share", "trust-add"])
        .arg(dir.join("op.key.pub")));
    assert!(ok, "trust-add succeeds: {stdout} {stderr}");
    assert!(stdout.contains("trusted"), "{stdout}");
    // Export the coding loadout catalog out of the scratch project.
    let (ok, stdout, stderr) = run(share_command(&dir)
        .args(["share", "export"])
        .arg("--key")
        .arg(dir.join("op.key"))
        .arg("--out")
        .arg(dir.join("catalog.wisp"))
        .arg("--project-dir")
        .arg(&dir));
    assert!(ok, "export succeeds: {stdout} {stderr}");
    assert!(stdout.contains("exported"), "{stdout}");
    assert!(
        !stdout.contains("0 tool(s)"),
        "the loadout round trip is substantive, not vacuous: {stdout}"
    );
    // Verify authenticates the envelope against local trust.
    let (ok, stdout, stderr) = run(share_command(&dir)
        .args(["share", "verify", "--in"])
        .arg(dir.join("catalog.wisp")));
    assert!(ok, "verify succeeds: {stdout} {stderr}");
    assert!(stdout.contains("verified"), "{stdout}");
    // Headless import merge-checks against the same loadout: every
    // entry is already present, so the round trip is clean with
    // nothing new and nothing persisted.
    let (ok, stdout, stderr) = run(share_command(&dir)
        .args(["share", "import", "--in"])
        .arg(dir.join("catalog.wisp"))
        .arg("--project-dir")
        .arg(&dir));
    assert!(ok, "import merge-check succeeds: {stdout} {stderr}");
    assert!(stdout.contains("import clean"), "{stdout}");
    assert!(stdout.contains("already present"), "{stdout}");
}

#[test]
fn share_verify_refuses_a_tampered_envelope() {
    let dir = scratch("tamper");
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "keygen"])
        .arg("--out")
        .arg(dir.join("op.key")));
    assert!(ok, "keygen succeeds: {stderr}");
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "trust-add"])
        .arg(dir.join("op.key.pub")));
    assert!(ok, "trust-add succeeds: {stderr}");
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "export"])
        .arg("--key")
        .arg(dir.join("op.key"))
        .arg("--out")
        .arg(dir.join("catalog.wisp"))
        .arg("--project-dir")
        .arg(&dir));
    assert!(ok, "export succeeds: {stderr}");
    // Flip one body byte: the signature must reject, never a content
    // error over untrusted bytes.
    let mut bytes = std::fs::read(dir.join("catalog.wisp")).expect("envelope");
    let tampered = bytes.len() / 2;
    bytes[tampered] ^= 0xff;
    std::fs::write(dir.join("tampered.wisp"), &bytes).expect("tampered fixture");
    let (ok, stdout, stderr) = run(share_command(&dir)
        .args(["share", "verify", "--in"])
        .arg(dir.join("tampered.wisp")));
    assert!(!ok, "tampered envelope refuses: {stdout} {stderr}");
    assert!(
        stderr.contains("signature rejected"),
        "tamper reports BadSignature: {stderr}"
    );
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "import", "--in"])
        .arg(dir.join("tampered.wisp"))
        .arg("--project-dir")
        .arg(&dir));
    assert!(!ok, "tampered import refuses: {stderr}");
}

#[test]
fn share_verify_refuses_an_unknown_signer() {
    let dir = scratch("unknown");
    // Export with one key, trust a different one: the signer is
    // unknown even though the envelope is well-formed.
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "keygen"])
        .arg("--out")
        .arg(dir.join("signer.key")));
    assert!(ok, "signer keygen succeeds: {stderr}");
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "keygen"])
        .arg("--out")
        .arg(dir.join("stranger.key")));
    assert!(ok, "stranger keygen succeeds: {stderr}");
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "trust-add"])
        .arg(dir.join("stranger.key.pub")));
    assert!(ok, "trust-add succeeds: {stderr}");
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "export"])
        .arg("--key")
        .arg(dir.join("signer.key"))
        .arg("--out")
        .arg(dir.join("catalog.wisp"))
        .arg("--project-dir")
        .arg(&dir));
    assert!(ok, "export succeeds: {stderr}");
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "verify", "--in"])
        .arg(dir.join("catalog.wisp")));
    assert!(!ok, "unknown signer refuses: {stderr}");
    assert!(stderr.contains("unknown signer"), "{stderr}");
}

#[test]
fn share_trust_lists_and_forgets_keys() {
    let dir = scratch("trust");
    let (ok, stdout, stderr) = run(share_command(&dir).args(["share", "trust-list"]));
    assert!(ok, "empty list succeeds: {stdout} {stderr}");
    assert!(stdout.contains("no trusted keys"), "{stdout}");
    let (ok, _, stderr) = run(share_command(&dir)
        .args(["share", "keygen"])
        .arg("--out")
        .arg(dir.join("op.key")));
    assert!(ok, "keygen succeeds: {stderr}");
    let (ok, stdout, stderr) = run(share_command(&dir)
        .args(["share", "trust-add"])
        .arg(dir.join("op.key.pub")));
    assert!(ok, "trust-add succeeds: {stdout} {stderr}");
    let (ok, stdout, stderr) = run(share_command(&dir).args(["share", "trust-list"]));
    assert!(ok, "list succeeds: {stdout} {stderr}");
    // The listed key id feeds trust-remove: output feeds input.
    let id = stdout
        .lines()
        .next()
        .expect("one key listed")
        .split_whitespace()
        .next()
        .expect("id first")
        .to_string();
    assert_eq!(id.len(), 16, "key id is 8 bytes hex: {stdout}");
    let (ok, stdout, stderr) = run(share_command(&dir).args(["share", "trust-remove"]).arg(&id));
    assert!(ok, "remove by id succeeds: {stdout} {stderr}");
    assert!(stdout.contains("forgot"), "{stdout}");
    let (ok, stdout, _) = run(share_command(&dir).args(["share", "trust-list"]));
    assert!(
        ok && stdout.contains("no trusted keys"),
        "forgotten: {stdout}"
    );
}
