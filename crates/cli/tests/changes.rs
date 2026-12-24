//! Working-tree review through the real command surface.

use std::path::Path;
use std::process::{Command, Output};

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("missing-global-config"))
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
}

fn changes(project: &Path, session: &Path, query: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wisp"));
    command
        .current_dir(project)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", session.parent().unwrap())
        .env(
            "RUSTUP_HOME",
            std::env::var("RUSTUP_HOME").unwrap_or_else(|_| {
                format!("{}/.rustup", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env(
            "CARGO_HOME",
            std::env::var("CARGO_HOME").unwrap_or_else(|_| {
                format!("{}/.cargo", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "exec",
            "--session-root",
            session.to_str().unwrap(),
            "--",
            query,
        ])
        .output()
        .unwrap()
}

fn answer(project: &Path, session: &Path, query: &str) -> String {
    let output = changes(project, session, query);
    assert!(output.status.success(), "{query}: {output:?}");
    assert!(!output.stdout.contains(&0x1b));
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn repository_search_reports_worktree_lines_and_excludes_ignored_and_secret_files() {
    let dir = testsupport::scratch::scratch("wisp-find-files");
    let project = dir.join("project");
    let session = dir.join("session");
    std::fs::create_dir(&project).unwrap();
    git(&project, &["init", "--quiet"]);
    std::fs::write(project.join(".gitignore"), "generated/\n").unwrap();
    std::fs::write(project.join(".git/info/exclude"), "local-only.txt\n").unwrap();
    std::fs::create_dir(project.join("generated")).unwrap();
    for path in [
        "generated/output.txt",
        "local-only.txt",
        ".env",
        "tracked.txt",
    ] {
        std::fs::write(project.join(path), "needle  with space\n").unwrap();
    }
    git(&project, &["add", "tracked.txt"]);
    std::fs::write(project.join("tracked.txt"), "first\nneedle  with space\n").unwrap();
    std::fs::write(project.join("new file.txt"), "needle  with space\n").unwrap();
    std::fs::write(project.join("binary"), b"\0needle  with space\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("outside.txt"), project.join("link.txt")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(".env", project.join("alias.txt")).unwrap();
    std::fs::write(dir.join("outside.txt"), "needle  with space\n").unwrap();
    let index = std::fs::read(project.join(".git/index")).unwrap();
    let result = answer(&project, &session, "/find --files needle  with space");
    assert!(
        result.contains("tracked.txt:2: needle  with space"),
        "{result}"
    );
    assert!(
        result.contains("new file.txt:1: needle  with space"),
        "{result}"
    );
    for skipped in [
        "generated/output.txt:",
        "local-only.txt:",
        ".env:",
        "binary:",
        "link.txt:",
        "alias.txt:",
    ] {
        assert!(!result.contains(skipped), "{result}");
    }
    assert_eq!(std::fs::read(project.join(".git/index")).unwrap(), index);
}

#[test]
fn review_of_a_dirty_tree_keeps_the_index_and_working_files_intact() {
    let dir = testsupport::scratch::scratch("wisp-changes");
    let project = dir.join("project");
    let session = dir.join("session");
    std::fs::create_dir(&project).unwrap();
    git(&project, &["init", "--quiet"]);
    let note = project.join("note with spaces.txt");
    let binary = project.join("binary.dat");
    let renamed = project.join("old.txt");
    std::fs::write(&note, "base\n").unwrap();
    std::fs::write(&binary, b"a\0").unwrap();
    std::fs::write(&renamed, "rename me\n").unwrap();
    std::fs::write(project.join("large.txt"), "base\n").unwrap();
    git(&project, &["add", "."]);
    git(
        &project,
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-qm",
            "base",
        ],
    );

    std::fs::write(&note, "staged\n").unwrap();
    git(&project, &["add", "note with spaces.txt"]);
    git(&project, &["mv", "old.txt", "new.txt"]);
    std::fs::write(&note, "working\n").unwrap();
    std::fs::write(&binary, b"b\0").unwrap();
    std::fs::write(project.join("scratch.txt"), "untracked\n").unwrap();
    std::fs::write(
        project.join("large.txt"),
        "large line for review\n".repeat(3000),
    )
    .unwrap();
    let index = std::fs::read(project.join(".git/index")).unwrap();

    let status = answer(&project, &session, "/changes");
    for marker in [
        "working tree status",
        "MM \"note with spaces.txt\"",
        "old.txt -> new.txt",
        "?? scratch.txt",
        "X = staged",
    ] {
        assert!(status.contains(marker), "{marker}: {status}");
    }
    let staged = answer(&project, &session, "/changes staged note with spaces.txt");
    assert!(staged.contains("staged changes against HEAD"), "{staged}");
    assert!(
        staged.contains("-base") && staged.contains("+staged"),
        "{staged}"
    );
    assert!(!staged.contains("+working"), "{staged}");

    let unstaged = answer(&project, &session, "/changes unstaged note with spaces.txt");
    assert!(
        unstaged.contains("-staged") && unstaged.contains("+working"),
        "{unstaged}"
    );
    assert!(!unstaged.contains("binary.dat"), "{unstaged}");
    let binary_review = answer(&project, &session, "/changes unstaged binary.dat");
    assert!(binary_review.contains("Binary files"), "{binary_review}");
    assert!(answer(&project, &session, "/changes staged new.txt").contains("new.txt"));
    assert!(answer(&project, &session, "/changes unstaged *.txt").contains("No changes"));
    assert!(answer(&project, &session, "/changes unstaged large.txt").contains("output truncated"));
    assert_eq!(std::fs::read(project.join(".git/index")).unwrap(), index);
    assert_eq!(std::fs::read_to_string(note).unwrap(), "working\n");
    assert_eq!(
        std::fs::read_to_string(project.join("scratch.txt")).unwrap(),
        "untracked\n"
    );
    assert_eq!(std::fs::read(project.join("binary.dat")).unwrap(), b"b\0");
}

#[test]
fn review_reports_a_non_repository_and_an_invalid_mode() {
    let dir = testsupport::scratch::scratch("wisp-changes-errors");
    let session = dir.join("session");
    for (query, marker) in [
        ("/changes", "not-a-repo"),
        ("/changes unknown", "Usage: /changes"),
    ] {
        let output = changes(dir.as_path(), &session, query);
        assert!(!output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(marker),
            "{output:?}"
        );
    }
}

#[test]
fn conflicted_paths_are_visible_without_rewriting_the_merge_state() {
    let dir = testsupport::scratch::scratch("wisp-changes-conflict");
    let project = dir.join("project");
    let session = dir.join("session");
    std::fs::create_dir(&project).unwrap();
    git(&project, &["init", "--quiet", "-b", "base"]);
    git(&project, &["config", "user.name", "Fixture"]);
    git(
        &project,
        &["config", "user.email", "fixture@example.invalid"],
    );
    let path = project.join("conflict.txt");
    std::fs::write(&path, "base\n").unwrap();
    git(&project, &["add", "."]);
    git(&project, &["commit", "-qm", "base"]);
    git(&project, &["switch", "--quiet", "-c", "other"]);
    std::fs::write(&path, "other\n").unwrap();
    git(&project, &["commit", "-qam", "other"]);
    git(&project, &["switch", "--quiet", "base"]);
    std::fs::write(&path, "local\n").unwrap();
    git(&project, &["commit", "-qam", "local"]);
    let merge = Command::new("git")
        .current_dir(&project)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", project.join("missing-global-config"))
        .args(["merge", "--no-edit", "other"])
        .output()
        .unwrap();
    assert_eq!(merge.status.code(), Some(1), "{merge:?}");
    let index = std::fs::read(project.join(".git/index")).unwrap();
    let contents = std::fs::read(&path).unwrap();
    let status = answer(&project, &session, "/changes");
    assert!(
        status.contains("UU conflict.txt") && status.contains("U = conflict"),
        "{status}"
    );
    assert_eq!(std::fs::read(project.join(".git/index")).unwrap(), index);
    assert_eq!(std::fs::read(path).unwrap(), contents);
}
