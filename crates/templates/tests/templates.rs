//! EVE-47 gate, expanded for EVE-68: every starter template runs from
//! a clean temporary directory and passes the same applicable
//! conformance checks (protocol, lifecycle, `tool/echo`, unknown-tool
//! error, cooperative cancel of `tool/wait`, oversize-echo kill,
//! provider walk with cancel close). No publication, no network: the
//! Rust template builds `--offline` with zero dependencies, the
//! TypeScript and Python templates run on the local interpreters with
//! standard libraries only.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use conformance::{CancelCase, PluginTarget, ProviderCase, Suite, ToolCase, ToolExpect};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn templates_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("templates")
}

fn clean_dir(tag: &str) -> PathBuf {
    let seq = SEQ.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "eve47-{tag}-{}-{}-{:?}-{seq}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos(),
        std::thread::current().id(),
    ));
    std::fs::create_dir_all(&root).expect("temp dir");
    root
}

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("copy root");
    for entry in std::fs::read_dir(src).expect("read template") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
        // Never copy build artefacts into the clean directory: the
        // gate measures a from-scratch build, not a stale target dir.
        if name == "target" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_dir(&from, &to);
        } else {
            std::fs::copy(&from, &to).expect("copy file");
        }
    }
}

fn interpreter(name: &str) -> PathBuf {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("{name} not found on PATH for template checks");
}

fn run_suite(target: &PluginTarget, label: &str) {
    // Oversize echo: the reply crosses the 64 KiB host bound, so the
    // host must kill (never truncate). Params shape is irrelevant —
    // echo answers with the exact request bytes.
    let big = format!("{{\"msg\":\"{}\"}}", "x".repeat(70_000));
    let report = Suite::new(Default::default())
        .protocol()
        .lifecycle()
        .tools(vec![
            ToolCase {
                method: "tool/echo".to_string(),
                params_json: "{\"msg\":\"hi\"}".to_string(),
                expect: ToolExpect::OkEquals(b"{\"msg\":\"hi\"}".to_vec()),
            },
            ToolCase {
                method: "tool/nope".to_string(),
                params_json: "{}".to_string(),
                expect: ToolExpect::ErrCode {
                    code: -32601,
                    message_contains: "unknown_method".to_string(),
                },
            },
        ])
        .cancel(CancelCase {
            method: "tool/wait".to_string(),
            params_json: "{}".to_string(),
            expect_code: -32000,
        })
        .output_limit("tool/echo", &big)
        .providers(vec![ProviderCase {
            polls: 2,
            terminal_event: "finish".to_string(),
        }])
        .run(target);
    assert_eq!(
        report.failed(),
        0,
        "{label} template conformance:\n{}",
        report.render(target)
    );
}

#[test]
fn rust_template_passes_from_clean_dir() {
    let work = clean_dir("rust");
    copy_dir(&templates_root().join("plugin-rust"), &work);
    let status = std::process::Command::new("cargo")
        // --locked like the author-facing test.sh: the shipped
        // Cargo.lock must resolve as-is, never silently re-resolve.
        .args(["build", "--offline", "--locked"])
        .current_dir(&work)
        .status()
        .expect("cargo builds the template");
    assert!(status.success(), "rust template builds offline");
    let binary = work.join("target").join("debug").join("wisp-echo-tool");
    assert!(binary.is_file(), "rust template binary built");
    run_suite(&PluginTarget::new(binary, vec![]), "rust");
}

/// Runs a hermetic SDK unit suite inside a copied template dir;
/// the suites use standard libraries only, so the interpreter plus
/// the file is the whole harness.
fn run_sdk_suite(work: &Path, interpreter: &Path, file: &str, label: &str) {
    let status = std::process::Command::new(interpreter)
        .arg(file)
        .current_dir(work)
        .status()
        .unwrap_or_else(|error| panic!("{label} SDK suite spawns: {error}"));
    assert!(status.success(), "{label} SDK unit tests pass");
}

#[test]
fn typescript_template_passes_from_clean_dir() {
    let work = clean_dir("ts");
    copy_dir(&templates_root().join("plugin-typescript"), &work);
    // No install step by design: built-ins only, nothing to fetch.
    assert!(work.join("plugin.mjs").is_file(), "template copied");
    run_sdk_suite(
        &work,
        &interpreter("node"),
        "test_wisp_sdk.mjs",
        "typescript",
    );
    run_suite(
        &PluginTarget::new(
            interpreter("node"),
            vec![work.join("plugin.mjs").display().to_string()],
        ),
        "typescript",
    );
}

#[test]
fn python_template_passes_from_clean_dir() {
    let work = clean_dir("py");
    copy_dir(&templates_root().join("plugin-python"), &work);
    // No install step by design: stdlib only, nothing to fetch.
    assert!(work.join("plugin.py").is_file(), "template copied");
    run_sdk_suite(&work, &interpreter("python3"), "test_wisp_sdk.py", "python");
    run_suite(
        &PluginTarget::new(
            interpreter("python3"),
            vec![work.join("plugin.py").display().to_string()],
        ),
        "python",
    );
}

/// Every directory in `templates/` is one of the gated templates.
///
/// This crate exists to be the automated gate for starter templates —
/// each staged template is copied to a clean directory, built offline
/// where a build exists, and run through the applicable conformance
/// suite. But the three tests name their template directly:
/// `plugin-rust`, `plugin-typescript`, `plugin-python`. Nothing reads
/// the directory listing, so the gate covers whatever someone remembered
/// to write down rather than whatever actually ships.
///
/// That gap has an awkward shape. Adding a fourth template is not a
/// failure — the new directory is simply never copied, never built, and
/// never conformance-checked, and the suite stays green. The failure
/// only surfaces later, in someone else's plugin, when a template the
/// project advertises turns out to have never worked.
///
/// So this asserts the two sets are equal: the documented, gated templates
/// and the directories present on disk. A new template fails here until
/// it is wired into a test, which is the point — a template is not
/// shipped until it has been verified, rather than being verified only if
/// someone noticed to ask.
#[test]
fn every_template_directory_is_a_gated_template() {
    let root = templates_root();
    let mut present: Vec<String> = std::fs::read_dir(&root)
        .expect("templates root is readable")
        .map(|entry| entry.expect("template entry").path())
        .filter(|path| path.is_dir())
        .map(|path| {
            path.file_name()
                .expect("template dir is named")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    present.sort();

    // Agent-facing templates are gated beside this test:
    // `agent_templates.rs` validates them with the library parsers and
    // `crates/cli/tests/agent_templates.rs` through the shipped binary.
    let gated: Vec<String> = [
        "agent-coding",
        "agent-minimal",
        "agent-skill",
        "plugin-python",
        "plugin-rust",
        "plugin-typescript",
    ]
    .iter()
    .map(|name| (*name).to_string())
    .collect();

    assert_eq!(
        present,
        gated,
        "the templates on disk are exactly the gated ones: an ungated \\
         directory ships unverified, which is the failure this gate exists \\
         to prevent (root: {})",
        root.display()
    );

    // Each gated name is a real directory, so the comparison above cannot
    // pass on both sides being empty.
    for name in &gated {
        assert!(
            root.join(name).is_dir(),
            "{name} is gated and must exist under {}",
            root.display()
        );
    }
}
