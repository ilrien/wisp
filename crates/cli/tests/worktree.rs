//! `wisp worktree` through the shipped binary.
//!
//! The command is the isolation a hundred agents need: two agents in
//! one repository do not merely overwrite each other's files, they
//! contend for the same index, the same lock file and the same branch.
//! So what matters here is not that the command prints something — it
//! is that it makes a **real** git worktree, on a branch of its own,
//! beside the repository, and that the merge it offers is either
//! complete or nothing.
//!
//! Every assertion is against git's own state, read back through git:
//! a worktree that exists but is not in `git worktree list` is not a
//! worktree, and a merge that half-happened is worse than one that
//! did not happen at all.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn git() -> PathBuf {
    PathBuf::from("git")
}

fn workspace(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-worktree-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("scratch dir");
    root
}

fn fixture(repo: &Path, args: &[&str]) -> Output {
    Command::new(git())
        .current_dir(repo)
        .args(args)
        .output()
        .expect("git runs")
}

/// A repository with one commit on `main`.
fn init_repo(name: &str) -> PathBuf {
    let repo = workspace(name).join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let init = fixture(&repo, &["init", "-b", "main", "-q"]);
    assert!(init.status.success(), "repo initialized");
    std::fs::write(repo.join("base.txt"), "base\n").expect("fixture writes");
    fixture(&repo, &["add", "base.txt"]);
    let commit = fixture(
        &repo,
        &[
            "-c",
            "user.name=wisp-test",
            "-c",
            "user.email=wisp-test@example.com",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    );
    assert!(commit.status.success(), "base commit lands");
    repo
}

fn worktree(repo: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(wisp());
    command.current_dir(repo).arg("worktree");
    for arg in args {
        command.arg(arg);
    }
    // The repository is named after the fixture's own, so the command
    // is always told which repository it is about.
    command.arg("--project").arg(repo);
    command.output().expect("wisp worktree runs")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The branches `git` knows about.
fn branches(repo: &Path) -> Vec<String> {
    let output = fixture(repo, &["branch", "--format=%(refname:short)"]);
    assert!(output.status.success(), "branches read");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// The worktrees `git` knows about.
fn git_worktrees(repo: &Path) -> Vec<String> {
    let output = fixture(repo, &["worktree", "list", "--porcelain"]);
    assert!(output.status.success(), "worktrees read");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .map(str::to_string)
        .collect()
}

#[test]
fn a_worktree_is_a_real_one_beside_the_repository() {
    let repo = init_repo("real");
    let output = worktree(&repo, &["add", "--name", "s-1"]);
    assert!(
        output.status.success(),
        "the worktree is made: {}",
        stderr_of(&output)
    );
    let text = stdout_of(&output);
    assert!(
        text.contains("branch wisp/s-1"),
        "the branch is named after the worktree: {text}"
    );

    // Git knows about it: this is the assertion that matters, because
    // a directory beside the repository is not a worktree.
    let worktrees = git_worktrees(&repo);
    assert_eq!(
        worktrees.len(),
        2,
        "git lists both worktrees: {worktrees:?}"
    );
    let added = worktrees
        .iter()
        .find(|path| path.ends_with("repo-worktrees/s-1"))
        .expect("the worktree is git's too");
    assert!(Path::new(added).is_dir(), "and it is on disk: {added}");
    assert!(
        !Path::new(added).starts_with(&repo),
        "the worktree lives beside the repository, not inside it"
    );
    assert!(
        branches(&repo).contains(&"wisp/s-1".to_string()),
        "and the branch is its own: {:?}",
        branches(&repo)
    );
}

#[test]
fn adding_twice_reuses_the_worktree() {
    let repo = init_repo("reuse");
    assert!(worktree(&repo, &["add", "--name", "s-1"]).status.success());
    let second = worktree(&repo, &["add", "--name", "s-1"]);
    assert!(
        second.status.success(),
        "the second add succeeds: {}",
        stderr_of(&second)
    );
    assert!(
        stdout_of(&second).contains("reused"),
        "and says it reused the worktree: {}",
        stdout_of(&second)
    );
    assert_eq!(
        git_worktrees(&repo).len(),
        2,
        "a second add is a lookup, not a second worktree"
    );
    assert_eq!(
        branches(&repo).len(),
        2,
        "and not a second branch: {:?}",
        branches(&repo)
    );
}

#[test]
fn the_list_names_the_worktree_and_its_branch() {
    let repo = init_repo("list");
    assert!(worktree(&repo, &["add", "--name", "s-1"]).status.success());
    let listed = worktree(&repo, &["list"]);
    assert!(listed.status.success(), "the list runs");
    let text = stdout_of(&listed);
    assert!(
        text.contains("main"),
        "the repository's own worktree: {text}"
    );
    assert!(text.contains("wisp/s-1"), "and the agent's: {text}");
}

#[test]
fn a_merge_brings_the_work_back() {
    let repo = init_repo("merge");
    assert!(worktree(&repo, &["add", "--name", "s-1"]).status.success());
    let tree = repo
        .parent()
        .expect("the repo has a parent")
        .join("repo-worktrees")
        .join("s-1");
    std::fs::write(tree.join("agent.txt"), "agent\n").expect("the agent writes");
    fixture(&tree, &["add", "agent.txt"]);
    let commit = fixture(
        &tree,
        &[
            "-c",
            "user.name=wisp-test",
            "-c",
            "user.email=wisp-test@example.com",
            "commit",
            "-q",
            "-m",
            "agent work",
        ],
    );
    assert!(commit.status.success(), "the agent's commit lands");

    let merged = worktree(&repo, &["merge", "--name", "s-1"]);
    assert!(
        merged.status.success(),
        "the merge runs: {}",
        stderr_of(&merged)
    );
    assert!(
        stdout_of(&merged).contains("merged: wisp/s-1 into main"),
        "and says what it merged: {}",
        stdout_of(&merged)
    );
    assert!(
        repo.join("agent.txt").is_file(),
        "the work is in the repository now"
    );
}

#[test]
fn a_conflicting_merge_is_aborted_and_named() {
    let repo = init_repo("conflict");
    assert!(worktree(&repo, &["add", "--name", "s-1"]).status.success());
    let tree = repo
        .parent()
        .expect("the repo has a parent")
        .join("repo-worktrees")
        .join("s-1");
    // The agent and the repository both change the same file.
    std::fs::write(tree.join("base.txt"), "the agent\n").expect("the agent writes");
    fixture(&tree, &["add", "base.txt"]);
    fixture(
        &tree,
        &[
            "-c",
            "user.name=wisp-test",
            "-c",
            "user.email=wisp-test@example.com",
            "commit",
            "-q",
            "-m",
            "agent side",
        ],
    );
    std::fs::write(repo.join("base.txt"), "the repository\n").expect("the repo writes");
    fixture(&repo, &["add", "base.txt"]);
    fixture(
        &repo,
        &[
            "-c",
            "user.name=wisp-test",
            "-c",
            "user.email=wisp-test@example.com",
            "commit",
            "-q",
            "-m",
            "repository side",
        ],
    );

    let merged = worktree(&repo, &["merge", "--name", "s-1"]);
    assert_eq!(
        merged.status.code(),
        Some(1),
        "a conflict is a failure: {}",
        stderr_of(&merged)
    );
    assert!(
        stderr_of(&merged).contains("base.txt"),
        "and it names the conflicting file: {}",
        stderr_of(&merged)
    );
    // The repository is left as it was: no merge in progress, no
    // conflict markers, nothing for someone else to clean up.
    let status = fixture(&repo, &["status", "--porcelain=v1"]);
    assert!(
        String::from_utf8_lossy(&status.stdout).trim().is_empty(),
        "the repository is clean after an aborted merge: {}",
        String::from_utf8_lossy(&status.stdout)
    );
}

#[test]
fn a_dirty_repository_refuses_the_merge_before_it_starts() {
    let repo = init_repo("dirty");
    assert!(worktree(&repo, &["add", "--name", "s-1"]).status.success());
    std::fs::write(repo.join("base.txt"), "uncommitted\n").expect("the repo writes");
    let merged = worktree(&repo, &["merge", "--name", "s-1"]);
    assert_eq!(
        merged.status.code(),
        Some(2),
        "a refusal is exit 2: {}",
        stderr_of(&merged)
    );
    assert!(
        stderr_of(&merged).contains("uncommitted changes"),
        "and says why: {}",
        stderr_of(&merged)
    );
}

#[test]
fn a_name_that_could_be_a_path_is_refused() {
    let repo = init_repo("name");
    let refused = worktree(&repo, &["add", "--name", "../escape"]);
    assert_eq!(
        refused.status.code(),
        Some(2),
        "a refusal is exit 2: {}",
        stderr_of(&refused)
    );
    assert!(
        stderr_of(&refused).contains("may hold only"),
        "and says why: {}",
        stderr_of(&refused)
    );
    assert_eq!(git_worktrees(&repo).len(), 1, "and nothing was made");
}

#[test]
fn a_worker_works_in_its_own_worktree() {
    // The worker's half of the isolation: a worker that was given a
    // worktree works in it, so two workers do not share an index, a
    // lock file, or a branch.
    let repo = init_repo("worker");
    let root = workspace("worker-root").join("worker-w1-1");
    std::fs::create_dir_all(&root).expect("the worker root");

    // The worker's provider discovery reads the operator's
    // credentials: with two configured providers it refuses ("live
    // provider selection is ambiguous") and never opens the session,
    // so the transcript the fixture asserts on was never written. The
    // fixture supplies its own credentials instead — one keyless
    // provider with a cached model — so exactly one provider is live
    // wherever the suite runs. The ambient provider variables are
    // cleared for the same reason.
    let credentials = workspace("worker-credentials");
    let credentials_file = credentials.join("credentials.env");
    std::fs::write(
        &credentials_file,
        "WISP_PROVIDER_OLLAMA_BASE_URL=http://127.0.0.1:11434\n",
    )
    .expect("credentials");
    // The credential store refuses a group- or world-readable file, so
    // the fixture's own file carries the mode the store demands.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&credentials_file, std::fs::Permissions::from_mode(0o600))
            .expect("credentials mode");
    }
    std::fs::write(
        credentials.join("catalog-ollama.json"),
        "{\"ids\":[\"llama3\"]}",
    )
    .expect("catalog");
    let mut command = Command::new(wisp());
    command
        .current_dir(&repo)
        .arg("worker")
        .arg("--session-root")
        .arg(&root)
        .arg("--session")
        .arg("worker-w1-1")
        .arg("--worktree")
        .arg("worker-w1-1")
        .stdin(std::process::Stdio::null())
        .env("WISP_CREDENTIALS_FILE", &credentials_file);
    for (name, _) in std::env::vars() {
        if name.starts_with("WISP_PROVIDER_") {
            command.env_remove(name);
        }
    }
    let output = command.output().expect("wisp worker runs");
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("working in"),
        "the worker says where it works: {stderr}"
    );
    assert!(
        stderr.contains("repo-worktrees/worker-w1-1"),
        "and the tree is the worker's own: {stderr}"
    );

    // The tree is git's, on the worker's own branch.
    let worktrees = git_worktrees(&repo);
    assert_eq!(
        worktrees.len(),
        2,
        "git lists both worktrees: {worktrees:?}"
    );
    assert!(
        branches(&repo).contains(&"wisp/worker-w1-1".to_string()),
        "and the branch is the worker's own: {:?}",
        branches(&repo)
    );
    // The journal stays in the worker's own root: the tree the agent
    // works in and the place its transcript lives are different
    // places, on purpose.
    assert!(
        root.join("segments").is_dir(),
        "the transcript is in the worker's root, not in the tree"
    );
}

#[test]
fn a_directory_that_is_not_a_repository_is_refused() {
    let plain = workspace("plain").join("not-a-repo");
    std::fs::create_dir_all(&plain).expect("dir");
    let refused = worktree(&plain, &["add", "--name", "s-1"]);
    assert_eq!(
        refused.status.code(),
        Some(2),
        "a refusal is exit 2: {}",
        stderr_of(&refused)
    );
    assert!(
        stderr_of(&refused).contains("not inside a git repository"),
        "and says why: {}",
        stderr_of(&refused)
    );
}
