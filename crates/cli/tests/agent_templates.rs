//! Starter agent templates through the shipped binary: each template is
//! copied to a clean temporary directory (never mutating the repo copy)
//! and validated with the CLI's own read-only list verbs plus a piped
//! `wisp chat` session that runs the real `AgentIndex`, hook
//! declaration, schedule, skill, memory-slot, and connection loaders.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let attempt = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wisp-agent-template-{tag}-{}-{attempt}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        Scratch { dir }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn templates_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("templates")
}

fn copy_dir(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("copy root");
    for entry in std::fs::read_dir(src).expect("read template") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name();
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

fn stage(scratch: &Scratch, template: &str) -> PathBuf {
    let project = scratch.dir.join("project");
    copy_dir(&templates_root().join(template), &project);
    project
}

fn run(cwd: &Path, home: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(wisp())
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.env"))
        .env("WISP_TRUST_FILE", home.join("trust.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            home.join("missing-project-config"),
        )
        .output()
        .expect("wisp runs");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn chat(scratch: &Scratch, project: &Path, home: &Path, lines: &str) -> (String, String) {
    let root = scratch.dir.join("sess");
    let mut child = Command::new(wisp())
        .args(["chat", root.to_str().expect("root")])
        .current_dir(project)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.env"))
        .env("WISP_TRUST_FILE", home.join("trust.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            home.join("missing-project-config"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp chat runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(lines.as_bytes())
        .expect("lines write");
    let output = child.wait_with_output().expect("wisp waits");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn assert_list_verbs(project: &Path, home: &Path, hook: &str, schedule: &str) {
    let (ok, out, err) = run(
        project,
        home,
        &[
            "hooks",
            "list",
            project.to_str().expect("project"),
            "--json",
        ],
    );
    assert!(ok, "hooks list succeeds: {out}{err}");
    assert!(out.contains("\"invalid\":[]"), "hooks all valid: {out}");
    assert!(out.contains(&format!("\"name\":\"{hook}\"")), "{out}");

    let (ok, out, err) = run(
        project,
        home,
        &[
            "schedules",
            "list",
            project.to_str().expect("project"),
            "--json",
        ],
    );
    assert!(ok, "schedules list succeeds: {out}{err}");
    assert!(out.contains("\"invalid\":[]"), "schedules all valid: {out}");
    assert!(out.contains(&format!("\"name\":\"{schedule}\"")), "{out}");

    let skills_root = project.join(".wisp-chat").join("skills");
    let (ok, out, err) = run(
        project,
        home,
        &["skills", "list", skills_root.to_str().expect("skills")],
    );
    assert!(ok, "skills list succeeds: {out}{err}");
    assert!(out.contains("project-context"), "skill listed: {out}");
}

#[test]
fn agent_minimal_template_lists_and_opens_cleanly() {
    let scratch = Scratch::new("minimal");
    let project = stage(&scratch, "agent-minimal");
    let home = scratch.dir.join("home");
    std::fs::create_dir_all(&home).expect("home");

    assert_list_verbs(&project, &home, "project-notes", "daily-summary");

    let (out, err) = chat(
        &scratch,
        &project,
        &home,
        "/agents assistant\n/tools\n/quit\n",
    );
    let text = format!("{out}{err}");
    assert!(
        text.contains("agent set to assistant"),
        "agent brief validates and selects: {text}"
    );
    assert!(
        text.contains("project__save_memory"),
        "the memory slot binds its provider tools: {text}"
    );
    assert!(
        !text.contains("invalid:") && !text.contains("unknown agent"),
        "no agent or project asset is refused: {text}"
    );
    assert!(
        !text.contains("memory slots disabled"),
        "memory slot loads: {text}"
    );
    assert!(
        text.contains("hooks: declared hooks loaded: none enabled"),
        "disabled hook declaration is reported without binding: {text}"
    );
}

#[test]
fn agent_coding_template_lists_and_opens_cleanly() {
    let scratch = Scratch::new("coding");
    let project = stage(&scratch, "agent-coding");
    let home = scratch.dir.join("home");
    std::fs::create_dir_all(&home).expect("home");

    assert_list_verbs(&project, &home, "turn-audit", "nightly-release-notes");

    let (out, err) = chat(
        &scratch,
        &project,
        &home,
        "/agents coder\n/agents reviewer\n/agents researcher\n/tools\n/quit\n",
    );
    let text = format!("{out}{err}");
    assert!(
        text.contains("agent set to coder"),
        "coder validates and selects: {text}"
    );
    assert!(
        text.contains("agent set to reviewer"),
        "reviewer validates and selects: {text}"
    );
    assert!(
        text.contains("agent `researcher` is a declared specialist"),
        "researcher parses as a declared specialist: {text}"
    );
    assert!(
        !text.contains("invalid:") && !text.contains("unknown agent"),
        "no agent or project asset is refused: {text}"
    );
    assert!(
        !text.contains("memory slots disabled"),
        "memory slot loads: {text}"
    );
    assert!(
        text.contains("example__status"),
        "the local-spec connection exposes its mapped tool: {text}"
    );
    assert!(
        text.contains("project__save_memory"),
        "the memory slot binds its provider tools: {text}"
    );
}
