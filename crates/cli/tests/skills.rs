//! CLI proof for the local, offline skills install/catalog path.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

fn scratch() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "eve64-cli-skills-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("scratch");
    path
}

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_wisp"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("wisp runs")
}

#[test]
fn local_install_enters_the_cli_catalog_without_network() {
    let dir = scratch();
    let source = dir.join("hello-source");
    let install_root = dir.join("skills");
    std::fs::create_dir_all(&source).expect("source");
    std::fs::write(
        source.join("SKILL.md"),
        "---\nname: hello\ndescription: Local hello skill\ntools:\n  - greet\n---\nSay hello.\n",
    )
    .expect("manifest");

    let source_arg = source.to_str().expect("source path");
    let root_arg = install_root.to_str().expect("install path");
    let installed = run(&dir, &["skills", "install", source_arg, root_arg]);
    assert!(
        installed.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let stdout = String::from_utf8_lossy(&installed.stdout);
    assert!(stdout.contains("installed skill hello"), "{stdout}");
    assert!(stdout.contains("tool skill/hello/greet"), "{stdout}");

    let listed = run(&dir, &["skills", "list", root_arg]);
    assert!(
        listed.status.success(),
        "list failed: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("hello\tskill/hello/greet"),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );
}

/// The repo-local skills argv entry points answer to the project's
/// trust decision (RD-27): `/trust never` refuses `skills list` and
/// `skills run` for a root inside the project, exactly like the
/// session drops foreign docs. An explicit root outside the project
/// is the operator's own choice and is not project content.
#[test]
fn untrusted_project_refuses_repo_local_skills_argv() {
    let dir = scratch();
    let project = dir.join("project");
    std::fs::create_dir_all(&project).expect("project");
    let source = dir.join("hello-source");
    let root = project.join(".wisp-chat").join("skills");
    std::fs::create_dir_all(&source).expect("source");
    std::fs::write(
        source.join("SKILL.md"),
        "---\nname: hello\ndescription: Local hello skill\ntools:\n  - name: greet\n    description: Greet.\n    run: greet.sh\n---\nSay hello.\n",
    )
    .expect("manifest");
    std::fs::write(source.join("greet.sh"), "#!/bin/sh\necho SKILL-RAN-OK\n").expect("script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            source.join("greet.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("executable");
    }
    let root_arg = root.to_str().expect("root path");
    let installed = run(
        &dir,
        &["skills", "install", source.to_str().expect("src"), root_arg],
    );
    assert!(
        installed.status.success(),
        "install fails: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let trust = dir.join("trust-store");
    let key = std::fs::canonicalize(&project)
        .expect("project canonical")
        .display()
        .to_string();
    std::fs::write(&trust, format!("{key} = never\n")).expect("trust writes");

    let refused_list = run_env(&project, &trust, &["skills", "list", root_arg]);
    assert_eq!(
        refused_list.status.code(),
        Some(1),
        "list refuses under never"
    );
    assert!(
        String::from_utf8_lossy(&refused_list.stderr)
            .contains("project untrusted: skills disabled"),
        "{}",
        String::from_utf8_lossy(&refused_list.stderr)
    );
    let refused_run = run_env(
        &project,
        &trust,
        &["skills", "run", "hello", "greet", root_arg],
    );
    assert_eq!(
        refused_run.status.code(),
        Some(1),
        "run refuses under never"
    );
    assert!(
        String::from_utf8_lossy(&refused_run.stderr).contains("project untrusted: skills disabled"),
        "{}",
        String::from_utf8_lossy(&refused_run.stderr)
    );

    let outside = dir.join("outside-skills");
    std::fs::create_dir_all(&outside).expect("outside root");
    let outside_arg = outside.to_str().expect("outside path");
    let copied = run_env(
        &project,
        &trust,
        &[
            "skills",
            "install",
            source.to_str().expect("src"),
            outside_arg,
        ],
    );
    assert!(
        copied.status.success(),
        "install outside fails: {}",
        String::from_utf8_lossy(&copied.stderr)
    );
    let outside_run = run_env(
        &project,
        &trust,
        &["skills", "run", "hello", "greet", outside_arg],
    );
    assert!(
        outside_run.status.success(),
        "an explicit root outside the project runs even under never: {} {}",
        String::from_utf8_lossy(&outside_run.stdout),
        String::from_utf8_lossy(&outside_run.stderr)
    );
    assert!(
        String::from_utf8_lossy(&outside_run.stdout).contains("SKILL-RAN-OK"),
        "{}",
        String::from_utf8_lossy(&outside_run.stdout)
    );
}

/// `wisp skills run` checks policy before calling the tool (RD-27):
/// the operator's `policy.deny_tools` exact name refuses the call
/// headless, and the script never runs.
#[test]
fn configured_deny_refuses_skills_run_before_the_script() {
    let dir = scratch();
    let source = dir.join("hello-source");
    let root = dir.join("skills");
    std::fs::create_dir_all(&source).expect("source");
    std::fs::write(
        source.join("SKILL.md"),
        "---\nname: hello\ndescription: Local hello skill\ntools:\n  - name: greet\n    description: Greet.\n    run: greet.sh\n---\nSay hello.\n",
    )
    .expect("manifest");
    std::fs::write(source.join("greet.sh"), "#!/bin/sh\necho SKILL-RAN-OK\n").expect("script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            source.join("greet.sh"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("executable");
    }
    let root_arg = root.to_str().expect("root path");
    let installed = run(
        &dir,
        &["skills", "install", source.to_str().expect("src"), root_arg],
    );
    assert!(
        installed.status.success(),
        "install fails: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let config = dir.join("deny-config");
    std::fs::write(&config, "policy.deny_tools = skill/hello/greet\n").expect("config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).expect("private");
    }
    let denied = run_with_config(
        &dir,
        &config,
        &["skills", "run", "hello", "greet", root_arg],
    );
    assert_eq!(denied.status.code(), Some(1), "denied run fails");
    assert!(
        String::from_utf8_lossy(&denied.stderr).contains("DeniedByHardDeny"),
        "{}",
        String::from_utf8_lossy(&denied.stderr)
    );
    let allowed = run_env(
        &dir,
        &dir.join("missing-trust"),
        &["skills", "run", "hello", "greet", root_arg],
    );
    assert!(
        allowed.status.success(),
        "an undenied run still executes: {} {}",
        String::from_utf8_lossy(&allowed.stdout),
        String::from_utf8_lossy(&allowed.stderr)
    );
    assert!(
        String::from_utf8_lossy(&allowed.stdout).contains("SKILL-RAN-OK"),
        "{}",
        String::from_utf8_lossy(&allowed.stdout)
    );
}

/// A fresh project with no skills installed yet: `wisp skills list` names
/// its default root and exits 0 (the hint says how to add one), while an
/// explicit missing root stays a typo refusal. Installing into the default
/// root makes the same command list the skill with no extra arguments.
#[test]
fn default_skills_list_is_usable_on_a_fresh_project_and_explicit_missing_refuses() {
    let dir = scratch();
    let project = dir.join("fresh-project");
    std::fs::create_dir_all(&project).expect("project");
    let trust = dir.join("missing-trust");
    let empty = run_env(&project, &trust, &["skills", "list"]);
    assert!(
        empty.status.success(),
        "a fresh project lists zero skills: {}",
        String::from_utf8_lossy(&empty.stderr)
    );
    let hint = String::from_utf8_lossy(&empty.stderr);
    assert!(hint.contains(".wisp-chat/skills"), "{hint}");
    assert!(hint.contains("wisp skills install"), "{hint}");
    assert!(
        empty.stdout.is_empty(),
        "nothing is listed before an install"
    );
    assert!(
        !project.join(".wisp-chat").join("skills").exists(),
        "listing never creates the root as a side effect"
    );

    let explicit = run_env(&project, &trust, &["skills", "list", "typo-root"]);
    assert_eq!(explicit.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&explicit.stderr).contains("skill discovery failed"),
        "{}",
        String::from_utf8_lossy(&explicit.stderr)
    );

    let source = dir.join("hello-source");
    std::fs::create_dir_all(&source).expect("source");
    std::fs::write(
        source.join("SKILL.md"),
        "---\nname: hello\ndescription: Local hello skill\ntools:\n  - greet\n---\nSay hello.\n",
    )
    .expect("manifest");
    let installed = run_env(
        &project,
        &trust,
        &["skills", "install", source.to_str().expect("src")],
    );
    assert!(
        installed.status.success(),
        "install defaults to .wisp-chat/skills: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    assert!(
        String::from_utf8_lossy(&installed.stdout).contains("installed skill hello"),
        "{}",
        String::from_utf8_lossy(&installed.stdout)
    );
    let listed = run_env(&project, &trust, &["skills", "list"]);
    assert!(listed.status.success());
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("hello\tskill/hello/greet"),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );
    assert!(
        project
            .join(".wisp-chat")
            .join("skills")
            .join("hello")
            .join("SKILL.md")
            .is_file(),
        "the default install root is the project's .wisp-chat/skills"
    );
}

fn run_env(dir: &Path, trust: &Path, args: &[&str]) -> std::process::Output {
    std::fs::create_dir_all(dir.join("home")).ok();
    let mut command = Command::new(env!("CARGO_BIN_EXE_wisp"));
    command
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", dir.join("home"))
        .env("WISP_TRUST_FILE", trust)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = command.output().expect("wisp runs");
    output
}

fn run_with_config(dir: &Path, config: &Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wisp"));
    command
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", dir.join("home"))
        .env("WISP_CONFIG_FILE", config)
        .env("WISP_TRUST_FILE", dir.join("missing-trust"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = command.output().expect("wisp runs");
    output
}
