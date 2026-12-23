//! `wisp plugin ...` author commands (direction plan, Unit 2).
//!
//! Three subcommands over the frozen v0 ABI:
//!
//! - `plugin new <name> <dir> [--lang rust|typescript|python]`
//!   scaffolds a standalone zero-dependency plugin from the embedded
//!   starter template (same bytes as `templates/plugin-<lang>`,
//!   enforced by the sync tests below). Rust is the default.
//! - `plugin dev <dir> [--watch]` builds the plugin offline (cargo for
//!   Rust; the hermetic SDK unit suite for TypeScript/Python) and runs
//!   the binary-agnostic conformance checks (protocol + lifecycle);
//!   `--watch` re-runs on any source change via mtime polling. The
//!   language is detected from the scaffold markers, never flagged.
//! - `plugin trace <binary> <frames-file> [--timeout <secs>]`
//!   replays raw frames through a plugin binary and prints a
//!   timestamped transcript (`C>P` host-to-plugin, `P>C` reverse).
//!
//! Everything here is offline and deterministic. The only ambient
//! dependencies are the language toolchains (`cargo` for Rust `dev`,
//! `node`/`python3` for TypeScript/Python `dev`) and the target itself.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// Embedded starter template: byte-identical with
// `templates/plugin-rust` (see the sync test at the bottom).
const TEMPLATE_SDK: &str = include_str!("../../../templates/plugin-rust/src/sdk.rs");
const TEMPLATE_MAIN: &str = include_str!("../../../templates/plugin-rust/src/main.rs");
const TEMPLATE_CARGO: &str = include_str!("../../../templates/plugin-rust/Cargo.toml");
const TEMPLATE_LOCK: &str = include_str!("../../../templates/plugin-rust/Cargo.lock");
const TEMPLATE_TOOLCHAIN: &str = include_str!("../../../templates/plugin-rust/rust-toolchain.toml");
const TEMPLATE_README: &str = include_str!("../../../templates/plugin-rust/README.md");
const TEMPLATE_TEST_SH: &str = include_str!("../../../templates/plugin-rust/test.sh");

const TEMPLATE_PACKAGE: &str = "wisp-echo-tool";

// TypeScript starter template: byte-identical with
// `templates/plugin-typescript` (see the sync test at the bottom).
const TS_SDK: &str = include_str!("../../../templates/plugin-typescript/wisp_sdk.mjs");
const TS_PLUGIN: &str = include_str!("../../../templates/plugin-typescript/plugin.mjs");
const TS_TEST_SDK: &str = include_str!("../../../templates/plugin-typescript/test_wisp_sdk.mjs");
const TS_PACKAGE_JSON: &str = include_str!("../../../templates/plugin-typescript/package.json");
const TS_README: &str = include_str!("../../../templates/plugin-typescript/README.md");
const TS_TEST_SH: &str = include_str!("../../../templates/plugin-typescript/test.sh");

const TS_PACKAGE: &str = "wisp-echo-tool-ts";

// Python starter template: byte-identical with
// `templates/plugin-python` (see the sync test at the bottom).
const PY_SDK: &str = include_str!("../../../templates/plugin-python/wisp_sdk.py");
const PY_PLUGIN: &str = include_str!("../../../templates/plugin-python/plugin.py");
const PY_TEST_SDK: &str = include_str!("../../../templates/plugin-python/test_wisp_sdk.py");
const PY_README: &str = include_str!("../../../templates/plugin-python/README.md");
const PY_TEST_SH: &str = include_str!("../../../templates/plugin-python/test.sh");

/// Plugin/project name rule (mirrors the skill-name shape): lowercase
/// ASCII alphanumeric segments separated by single hyphens.
pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err(format!("plugin name must be 1-64 bytes, got {name:?}"));
    }
    let mut prev_dash = true; // Leading dash rejected.
    for byte in name.bytes() {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' => prev_dash = false,
            b'-' if !prev_dash => prev_dash = true,
            _ => {
                return Err(format!(
                    "plugin name {name:?}: lowercase alphanumeric plus single hyphens only"
                ));
            }
        }
    }
    if prev_dash {
        return Err(format!("plugin name {name:?}: must not end with a hyphen"));
    }
    Ok(())
}

/// Scaffold language: Rust (the default), TypeScript, or Python.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginLang {
    Rust,
    TypeScript,
    Python,
}

impl PluginLang {
    /// Parses `--lang <lang>`; anything else is a usage error, never a
    /// silent default — scaffolding the wrong language wastes a build.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "rust" => Ok(PluginLang::Rust),
            "typescript" | "ts" => Ok(PluginLang::TypeScript),
            "python" | "py" => Ok(PluginLang::Python),
            _ => Err(format!(
                "unknown --lang {text:?}: expected rust, typescript, or python"
            )),
        }
    }
}

/// Scaffolds a standalone plugin in the given language into `dest`.
/// Refuses a non-empty destination. Returns the written files.
pub fn scaffold_lang(dest: &Path, name: &str, lang: PluginLang) -> Result<Vec<PathBuf>, String> {
    validate_name(name)?;
    if dest.exists() {
        let occupied = std::fs::read_dir(dest)
            .map_err(|error| format!("cannot list {}: {error}", dest.display()))?
            .next()
            .is_some();
        if occupied {
            return Err(format!("refusing non-empty destination {}", dest.display()));
        }
    }
    std::fs::create_dir_all(dest)
        .map_err(|error| format!("cannot create {}: {error}", dest.display()))?;
    let files: Vec<(&str, String)> = match lang {
        PluginLang::Rust => {
            let src = dest.join("src");
            std::fs::create_dir_all(&src)
                .map_err(|error| format!("cannot create {}: {error}", src.display()))?;
            let cargo = TEMPLATE_CARGO.replace(TEMPLATE_PACKAGE, name);
            vec![
                ("Cargo.toml", cargo),
                ("Cargo.lock", TEMPLATE_LOCK.replace(TEMPLATE_PACKAGE, name)),
                ("rust-toolchain.toml", TEMPLATE_TOOLCHAIN.to_string()),
                ("README.md", TEMPLATE_README.to_string()),
                ("test.sh", TEMPLATE_TEST_SH.to_string()),
                ("src/sdk.rs", TEMPLATE_SDK.to_string()),
                ("src/main.rs", TEMPLATE_MAIN.to_string()),
            ]
        }
        PluginLang::TypeScript => {
            let package = TS_PACKAGE_JSON.replace(TS_PACKAGE, name);
            vec![
                ("package.json", package),
                ("README.md", TS_README.to_string()),
                ("test.sh", TS_TEST_SH.to_string()),
                ("wisp_sdk.mjs", TS_SDK.to_string()),
                ("plugin.mjs", TS_PLUGIN.to_string()),
                ("test_wisp_sdk.mjs", TS_TEST_SDK.to_string()),
            ]
        }
        PluginLang::Python => vec![
            ("README.md", PY_README.to_string()),
            ("test.sh", PY_TEST_SH.to_string()),
            ("wisp_sdk.py", PY_SDK.to_string()),
            ("plugin.py", PY_PLUGIN.to_string()),
            ("test_wisp_sdk.py", PY_TEST_SDK.to_string()),
        ],
    };
    let mut written = Vec::with_capacity(files.len());
    for (rel, body) in files {
        let path = dest.join(rel);
        std::fs::write(&path, body)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
        written.push(path);
    }
    Ok(written)
}

