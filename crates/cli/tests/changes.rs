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
    let mut command = Command::new(testsupport::binaries::probe_binary(env!(
        "CARGO_BIN_EXE_wisp"
    )));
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

fn wisp(project: &Path, home: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(testsupport::binaries::probe_binary(env!(
        "CARGO_BIN_EXE_wisp"
    )));
    command
        .current_dir(project)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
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
        .args(args)
        .output()
        .unwrap()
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
fn recorded_agent_edits_are_labelled_in_status_and_diff_views() {
    let dir = testsupport::scratch::scratch("wisp-changes-attribution");
    let project = dir.join("project");
    let session = dir.join("session");
    std::fs::create_dir(&project).unwrap();
    git(&project, &["init", "--quiet"]);
    std::fs::write(project.join("note.txt"), "before\n").unwrap();
    std::fs::write(project.join("note with spaces.txt"), "before\n").unwrap();
    std::fs::write(project.join("user.txt"), "user base\n").unwrap();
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
    answer(&project, &session, "/edit note.txt :: before :: after");
    answer(
        &project,
        &session,
        "/edit note with spaces.txt :: before :: after",
    );
    std::fs::write(project.join("user.txt"), "user changed\n").unwrap();

    let status = answer(&project, &session, "/changes");
    assert!(
        status
            .lines()
            .any(|line| line.contains(" M note.txt") && line.contains("[agent-edit] call-1")),
        "{status}"
    );
    assert!(
        status
            .lines()
            .any(|line| line.contains("note with spaces.txt")
                && line.contains("[agent-edit] call-2")),
        "{status}"
    );
    assert!(
        !status
            .lines()
            .any(|line| line.contains("user.txt") && line.contains("[agent-edit]")),
        "operator edits stay unlabelled: {status}"
    );
    assert!(
        status.contains(
            "X = staged · Y = unstaged · ?? = untracked · U = conflict · [agent-edit] = recorded recovery edit in this session"
        ),
        "{status}"
    );

    let diff = answer(&project, &session, "/changes unstaged note.txt");
    assert!(diff.contains("diff --git a/note.txt b/note.txt"), "{diff}");
    assert!(
        diff.contains("[agent-edit] call-1: recorded line 1 present in current file"),
        "{diff}"
    );
    assert!(!diff.contains("[agent-edit] call-2"), "{diff}");
    let spaced = answer(&project, &session, "/changes unstaged note with spaces.txt");
    assert!(spaced.contains("+++ b/note with spaces.txt"), "{spaced}");
    assert!(
        spaced.contains("[agent-edit] call-2: recorded line 1 present in current file"),
        "{spaced}"
    );
    let user = answer(&project, &session, "/changes unstaged user.txt");
    assert!(user.contains("+user changed"), "{user}");
    assert!(!user.contains("[agent-edit]"), "{user}");

    let narrowed = answer(&project, &session, "/changes status note with spaces.txt");
    assert!(narrowed.contains("[agent-edit] call-2"), "{narrowed}");
    assert!(!narrowed.contains("user.txt"), "{narrowed}");

    std::fs::write(project.join("note.txt"), "operator rewrote\n").unwrap();
    let changed = answer(&project, &session, "/changes unstaged note.txt");
    assert!(
        changed.contains(
            "[agent-edit] call-1: recorded edit lines changed or missing in current file"
        ),
        "{changed}"
    );
}

#[test]
fn argv_changes_and_review_choose_requested_views_and_literal_paths() {
    let dir = testsupport::scratch::scratch("wisp-changes-argv");
    let project = dir.join("project");
    std::fs::create_dir(&project).unwrap();
    git(&project, &["init", "--quiet"]);
    std::fs::write(project.join("note with spaces.txt"), "base\n").unwrap();
    std::fs::write(project.join("other.txt"), "other base\n").unwrap();
    std::fs::write(project.join("-dash.txt"), "dash base\n").unwrap();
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
    std::fs::write(project.join("note with spaces.txt"), "staged\n").unwrap();
    git(&project, &["add", "note with spaces.txt"]);
    std::fs::write(project.join("note with spaces.txt"), "working\n").unwrap();
    std::fs::write(project.join("other.txt"), "other working\n").unwrap();
    std::fs::write(project.join("-dash.txt"), "dash working\n").unwrap();
    std::fs::write(project.join("scratch.txt"), "untracked\n").unwrap();
    let index = std::fs::read(project.join(".git/index")).unwrap();
    let home = dir.join("home");
    std::fs::create_dir(&home).unwrap();

    let status = wisp(&project, &home, &["changes"]);
    assert!(status.status.success(), "{status:?}");
    let status = String::from_utf8(status.stdout).unwrap();
    assert!(status.contains("working tree status"), "{status}");
    assert!(status.contains("MM \"note with spaces.txt\""), "{status}");
    assert!(status.contains("?? scratch.txt"), "{status}");

    for (args, expected, excluded) in [
        (
            vec!["changes", "staged", "note with spaces.txt"],
            "staged changes against HEAD",
            "+working",
        ),
        (
            vec!["changes", "unstaged", "note with spaces.txt"],
            "unstaged changes against the index",
            "+staged",
        ),
    ] {
        let output = wisp(&project, &home, &args);
        assert!(output.status.success(), "{args:?}: {output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains(expected), "{args:?}: {text}");
        assert!(
            text.contains("+++ b/note with spaces.txt"),
            "{args:?}: {text}"
        );
        assert!(!text.contains(excluded), "{args:?}: {text}");
        assert!(!text.contains("other.txt"), "{args:?}: {text}");
    }
    let staged = wisp(
        &project,
        &home,
        &["changes", "staged", "note", "with", "spaces.txt"],
    );
    assert!(staged.status.success(), "{staged:?}");
    let staged = String::from_utf8(staged.stdout).unwrap();
    assert!(
        staged.contains("-base") && staged.contains("+staged"),
        "{staged}"
    );
    assert!(!staged.contains("+working"), "{staged}");

    let narrowed = wisp(
        &project,
        &home,
        &["changes", "status", "note", "with", "spaces.txt"],
    );
    assert!(narrowed.status.success(), "{narrowed:?}");
    let narrowed = String::from_utf8(narrowed.stdout).unwrap();
    assert!(narrowed.contains("note with spaces.txt"), "{narrowed}");
    assert!(!narrowed.contains("other.txt"), "{narrowed}");

    let review = wisp(&project, &home, &["review"]);
    assert!(review.status.success(), "{review:?}");
    let review = String::from_utf8(review.stdout).unwrap();
    assert!(
        review.contains("unstaged changes against the index"),
        "{review}"
    );
    assert!(
        review.contains("diff --git a/note with spaces.txt"),
        "{review}"
    );
    assert!(review.contains("diff --git a/other.txt"), "{review}");

    let selected = wisp(&project, &home, &["review", "note", "with", "spaces.txt"]);
    assert!(selected.status.success(), "{selected:?}");
    let selected = String::from_utf8(selected.stdout).unwrap();
    assert!(
        selected.contains("diff --git a/note with spaces.txt"),
        "{selected}"
    );
    assert!(!selected.contains("other working"), "{selected}");
    assert!(!selected.contains("dash working"), "{selected}");

    let dash = wisp(&project, &home, &["review", "--", "-dash.txt"]);
    assert!(dash.status.success(), "{dash:?}");
    let dash = String::from_utf8(dash.stdout).unwrap();
    assert!(dash.contains("diff --git a/-dash.txt"), "{dash}");
    assert!(dash.contains("+dash working"), "{dash}");

    let bad = wisp(&project, &home, &["changes", "unknown"]);
    assert_eq!(bad.status.code(), Some(2), "{bad:?}");
    assert!(String::from_utf8_lossy(&bad.stderr).contains("usage: wisp changes"));
    let bad_review = wisp(&project, &home, &["review", "-dash.txt"]);
    assert_eq!(bad_review.status.code(), Some(2), "{bad_review:?}");
    assert!(String::from_utf8_lossy(&bad_review.stderr).contains("usage: wisp review"));

    assert_eq!(std::fs::read(project.join(".git/index")).unwrap(), index);
    assert_eq!(
        std::fs::read_to_string(project.join("note with spaces.txt")).unwrap(),
        "working\n"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("other.txt")).unwrap(),
        "other working\n"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("-dash.txt")).unwrap(),
        "dash working\n"
    );
    assert_eq!(
        std::fs::read_to_string(project.join("scratch.txt")).unwrap(),
        "untracked\n"
    );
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
