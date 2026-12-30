//! Starter agent-template gate (EVE-47 sibling): every agent-facing
//! template is copied to a clean temporary directory and validated with
//! the same library parsers the CLI uses — `hooks::declaration`,
//! `schedules::file`, `memory::declaration`, `skills`, `mcps::openapi`,
//! and `commands::CommandIndex` for the agent-asset grammar. The full
//! `AgentIndex::validate` path (including `@specialist` parsing) is
//! exercised through the shipped binary by
//! `crates/cli/tests/agent_templates.rs`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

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
        "eve47-agent-{tag}-{}-{}-{seq}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos(),
    ));
    std::fs::create_dir_all(&root).expect("temp dir");
    root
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

fn stage(template: &str) -> PathBuf {
    let work = clean_dir(template);
    copy_dir(&templates_root().join(template), &work);
    work
}

/// Project templates must carry the project doc and one asset of each
/// kind, and every asset must parse with the shipped parser.
fn validate_project_template(template: &str, expect_connection: bool) {
    let work = stage(template);
    let agents_md = work.join("AGENTS.md");
    assert!(agents_md.is_file(), "{template}: AGENTS.md exists");
    assert!(
        !std::fs::read_to_string(&agents_md)
            .expect("AGENTS.md reads")
            .trim()
            .is_empty(),
        "{template}: AGENTS.md is non-empty"
    );

    let agent_dir = work.join(".wisp-chat").join("agents");
    let report =
        commands::CommandIndex::discover(&[agent_dir.as_path()]).expect("agent assets discover");
    assert!(
        report.malformed.is_empty(),
        "{template}: malformed agent assets: {:?}",
        report.malformed
    );
    assert!(report.collisions.is_empty(), "{template}: agent collisions");
    assert!(
        report.index.names().len() >= 1,
        "{template}: at least one agent brief ships"
    );

    let hooks = hooks::declaration::HookSet::discover(&work)
        .unwrap_or_else(|error| panic!("{template}: hook declarations parse: {error}"));
    assert!(
        hooks.hooks.len() >= 1,
        "{template}: at least one hook declaration ships"
    );
    assert!(
        hooks.hooks.iter().all(|hook| !hook.enabled),
        "{template}: unbound hook declarations stay disabled in the template"
    );

    let schedules = schedules::file::ScheduleSet::discover(&work)
        .unwrap_or_else(|error| panic!("{template}: schedules parse: {error}"));
    assert!(
        schedules.schedules.len() >= 1,
        "{template}: at least one schedule ships"
    );

    let slots = memory::declaration::SlotSet::discover(&work)
        .unwrap_or_else(|error| panic!("{template}: memory slots parse: {error}"));
    assert!(
        slots.len() >= 1,
        "{template}: at least one memory slot ships"
    );

    let skills_root = work.join(".wisp-chat").join("skills");
    let skills = skills::SkillCatalog::discover(&[skills_root.as_path()])
        .unwrap_or_else(|error| panic!("{template}: skills discover: {error}"));
    assert!(
        skills.malformed.is_empty(),
        "{template}: malformed skills: {:?}",
        skills.malformed
    );
    assert!(skills.collisions.is_empty(), "{template}: skill collisions");
    assert!(
        skills.index.get("project-context").is_some(),
        "{template}: project-context skill is discovered"
    );

    let connections_dir = work.join(".wisp-chat").join("connections");
    if expect_connection {
        let mut checked = 0usize;
        for entry in std::fs::read_dir(&connections_dir).expect("connections dir") {
            let path = entry.expect("entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let name = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .expect("connection name");
            // The local OpenAPI spec shares the `.json` extension; skip
            // documents that are specs rather than declarations.
            let text = std::fs::read_to_string(&path).expect("connection file reads");
            if text.contains("\"openapi\"") {
                continue;
            }
            let declaration = mcps::openapi::parse_declaration(name, &text)
                .unwrap_or_else(|error| panic!("{template}: {name} declaration: {error}"));
            let spec_bytes = match &declaration.spec {
                mcps::openapi::SpecSource::Path(relative) => {
                    std::fs::read(connections_dir.join(relative))
                        .unwrap_or_else(|error| panic!("{template}: spec {relative}: {error}"))
                }
                mcps::openapi::SpecSource::Url(_) => {
                    panic!("{template}: template connections ship a local spec_path, not a URL")
                }
            };
            let spec = mcps::openapi::parse_spec_text(name, &spec_bytes)
                .unwrap_or_else(|error| panic!("{template}: spec parses: {error}"));
            let connection = mcps::openapi::build_connection(name, &declaration, &spec)
                .unwrap_or_else(|error| panic!("{template}: connection builds: {error}"));
            assert!(
                !connection.operations.is_empty(),
                "{template}: {name} exposes at least one operation"
            );
            checked += 1;
        }
        assert!(checked >= 1, "{template}: connection declaration ships");
    } else {
        assert!(
            !connections_dir.exists(),
            "{template}: minimal template ships no connections"
        );
    }
}

#[test]
fn agent_minimal_template_parses_with_shipped_parsers() {
    validate_project_template("agent-minimal", false);
}

#[test]
fn agent_coding_template_parses_with_shipped_parsers() {
    validate_project_template("agent-coding", true);
}

#[test]
fn official_agent_skill_parses_with_shipped_skill_parser() {
    let work = stage("agent-skill");
    let skill = skills::parse_skill_dir(&work)
        .unwrap_or_else(|error| panic!("agent-skill manifest parses: {error}"));
    assert_eq!(skill.manifest.name, "wisp");
    assert!(!skill.instructions.trim().is_empty());
    assert!(
        skill.manifest.description.contains("Wisp project"),
        "the manifest description names its purpose: {}",
        skill.manifest.description
    );
}