/// Outcome of one `dev` iteration: the cargo build plus the
/// binary-agnostic conformance report.
#[derive(Debug)]
pub struct DevReport {
    pub build_ok: bool,
    pub build_log: String,
    pub conformance: String,
    pub conformance_ok: bool,
}

impl DevReport {
    pub fn ok(&self) -> bool {
        self.build_ok && self.conformance_ok
    }

    /// Last lines of the cargo log, for failure display.
    pub fn build_log_tail(&self, n: usize) -> String {
        tail_lines(&self.build_log, n)
    }
}

fn cargo_build(dir: &Path) -> Result<String, String> {
    let output = Command::new("cargo")
        .arg("build")
        .arg("--offline")
        // Authoring builds follow the same locked/offline policy as the
        // workspace gates, so a plugin build cannot silently drift its lockfile.
        .arg("--locked")
        .current_dir(dir)
        .output()
        .map_err(|error| format!("cannot run cargo: {error} (is Rust installed?)"))?;
    let mut log = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.is_empty() {
        log.push_str(&stderr);
    }
    if !output.status.success() {
        return Err(format!(
            "cargo build --offline failed in {}:\n{}",
            dir.display(),
            tail_lines(&log, 20)
        ));
    }
    Ok(log)
}

/// Last `n` lines of a log, for failure excerpts.
fn tail_lines(log: &str, n: usize) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let skip = lines.len().saturating_sub(n);
    lines[skip..].join("\n")
}

/// First `name = "..."` value in a manifest (the package name).
fn manifest_name(dir: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(dir.join("Cargo.toml"))
        .map_err(|error| format!("cannot read {}/Cargo.toml: {error}", dir.display()))?;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("name") {
            let rest = rest.trim_start().strip_prefix('=').unwrap_or(rest).trim();
            if rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2 {
                return Ok(rest[1..rest.len() - 1].to_string());
            }
        }
    }
    Err(format!("no package name in {}/Cargo.toml", dir.display()))
}

/// One build + conformance iteration over a scaffolded plugin dir.
/// The language is detected from the scaffold markers — `Cargo.toml`
/// for Rust, `plugin.mjs` for TypeScript, `plugin.py` for Python — so
/// `dev` follows whatever `new --lang` wrote without a flag to drift.
pub fn dev_once(dir: &Path) -> DevReport {
    if dir.join("Cargo.toml").is_file() {
        return dev_rust(dir);
    }
    if dir.join("plugin.mjs").is_file() {
        return dev_script(dir, "node", "test_wisp_sdk.mjs", "plugin.mjs");
    }
    if dir.join("plugin.py").is_file() {
        return dev_script(dir, "python3", "test_wisp_sdk.py", "plugin.py");
    }
    DevReport {
        build_ok: false,
        build_log: format!(
            "dev: {} is not a scaffolded plugin dir \
             (no Cargo.toml, plugin.mjs, or plugin.py)",
            dir.display()
        ),
        conformance: String::new(),
        conformance_ok: false,
    }
}

/// Runs a hermetic SDK unit suite (stdlib only, no subprocess) and
/// returns its combined output. This is the script-language analogue
/// of the cargo build: it proves the scaffold's own code before the
/// conformance suite talks to it.
fn run_sdk_suite(interp: &str, file: &str, dir: &Path) -> Result<String, String> {
    let output = Command::new(interp)
        .arg(file)
        .current_dir(dir)
        .output()
        .map_err(|error| format!("cannot run {interp}: {error} (is it installed?)"))?;
    let mut log = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.is_empty() {
        log.push_str(&stderr);
    }
    if !output.status.success() {
        return Err(format!(
            "{interp} {file} failed in {}:\n{}",
            dir.display(),
            tail_lines(&log, 20)
        ));
    }
    Ok(log)
}

/// Resolves `name` against PATH the way a shell would (first
/// executable match wins). Returns the absolute path or nothing.
fn resolve_on_path(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(name);
    if path.components().count() > 1 {
        return std::fs::canonicalize(path).ok();
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            if let Ok(absolute) = std::fs::canonicalize(candidate) {
                return Some(absolute);
            }
        }
    }
    None
}

/// One SDK-suite + conformance iteration over a TypeScript or Python
/// scaffold: same protocol+lifecycle bar as Rust, through the
/// interpreter instead of a compiled binary (the conformance suite
/// is binary-agnostic by design).
fn dev_script(dir: &Path, interp: &str, sdk_test: &str, entry: &str) -> DevReport {
    let build_log = match run_sdk_suite(interp, sdk_test, dir) {
        Ok(log) => log,
        Err(error) => {
            return DevReport {
                build_ok: false,
                build_log: error,
                conformance: String::new(),
                conformance_ok: false,
            };
        }
    };
    // The conformance child inherits our cwd, which is wherever the
    // author stands — not necessarily `dir` — so the entry travels
    // as an absolute path, the way the Rust binary path does.
    let absolute = match std::fs::canonicalize(dir.join(entry)) {
        Ok(path) => path,
        Err(error) => {
            return DevReport {
                build_ok: true,
                build_log,
                conformance: format!(
                    "dev: cannot resolve {} in {}: {error}",
                    entry,
                    dir.display()
                ),
                conformance_ok: false,
            };
        }
    };
    // The conformance runner never searches PATH, so the interpreter
    // is resolved here — and a missing toolchain fails with its name,
    // not a spawn error.
    let resolved = match resolve_on_path(interp) {
        Some(path) => path,
        None => {
            return DevReport {
                build_ok: true,
                build_log,
                conformance: format!("dev: cannot resolve {interp} on PATH (is it installed?)"),
                conformance_ok: false,
            };
        }
    };
    let target = conformance::PluginTarget::new(resolved, vec![absolute.display().to_string()]);
    let suite = conformance::Suite::new(conformance::RunnerConfig::default())
        .protocol()
        .lifecycle();
    let report = suite.run(&target);
    DevReport {
        build_ok: true,
        build_log,
        conformance_ok: report.ok(),
        conformance: report.render(&target),
    }
}

