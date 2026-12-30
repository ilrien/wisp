//! Agent Skills standard interop proof: a skill written for another
//! Agent Skills client (agentskills.io/specification) loads unchanged in
//! wisp, optional and unknown frontmatter fields are tolerated, and
//! malformed documents are refused with their path and reason.

use skills::{
    parse_skill_dir, InstallOptions, SkillCatalog, SkillError, SkillInstaller, SKILL_FILE,
};
use std::path::{Path, PathBuf};

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("agent-skills")
}

fn temp(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "wisp-agent-skills-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("scratch");
    path
}

fn write_skill(root: &Path, name: &str, contents: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).expect("skill dir");
    std::fs::write(dir.join(SKILL_FILE), contents).expect("skill manifest");
    dir
}

/// The canonical `pdf-processing` example from the published Agent Skills
/// specification: name, description, license, and a metadata map, plus
/// optional scripts/ and references/ resources. It parses, discovers, and
/// installs into a wisp skills root without any conversion.
#[test]
fn canonical_agent_skill_fixture_loads_unchanged() {
    let fixture_root = fixture_root();
    let fixture = fixture_root.join("pdf-processing");
    let skill = parse_skill_dir(&fixture).expect("agent skills fixture parses");
    assert_eq!(skill.manifest.name, "pdf-processing");
    assert_eq!(
        skill.manifest.description,
        "Extract PDF text, fill forms, merge files. Use when handling PDFs."
    );
    assert!(skill.instructions.contains("# PDF Processing"));
    assert!(skill.tools.is_empty());
    assert!(skill.manifest.allowed_tools.is_empty());

    let report = SkillCatalog::discover(&[fixture_root.as_path()]).expect("discovery");
    assert!(report.malformed.is_empty(), "{:?}", report.malformed);
    assert_eq!(report.index.names(), vec!["pdf-processing"]);

    let install_root = temp("install");
    let installed = SkillInstaller::new(&install_root)
        .install_local(&fixture, InstallOptions::default())
        .expect("standard skill installs unchanged");
    assert_eq!(installed.name, "pdf-processing");
    assert_eq!(
        SkillCatalog::discover(&[install_root.as_path()])
            .expect("discovery after install")
            .index
            .names(),
        vec!["pdf-processing"]
    );
    assert!(install_root
        .join("pdf-processing")
        .join("scripts")
        .join("extract.py")
        .is_file());
    assert!(install_root
        .join("pdf-processing")
        .join("references")
        .join("FORMS.md")
        .is_file());
}

/// Optional standard fields (`license`, `compatibility`, `metadata`,
/// space-separated `allowed-tools`) and unknown fields are tolerated rather
/// than refused; a folded description scalar joins into one line.
#[test]
fn standard_optional_and_unknown_fields_are_tolerated() {
    let root = temp("optional");
    let dir = write_skill(
        &root,
        "code-review",
        "---\nname: code-review\ndescription: >-\n  Review code using the\n  team checklist.\nlicense: MIT\ncompatibility: Requires git and jq\nallowed-tools: Bash(git:*) Bash(jq:*) Read\nmetadata:\n  author: example-org\n  version: \"1.0\"\ndeferred: true\nuser-invocable: false\n---\nReview the diff.\n",
    );
    let skill = parse_skill_dir(&dir).expect("standard optional fields parse");
    assert_eq!(
        skill.manifest.description,
        "Review code using the team checklist."
    );
    assert_eq!(
        skill.manifest.allowed_tools,
        vec!["Bash(git:*)", "Bash(jq:*)", "Read"]
    );
    assert!(skill.instructions.contains("Review the diff."));
}

/// Malformed standard documents fail cleanly with their path and reason, and
/// one bad document does not hide a valid neighbour.
#[test]
fn malformed_agent_skills_are_refused_without_hiding_valid_ones() {
    let root = temp("malformed");
    let missing = write_skill(
        &root,
        "missing-description",
        "---\nname: missing-description\n---\nBody.\n",
    );
    let bad_name = write_skill(
        &root,
        "bad-name",
        "---\nname: PDF-Processing\ndescription: Wrong case.\n---\nBody.\n",
    );
    let duplicate = write_skill(
        &root,
        "duplicate",
        "---\nname: duplicate\nname: duplicate\ndescription: Twice.\n---\nBody.\n",
    );
    let unclosed = write_skill(
        &root,
        "unclosed",
        "---\nname: unclosed\ndescription: No closing marker.\nBody.\n",
    );
    let empty_body = write_skill(
        &root,
        "empty-body",
        "---\nname: empty-body\ndescription: No instructions.\n---\n",
    );
    write_skill(
        &root,
        "valid",
        "---\nname: valid\ndescription: A valid neighbour.\n---\nDo the thing.\n",
    );

    assert!(matches!(
        parse_skill_dir(&missing),
        Err(SkillError::MissingField { field, .. }) if field == "description"
    ));
    assert!(matches!(
        parse_skill_dir(&bad_name),
        Err(SkillError::InvalidName { .. })
    ));
    assert!(matches!(
        parse_skill_dir(&duplicate),
        Err(SkillError::DuplicateField { field, .. }) if field == "name"
    ));
    assert!(matches!(
        parse_skill_dir(&unclosed),
        Err(SkillError::InvalidFrontmatter { .. })
    ));
    assert!(matches!(
        parse_skill_dir(&empty_body),
        Err(SkillError::InvalidFrontmatter { .. })
    ));
    let message = parse_skill_dir(&bad_name).unwrap_err().to_string();
    assert!(message.contains("bad-name"), "{message}");
    assert!(message.contains("invalid name"), "{message}");

    let report = SkillCatalog::discover(&[root.as_path()]).expect("discovery");
    assert_eq!(report.index.names(), vec!["valid"]);
    assert_eq!(report.malformed.len(), 5, "{:?}", report.malformed);
}