/// One cargo build + conformance iteration over a Rust scaffold.
fn dev_rust(dir: &Path) -> DevReport {
    let build_log = match cargo_build(dir) {
        Ok(log) => log,
        Err(error) => {
            return DevReport {
                build_ok: false,
                build_log: error,
                conformance: String::new(),
                conformance_ok: false,
            };
        }
    };
    let binary = match manifest_name(dir).map(|name| dir.join("target/debug").join(name)) {
        Ok(path) if path.is_file() => path,
        _ => {
            return DevReport {
                build_ok: true,
                build_log,
                conformance: "dev: built, but no target/debug/<package-name> binary found"
                    .to_string(),
                conformance_ok: false,
            };
        }
    };
    let absolute = match std::fs::canonicalize(&binary) {
        Ok(path) => path,
        Err(error) => {
            return DevReport {
                build_ok: true,
                build_log,
                conformance: format!("dev: cannot canonicalize {}: {error}", binary.display()),
                conformance_ok: false,
            };
        }
    };
    let target = conformance::PluginTarget::new(absolute, Vec::new());
    let suite = conformance::Suite::new(conformance::RunnerConfig::default())
        .protocol()
        .lifecycle();
    let report = suite.run(&target);
    DevReport {
        build_ok: true,
        build_log,
        conformance_ok: report.ok(),
        conformance: report.render(&target),
    }
}

/// Mtime+size snapshot Entry for `--watch` polling.
pub type Snapshot = BTreeMap<PathBuf, (u64, u64)>;

/// Recursive mtime+size snapshot for `--watch` polling. `target/`
/// is skipped so rebuilds never retrigger themselves.
pub fn snapshot(dir: &Path) -> Snapshot {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            if entry_path.is_dir() {
                if entry.file_name() != "target" {
                    stack.push(entry_path);
                }
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let mtime = meta
                    .modified()
                    .unwrap_or(SystemTime::UNIX_EPOCH)
                    .duration_since(UNIX_EPOCH)
                    .map(|duty| duty.as_secs())
                    .unwrap_or(0);
                out.insert(entry_path, (mtime, meta.len()));
            }
        }
    }
    out
}

/// One traced line: `inbound` is host→plugin (`C>P`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceEvent {
    pub at_ms: u64,
    pub inbound: bool,
    pub line: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceOutcome {
    /// Plugin exited on its own (EOF drained); carries the exit code.
    Clean(i32),
    /// Deadline hit first; the child was killed.
    Timeout,
}

/// Replays `frames` (one frame per string, without LF) through
/// `binary`, returning the timestamped transcript. Stdin closes after
/// the last frame; stdout is drained until EOF or `timeout`.
pub fn run_trace(
    binary: &Path,
    args: &[String],
    frames: &[String],
    timeout: Duration,
) -> Result<(Vec<TraceEvent>, TraceOutcome), String> {
    let mut child = Command::new(binary)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot spawn {}: {error}", binary.display()))?;
    let started = Instant::now();
    let (sender, receiver) = mpsc::channel();
    // Writer: every frame, then close stdin for a clean EOF.
    let writer_frames = frames.to_vec();
    let writer_sender = sender.clone();
    let mut stdin = child.stdin.take().ok_or("plugin has no stdin pipe")?;
    std::thread::spawn(move || {
        for frame in &writer_frames {
            let at_ms = started.elapsed().as_millis() as u64;
            let line = format!("{frame}\n");
            if stdin.write_all(line.as_bytes()).is_err() || stdin.flush().is_err() {
                break;
            }
            let _ = writer_sender.send(TraceEvent {
                at_ms,
                inbound: true,
                line: frame.clone(),
            });
        }
        drop(stdin);
    });
    // Reader: every stdout line until EOF.
    let stdout = child.stdout.take().ok_or("plugin has no stdout pipe")?;
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            let at_ms = started.elapsed().as_millis() as u64;
            match line {
                Ok(line) => {
                    if sender
                        .send(TraceEvent {
                            at_ms,
                            inbound: false,
                            line,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let deadline = timeout;
    let mut events = Vec::new();
    let outcome = loop {
        match receiver.recv_timeout(deadline.saturating_sub(started.elapsed())) {
            Ok(event) => events.push(event),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                // Drain stragglers posted before the kill.
                while let Ok(event) = receiver.try_recv() {
                    events.push(event);
                }
                break TraceOutcome::Timeout;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let status = child
                    .wait()
                    .map_err(|error| format!("wait failed: {error}"))?;
                break TraceOutcome::Clean(status.code().unwrap_or(-1));
            }
        }
    };
    // A closed stdin plus a live child that never writes is the
    // timeout case above; a child that exits closes the pipes, which
    // disconnects the channel and lands here. Either way the event
    // order below is arrival order; sort for a stable transcript.
    events.sort_by_key(|event| (event.at_ms, !event.inbound));
    Ok((events, outcome))
}

/// Renders a transcript: `T+   12ms C>P {...}` per line.
pub fn render_transcript(events: &[TraceEvent]) -> String {
    let mut out = String::new();
    for event in events {
        let dir = if event.inbound { "C>P" } else { "P>C" };
        out.push_str(&format!("T+{:>6}ms {dir} {}\n", event.at_ms, event.line));
    }
    out
}

/// Default plugin store: explicit and session-local, mirroring
/// `.wisp-chat`. No HOME writes without an explicit path.
pub const DEFAULT_PLUGINS_DIR: &str = ".wisp-plugins";

/// Resolves an operator binary: absolute paths pass through (the
/// installer rule), bare names resolve through PATH explicitly
/// (the host never searches PATH implicitly).
pub fn resolve_tool_binary(binary: &str) -> Result<PathBuf, String> {
    let path = Path::new(binary);
    if binary.contains('/') {
        if path.is_absolute() {
            return Ok(path.to_path_buf());
        }
        return Err(format!(
            "tool path {binary:?} must be absolute (the host never searches PATH implicitly)"
        ));
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(format!("{binary:?} not found on PATH"))
}

/// Canonicalizes an operator source dir (installers require absolute
/// paths so staging can never escape through `..`).
pub fn canonical_source_dir(dir: &str) -> Result<PathBuf, String> {
    std::fs::canonicalize(dir).map_err(|error| format!("cannot resolve {dir:?}: {error}"))
}

/// What `plugin package` produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageReport {
    pub bundle: PathBuf,
    pub sha256: String,
    pub files: usize,
    pub deterministic: bool,
}

/// Builds a distributable plugin bundle:
///
/// `<out-dir>/<name>-<version>-<triple>.tar.gz` plus a `.sha256`
/// sidecar in coreutils format. Contents are the manifest files
/// (hashes re-verified against the manifest — drift fails loudly),
/// `wisp-plugin.json`, and for cargo projects the freshly built
/// `bin/<binary>`. No registry, no upload, no network: the bundle
/// installs later through `add --bundle` checksum-first.
pub fn package_plugin(
    project_dir: &Path,
    out_dir: &Path,
    cargo_binary: &Path,
    tar_binary: &Path,
    release: bool,
    target_triple: Option<&str>,
    epoch: Option<u64>,
) -> Result<PackageReport, String> {
    if !project_dir.is_absolute() || !out_dir.is_absolute() {
        return Err("project and output dirs must be absolute paths".to_string());
    }
    let spec = install::read_bundle_spec(project_dir)
        .map_err(|error| format!("cannot read plugin manifest: {error}"))?;
    // Name and version are interpolated into the stage directory and the
    // bundle file name, so they get the same component validation as the
    // target triple: otherwise a manifest could steer writes out of out_dir.
    for (field, value) in [("name", &spec.name), ("version", &spec.version)] {
        if !valid_target_component(value) {
            return Err(format!(
                "plugin manifest {field} must be a safe ASCII component"
            ));
        }
    }
    std::fs::create_dir_all(out_dir)
        .map_err(|error| format!("cannot create {}: {error}", out_dir.display()))?;
    let stage = out_dir.join(format!("stage-{}-{}", spec.name, std::process::id()));
    // Always clean the stage, success or failure.
    let result = package_inner(PackageInputs {
        spec: &spec,
        out_dir,
        stage: &stage,
        cargo_binary,
        tar_binary,
        release,
        target_triple,
        epoch,
    });
    let _ = std::fs::remove_dir_all(&stage);
    result
}

struct PackageInputs<'a> {
    spec: &'a install::BundleSpec,
    out_dir: &'a Path,
    stage: &'a Path,
    cargo_binary: &'a Path,
    tar_binary: &'a Path,
    release: bool,
    target_triple: Option<&'a str>,
    epoch: Option<u64>,
}

fn package_inner(inputs: PackageInputs<'_>) -> Result<PackageReport, String> {
    let PackageInputs {
        spec,
        out_dir,
        stage,
        cargo_binary,
        tar_binary,
        release,
        target_triple,
        epoch,
    } = inputs;
    if stage.exists() {
        return Err(format!(
            "refusing occupied stage dir {} (concurrent package?)",
            stage.display()
        ));
    }
    std::fs::create_dir_all(stage)
        .map_err(|error| format!("cannot stage in {}: {error}", stage.display()))?;
    // Manifest files, hash-verified: anything that drifted since the
    // derivation fails here instead of shipping a lying bundle.
    for file in &spec.files {
        let source = spec.project_dir.join(&file.path);
        let actual = install::sha256_hex(&source)
            .map_err(|error| format!("cannot hash {}: {error}", source.display()))?;
        if actual != file.sha256.to_ascii_lowercase() {
            return Err(format!(
                "{} changed since {} was derived; touch Cargo.toml to regenerate",
                source.display(),
                "wisp-plugin.json"
            ));
        }
        let destination = stage.join(&file.path);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot stage {}: {error}", parent.display()))?;
        }
        std::fs::copy(&source, &destination)
            .map_err(|error| format!("cannot stage {}: {error}", source.display()))?;
    }
    let manifest_bytes = std::fs::read(spec.project_dir.join("wisp-plugin.json"))
        .map_err(|error| format!("cannot read wisp-plugin.json: {error}"))?;
    std::fs::write(stage.join("wisp-plugin.json"), &manifest_bytes)
        .map_err(|error| format!("cannot stage manifest: {error}"))?;
    // Cargo flow: build, then place the binary where the manifest
    // says the entry is (`bin/<binary>`).
    if let Some(binary) = spec.cargo_binary.as_ref() {
        // Cargo names the profile `dev` but the directory `debug`.
        let (profile, dir) = if release {
            ("release", "release")
        } else {
            ("dev", "debug")
        };
        let mut build = std::process::Command::new(cargo_binary);
        build
            .arg("build")
            .arg("--locked")
            .arg("--offline")
            .arg("--profile")
            .arg(profile)
            .current_dir(&spec.project_dir);
        let output = build
            .output()
            .map_err(|error| format!("cannot run {}: {error}", cargo_binary.display()))?;
        if !output.status.success() {
            let tail = String::from_utf8_lossy(&output.stderr);
            return Err(format!("cargo build failed:\n{}", tail_lines(&tail, 15)));
        }
        let built = spec.project_dir.join("target").join(dir).join(binary);
        if !built.is_file() {
            return Err(format!(
                "build succeeded but {} is missing",
                built.display()
            ));
        }
        let destination = stage.join("bin").join(binary);
        std::fs::create_dir_all(destination.parent().unwrap_or(stage))
            .map_err(|error| format!("cannot stage bin: {error}"))?;
        std::fs::copy(&built, &destination)
            .map_err(|error| format!("cannot stage binary: {error}"))?;
    }
    let triple = target_triple
        .map(str::to_string)
        .unwrap_or_else(detect_target_triple);
    if !valid_target_component(&triple) {
        return Err("target triple must be a safe ASCII component".to_string());
    }
    let bundle_name = format!("{}-{}-{}.tar.gz", spec.name, spec.version, triple);
    let bundle = out_dir.join(&bundle_name);
    let mtime_epoch = epoch
        .or_else(|| {
            std::env::var("SOURCE_DATE_EPOCH")
                .ok()
                .and_then(|value| value.parse().ok())
        })
        .or_else(|| {
            spec.project_dir
                .join("Cargo.lock")
                .metadata()
                .ok()?
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|duty| duty.as_secs())
        });
    // GNU tar gives deterministic archives; elsewhere fall back to
    // plain tar and say so (determinism is reported, never implied).
    let (deterministic, tar_status) = if tar_is_gnu(tar_binary) {
        let mut command = std::process::Command::new(tar_binary);
        command.arg("--sort=name").arg("--owner=0").arg("--group=0");
        if let Some(epoch) = mtime_epoch {
            command.arg(format!("--mtime=@{epoch}"));
        }
        command
            .arg("-czf")
            .arg(&bundle)
            .arg("-C")
            .arg(stage)
            .arg(".")
            .status()
            .map(|status| (true, status))
            .unwrap_or((false, empty_status()))
    } else {
        let status = std::process::Command::new(tar_binary)
            .arg("-czf")
            .arg(&bundle)
            .arg("-C")
            .arg(stage)
            .arg(".")
            .status()
            .unwrap_or_else(|_| empty_status());
        (false, status)
    };
    if !tar_status.success() {
        return Err(format!(
            "tar failed packing {} (nonzero exit)",
            stage.display()
        ));
    }
    let sha256 =
        install::sha256_hex(&bundle).map_err(|error| format!("cannot hash bundle: {error}"))?;
    std::fs::write(
        out_dir.join(format!("{bundle_name}.sha256")),
        format!("{sha256}  {bundle_name}\n"),
    )
    .map_err(|error| format!("cannot write checksum sidecar: {error}"))?;
    Ok(PackageReport {
        bundle,
        sha256,
        files: spec.files.len() + 1,
        deterministic,
    })
}

/// Best-effort host triple via `rustc -vV`; never fails packaging.
fn valid_target_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn detect_target_triple() -> String {
    std::process::Command::new("rustc")
        .arg("-vV")
        .output()
        .ok()
        .and_then(|output| {
            String::from_utf8(output.stdout)
                .ok()?
                .lines()
                .find_map(|line| line.strip_prefix("host: ").map(str::to_string))
        })
        .unwrap_or_else(|| "unknown-target".to_string())
}

/// True when `tar --version` reports GNU (deterministic flags safe).
fn tar_is_gnu(tar_binary: &Path) -> bool {
    std::process::Command::new(tar_binary)
        .arg("--version")
        .output()
        .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("GNU tar"))
}

#[cfg(unix)]
fn empty_status() -> std::process::ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    std::process::ExitStatus::from_raw(1)
}

#[cfg(not(unix))]
fn empty_status() -> std::process::ExitStatus {
    // Nonzero by construction: only reached when tar failed to spawn.
    std::process::Command::new("false")
        .status()
        .expect("false runs")
}

/// Embedded default loadout bundle: byte-identical with
/// `dist/loadout/default.json` (see the sync test below).
const LOADOUT_MANIFEST: &str = include_str!("../../../dist/loadout/default.json");

/// One named loadout member: a version-pinned first-party plugin.
/// `kind` is `"library"` (a crate the `wisp` binary links; not
/// replaceable through the protocol) or `"subprocess"` (a spawned
/// binary speaking protocol v0 — the same ABI third-party plugins
/// use).
pub struct LoadoutMember {
    pub name: String,
    pub crate_name: String,
    pub version: String,
    pub kind: String,
    pub binary: Option<String>,
    pub args: Vec<String>,
    pub methods: Vec<String>,
}

/// The parsed default loadout bundle.
pub struct Loadout {
    pub bundle: String,
    pub abi: String,
    pub members: Vec<LoadoutMember>,
}

fn loadout_string(value: &provider::JVal, key: &str) -> Result<String, String> {
    value
        .get(key)
        .and_then(provider::JVal::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("loadout member missing string field `{key}`"))
}

fn loadout_strings(value: &provider::JVal, key: &str) -> Result<Vec<String>, String> {
    let Some(list) = value.get(key) else {
        return Ok(Vec::new());
    };
    let provider::JVal::Arr(items) = list else {
        return Err(format!("loadout field `{key}` must be an array"));
    };
    items
        .iter()
        .map(|item| {
            item.as_str()
                .map(str::to_string)
                .ok_or_else(|| format!("loadout field `{key}` must hold strings"))
        })
        .collect()
}

fn loadout_member(value: &provider::JVal) -> Result<LoadoutMember, String> {
    let kind = loadout_string(value, "kind")?;
    if kind != "library" && kind != "subprocess" {
        return Err(format!("loadout member has unknown kind `{kind}`"));
    }
    let binary = match value.get("binary") {
        None => None,
        Some(raw) => Some(
            raw.as_str()
                .map(str::to_string)
                .ok_or_else(|| "loadout `binary` must be a string".to_string())?,
        ),
    };
    if kind == "subprocess" && binary.is_none() {
        return Err("loadout subprocess member missing `binary`".to_string());
    }
    Ok(LoadoutMember {
        name: loadout_string(value, "name")?,
        crate_name: loadout_string(value, "crate")?,
        version: loadout_string(value, "version")?,
        kind,
        binary,
        args: loadout_strings(value, "args")?,
        methods: loadout_strings(value, "methods")?,
    })
}

/// Parses the embedded default loadout bundle. Unknown trailing
/// fields are ignored; missing or mistyped loadout fields fail.
pub fn load_default_loadout() -> Result<Loadout, String> {
    let value =
        provider::parse_json(LOADOUT_MANIFEST.as_bytes()).map_err(|error| error.to_string())?;
    let bundle = value
        .get("bundle")
        .and_then(provider::JVal::as_str)
        .map(str::to_string)
        .ok_or_else(|| "loadout missing string field `bundle`".to_string())?;
    let abi = value
        .get("abi")
        .and_then(provider::JVal::as_str)
        .map(str::to_string)
        .ok_or_else(|| "loadout missing string field `abi`".to_string())?;
    let members = match value.get("members") {
        Some(provider::JVal::Arr(items)) => items
            .iter()
            .map(loadout_member)
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err("loadout missing `members` array".to_string()),
    };
    if members.is_empty() {
        return Err("loadout names no members".to_string());
    }
    Ok(Loadout {
        bundle,
        abi,
        members,
    })
}

/// Locates a loadout binary next to the running `wisp` executable:
/// first beside it (packaged layout), then one level up (the
/// `target/debug/deps` test layout). The host never searches PATH.
pub fn resolve_loadout_binary(binary: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let beside = dir.join(binary);
    if beside.is_file() {
        return Some(beside);
    }
    let up = dir.parent()?.join(binary);
    if up.is_file() {
        return Some(up);
    }
    None
}

/// Renders the default loadout with resolved binary paths.
/// `Ok` carries the table when every subprocess member resolves;
/// `Err` carries the same table with `MISSING` markers for the
/// caller to report.
pub fn loadout_report() -> Result<String, String> {
    let loadout = load_default_loadout()?;
    let mut missing = 0;
    let mut out = format!("{} loadout (abi {}):\n", loadout.bundle, loadout.abi);
    for member in &loadout.members {
        if member.kind == "library" {
            out.push_str(&format!(
                "  {} {} {} (library, linked)\n",
                member.name, member.crate_name, member.version
            ));
            continue;
        }
        let binary = member.binary.as_deref().unwrap_or("?");
        let argv = if member.args.is_empty() {
            "(none)".to_string()
        } else {
            member.args.join(" ")
        };
        let calls = member.methods.join(", ");
        match resolve_loadout_binary(binary) {
            Some(path) => {
                out.push_str(&format!(
                    "  {} {} {} -> {}\n    argv: {argv}; calls: {calls}\n",
                    member.name,
                    member.crate_name,
                    member.version,
                    path.display()
                ));
            }
            None => {
                missing += 1;
                out.push_str(&format!(
                    "  {} {} {} -> MISSING (expected beside the wisp binary)\n    argv: {argv}; calls: {calls}\n",
                    member.name, member.crate_name, member.version
                ));
            }
        }
    }
    if missing > 0 {
        return Err(out);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template_path(rel: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../templates/plugin-rust")
            .join(rel)
    }

    #[test]
    fn embedded_template_matches_template_files() {
        for (embedded, rel) in [
            (TEMPLATE_SDK, "src/sdk.rs"),
            (TEMPLATE_MAIN, "src/main.rs"),
            (TEMPLATE_CARGO, "Cargo.toml"),
            (TEMPLATE_TOOLCHAIN, "rust-toolchain.toml"),
            (TEMPLATE_README, "README.md"),
            (TEMPLATE_TEST_SH, "test.sh"),
        ] {
            let on_disk =
                std::fs::read_to_string(template_path(rel)).expect("template file readable");
            assert_eq!(embedded, on_disk, "embedded {rel} drifted from templates/");
        }
    }

    #[test]
    fn embedded_loadout_matches_dist_manifest() {
        let on_disk = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../dist/loadout/default.json"),
        )
        .expect("loadout manifest readable");
        assert_eq!(LOADOUT_MANIFEST, on_disk, "embedded loadout drifted");
    }

    #[test]
    fn default_loadout_pins_workspace_members() {
        let loadout = load_default_loadout().expect("loadout parses");
        assert_eq!(loadout.bundle, "default");
        assert_eq!(loadout.abi, "v0");
        let names: Vec<&str> = loadout
            .members
            .iter()
            .map(|member| member.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["core", "fs", "bash", "git", "provider", "skills"],
            "{names:?}"
        );
        // Every pin tracks the workspace release line: a drifted pin
        // ships a bundle the tree cannot reproduce.
        for member in &loadout.members {
            assert_eq!(
                member.version,
                env!("CARGO_PKG_VERSION"),
                "member {} drifts",
                member.name
            );
        }
        let subprocess: Vec<&LoadoutMember> = loadout
            .members
            .iter()
            .filter(|member| member.kind == "subprocess")
            .collect();
        assert_eq!(subprocess.len(), 3, "fs, bash, git stay subprocess");
        for member in subprocess {
            assert!(member.binary.is_some(), "{} names a binary", member.name);
            assert!(!member.methods.is_empty(), "{} names its ABI", member.name);
        }
    }

    #[test]
    fn package_target_component_rejects_path_syntax() {
        assert!(valid_target_component("x86_64-unknown-linux-gnu"));
        assert!(!valid_target_component("../outside"));
        assert!(!valid_target_component("x/y"));
        assert!(!valid_target_component(""));
    }

    /// Name and version reach the stage path and bundle file name, so they
    /// are held to the same component rule as the target triple.
    #[test]
    fn manifest_name_and_version_reject_path_syntax() {
        for value in ["../escape", "a/b", "..", ".", "", "na me"] {
            assert!(
                !valid_target_component(value),
                "{value:?} must be rejected as a manifest field"
            );
        }
        for value in ["my-plugin", "eve_fs", "0.1.0", "v1.2.3-rc1"] {
            assert!(
                valid_target_component(value),
                "{value:?} is a legitimate manifest field"
            );
        }
    }

    #[test]
    fn loadout_binary_resolution_rejects_unknown() {
        assert!(resolve_loadout_binary("wisp-no-such-member-xyz").is_none());
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("wisp-plugin-test-{}-{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn scaffold_writes_renamed_standalone_crate() {
        let dest = scratch("scaffold");
        let written = scaffold_lang(&dest, "my-tool", PluginLang::Rust).expect("scaffolds");
        assert_eq!(written.len(), 7);
        let lock = std::fs::read_to_string(dest.join("Cargo.lock")).expect("lockfile");
        assert!(lock.contains("name = \"my-tool\""), "{lock}");
        assert!(!lock.contains(TEMPLATE_PACKAGE));
        let cargo = std::fs::read_to_string(dest.join("Cargo.toml")).expect("manifest");
        assert!(cargo.contains("name = \"my-tool\""), "{cargo}");
        assert!(!cargo.contains(TEMPLATE_PACKAGE));
        // Zero-dependency claim preserved.
        assert!(!cargo.contains("[dependencies]"), "{cargo}");
        let sdk = std::fs::read_to_string(dest.join("src/sdk.rs")).expect("sdk");
        assert_eq!(sdk, TEMPLATE_SDK);
    }

    #[test]
    fn embedded_typescript_and_python_templates_match_files() {
        let ts_root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../templates/plugin-typescript");
        for (embedded, rel) in [
            (TS_SDK, "wisp_sdk.mjs"),
            (TS_PLUGIN, "plugin.mjs"),
            (TS_TEST_SDK, "test_wisp_sdk.mjs"),
            (TS_PACKAGE_JSON, "package.json"),
            (TS_README, "README.md"),
            (TS_TEST_SH, "test.sh"),
        ] {
            let on_disk =
                std::fs::read_to_string(ts_root.join(rel)).expect("template file readable");
            assert_eq!(embedded, on_disk, "embedded {rel} drifted from templates/");
        }
        let py_root =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../templates/plugin-python");
        for (embedded, rel) in [
            (PY_SDK, "wisp_sdk.py"),
            (PY_PLUGIN, "plugin.py"),
            (PY_TEST_SDK, "test_wisp_sdk.py"),
            (PY_README, "README.md"),
            (PY_TEST_SH, "test.sh"),
        ] {
            let on_disk =
                std::fs::read_to_string(py_root.join(rel)).expect("template file readable");
            assert_eq!(embedded, on_disk, "embedded {rel} drifted from templates/");
        }
    }

    #[test]
    fn scaffold_lang_writes_typescript_and_python_starters() {
        let ts = scratch("scaffold-ts");
        let written = scaffold_lang(&ts, "my-ts-tool", PluginLang::TypeScript).expect("scaffolds");
        assert_eq!(written.len(), 6);
        let package = std::fs::read_to_string(ts.join("package.json")).expect("manifest");
        assert!(package.contains("\"my-ts-tool\""), "{package}");
        assert!(!package.contains(TS_PACKAGE));
        let sdk = std::fs::read_to_string(ts.join("wisp_sdk.mjs")).expect("sdk");
        assert_eq!(sdk, TS_SDK);
        assert!(ts.join("plugin.mjs").is_file());
        assert!(ts.join("test_wisp_sdk.mjs").is_file());

        let py = scratch("scaffold-py");
        let written = scaffold_lang(&py, "my-py-tool", PluginLang::Python).expect("scaffolds");
        assert_eq!(written.len(), 5);
        let plugin = std::fs::read_to_string(py.join("plugin.py")).expect("plugin");
        assert_eq!(plugin, PY_PLUGIN);
        let sdk = std::fs::read_to_string(py.join("wisp_sdk.py")).expect("sdk");
        assert_eq!(sdk, PY_SDK);

        // Name validation and occupancy apply to every language.
        assert!(scaffold_lang(&ts, "Bad Name", PluginLang::TypeScript).is_err());
        assert!(scaffold_lang(&py, "my-py-tool", PluginLang::Python).is_err());
        let _ = std::fs::remove_dir_all(&ts);
        let _ = std::fs::remove_dir_all(&py);
    }

    #[test]
    fn plugin_lang_parses_and_rejects() {
        assert_eq!(PluginLang::parse("rust").expect("rust"), PluginLang::Rust);
        assert_eq!(
            PluginLang::parse("typescript").expect("typescript"),
            PluginLang::TypeScript
        );
        assert_eq!(PluginLang::parse("ts").expect("ts"), PluginLang::TypeScript);
        assert_eq!(
            PluginLang::parse("python").expect("python"),
            PluginLang::Python
        );
        assert_eq!(PluginLang::parse("py").expect("py"), PluginLang::Python);
        assert!(PluginLang::parse("wasm").is_err());
        assert!(PluginLang::parse("").is_err());
    }

    #[test]
    fn dev_once_runs_fresh_scaffolds_green() {
        for (tag, lang) in [
            ("dev-rs", PluginLang::Rust),
            ("dev-ts", PluginLang::TypeScript),
            ("dev-py", PluginLang::Python),
        ] {
            let dest = scratch(tag);
            scaffold_lang(&dest, "echo-tool", lang).expect("scaffolds");
            let report = dev_once(&dest);
            assert!(
                report.ok(),
                "{tag:?} scaffold goes green: build={} conformance={}\nbuild log:\n{}\nconformance:\n{}",
                report.build_ok,
                report.conformance_ok,
                report.build_log,
                report.conformance
            );
            let _ = std::fs::remove_dir_all(&dest);
        }
    }

    #[test]
    fn dev_once_refuses_a_dir_with_no_scaffold_markers() {
        let dest = scratch("dev-bare");
        std::fs::create_dir_all(&dest).expect("mkdir");
        let report = dev_once(&dest);
        assert!(!report.ok());
        assert!(!report.build_ok);
        assert!(report.build_log.contains("not a scaffolded plugin dir"));
        let _ = std::fs::remove_dir_all(&dest);
    }

    #[test]
    fn scaffold_rejects_bad_names_and_occupied_dirs() {
        for bad in [
            "",
            "Bad Name",
            "-lead",
            "trail-",
            "a--b",
            "has.dot",
            "under_score",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_name(&"x".repeat(65)).is_err());
        assert!(validate_name("a").is_ok());
        assert!(validate_name("my-tool-2").is_ok());

        let dest = scratch("occupied");
        std::fs::create_dir_all(&dest).expect("mkdir");
        std::fs::write(dest.join("existing.txt"), "mine").expect("seed");
        assert!(scaffold_lang(&dest, "my-tool", PluginLang::Rust).is_err());
        assert!(!dest.join("Cargo.toml").exists());
        let _ = std::fs::remove_dir_all(&dest);
    }

    #[test]
    fn dev_once_reports_build_failure_offline() {
        let dest = scratch("dev-fail");
        std::fs::create_dir_all(&dest).expect("mkdir");
        std::fs::write(dest.join("Cargo.toml"), "not a manifest {{{").expect("seed");
        let report = dev_once(&dest);
        assert!(!report.ok());
        assert!(!report.build_ok);
        assert!(!report.build_log.is_empty());
        let _ = std::fs::remove_dir_all(&dest);
    }

    #[test]
    fn snapshot_notices_new_and_changed_files() {
        let dest = scratch("snapshot");
        std::fs::create_dir_all(&dest).expect("mkdir");
        let before = snapshot(&dest);
        std::fs::write(dest.join("a.txt"), "one").expect("seed");
        let after = snapshot(&dest);
        assert!(after.len() > before.len());
        assert_eq!(snapshot(&dest), after);
        let _ = std::fs::remove_dir_all(&dest);
    }

    #[test]
    fn transcript_render_is_exact() {
        let events = vec![
            TraceEvent {
                at_ms: 3,
                inbound: true,
                line: "{\"id\":\"h1\"}".to_string(),
            },
            TraceEvent {
                at_ms: 12,
                inbound: false,
                line: "{\"id\":\"h1\",\"result\":{}}".to_string(),
            },
        ];
        assert_eq!(
            render_transcript(&events),
            "T+     3ms C>P {\"id\":\"h1\"}\nT+    12ms P>C {\"id\":\"h1\",\"result\":{}}\n"
        );
        assert_eq!(render_transcript(&[]), "");
    }

    /// Live loopback through `cat`: every frame must come back.
    /// Unix-only (Linux-first sequencing per the backlog portability
    /// table); `cat` + `sleep` are coreutils givens there.
    #[cfg(unix)]
    #[test]
    fn trace_round_trips_through_cat() {
        let frames = vec!["{\"id\":\"h1\"}".to_string(), "{\"id\":\"c1\"}".to_string()];
        let (events, outcome) =
            run_trace(Path::new("cat"), &[], &frames, Duration::from_secs(10)).expect("cat traces");
        assert_eq!(outcome, TraceOutcome::Clean(0));
        let inbound: Vec<&str> = events
            .iter()
            .filter(|e| e.inbound)
            .map(|e| e.line.as_str())
            .collect();
        let outbound: Vec<&str> = events
            .iter()
            .filter(|e| !e.inbound)
            .map(|e| e.line.as_str())
            .collect();
        assert_eq!(inbound, vec!["{\"id\":\"h1\"}", "{\"id\":\"c1\"}"]);
        assert_eq!(outbound, inbound);
    }

    #[test]
    fn tool_binary_resolution_is_explicit() {
        // Absolute paths pass through untouched.
        assert_eq!(
            resolve_tool_binary("/bin/sh").expect("absolute"),
            Path::new("/bin/sh")
        );
        // Relative paths with separators are refused, never searched.
        assert!(resolve_tool_binary("./tool").is_err());
        assert!(resolve_tool_binary("sub/dir/tool").is_err());
        // Missing bare names fail loudly.
        assert!(resolve_tool_binary("wisp-no-such-binary-xyz").is_err());
        // A bare name found on PATH resolves to a file.
        if std::env::var_os("PATH").is_some() {
            // `sh` is a shell given on every supported platform gate.
            if let Ok(path) = resolve_tool_binary("sh") {
                assert!(path.is_absolute());
                assert!(path.is_file());
            }
        }
    }

    /// File-flow packaging: stage, tar, checksum, and prove the
    /// archive round-trips. Unix-only: needs `tar` and `sh`.
    #[cfg(unix)]
    #[test]
    fn package_file_flow_round_trips() {
        use std::process::Command;
        let root = scratch("package");
        let project = root.join("proj");
        std::fs::create_dir_all(&project).expect("project");
        std::fs::write(
            project.join("Cargo.toml"),
            "[package]\nname = \"pack-me\"\nversion = \"0.1.0\"\n\n[package.metadata.wisp]\nentry = \"run.sh\"\nfiles = [\"run.sh\"]\n",
        )
        .expect("manifest source");
        std::fs::write(project.join("run.sh"), "#!/bin/sh\necho packed\n").expect("script");
        // `scratch` is already absolute; canonicalize for symlinked
        // temp dirs (macOS /tmp) so every path below is absolute.
        let project_abs = canonical_source_dir(project.to_str().expect("utf8")).expect("abs");
        let out = root.join("out");
        let tar = resolve_tool_binary("tar").expect("tar on PATH");
        let cargo = resolve_tool_binary("cargo").expect("cargo on PATH");
        let package = |out: &Path| {
            package_plugin(
                &project_abs,
                out,
                &cargo,
                &tar,
                false,
                Some("test-triple"),
                Some(0),
            )
        };
        let first = package(&out).expect("packages");
        assert!(first.deterministic);
        assert_eq!(first.files, 2);
        assert!(first.bundle.is_file());
        assert_eq!(
            first.bundle.file_name().and_then(|name| name.to_str()),
            Some("pack-me-0.1.0-test-triple.tar.gz")
        );
        // Deterministic: same inputs, same epoch, same bytes.
        let second = package(&out).expect("repackages");
        assert_eq!(first.sha256, second.sha256);
        // Sidecar matches coreutils format; archive lists the entry.
        let sidecar = std::fs::read_to_string(out.join("pack-me-0.1.0-test-triple.tar.gz.sha256"))
            .expect("sidecar");
        assert!(sidecar.starts_with(&first.sha256), "{sidecar}");
        let listing = Command::new(&tar)
            .arg("-tzf")
            .arg(&first.bundle)
            .output()
            .expect("tar lists");
        let listing = String::from_utf8_lossy(&listing.stdout);
        assert!(listing.contains("wisp-plugin.json"), "{listing}");
        assert!(listing.contains("run.sh"), "{listing}");
        // Drifted files fail instead of shipping a lying bundle.
        std::fs::write(project.join("run.sh"), "#!/bin/sh\necho drifted\n").expect("drift");
        assert!(package(&root.join("out2")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn source_dir_canonicalization_rejects_missing() {
        assert!(canonical_source_dir("/wisp-no-such-dir-xyz").is_err());
        let dir = scratch("canonical");
        std::fs::create_dir_all(&dir).expect("mkdir");
        assert!(canonical_source_dir(dir.to_str().expect("utf8")).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn trace_timeout_kills_a_silent_child() {
        let (events, outcome) = run_trace(
            Path::new("sleep"),
            &["30".to_string()],
            &[],
            Duration::from_secs(2),
        )
        .expect("sleep traces");
        assert_eq!(outcome, TraceOutcome::Timeout);
        assert!(events.is_empty());
    }
}
