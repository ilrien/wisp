//! Worktrees: one working tree per agent, so a hundred agents do not
//! fight over one `.git` and its `index.lock`.
//!
//! Two agents in one repository do not merely overwrite each other's
//! files: they contend for the same index, the same lock file, and the
//! same branch. Git's answer to that is a **worktree** — a second
//! working tree of the same repository, on its own branch, sharing the
//! object store but not the index.
//!
//! What this module adds to git's own is the part a fleet needs: a
//! **name** per worktree, a **namespace** for the branches so an agent's
//! branch never collides with a person's, and a **place** the worktrees
//! live that is not inside the repository (a worktree inside the
//! repository is untracked noise in its own status).
//!
//! The rules:
//!
//! - **The name is the identity.** A worktree is named, and its branch
//!   is `wisp/<name>`. The namespace means an agent's branch cannot
//!   collide with the repository's own, and the prefix means the
//!   branch can never be read as an option.
//! - **The worktrees live beside the repository**, in
//!   `<repo>-worktrees/<name>`. Beside, not inside: a directory inside
//!   the repository is untracked noise in the repository's own status.
//! - **Adding is idempotent.** A worktree that already exists is
//!   reused, not duplicated: a second `add` is a lookup, not a second
//!   branch.
//! - **Merging is safe or it is nothing.** A merge into a dirty working
//!   tree is refused before it starts, and a merge that conflicts is
//!   aborted, so the repository is left as it was found rather than
//!   mid-conflict for someone else to clean up.
//!
//! Nothing here reaches the network: `worktree`, `branch`, `merge` and
//! `status` are all local verbs.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The branch namespace every worktree branch lives under.
///
/// The prefix is what makes an agent's branch safe to pass to git
/// without quoting: a branch named `wisp/<name>` can never be read as an
/// option, whatever `<name>` is.
pub const BRANCH_PREFIX: &str = "wisp/";

/// The suffix of the directory the worktrees live in, beside the
/// repository.
pub const WORKTREE_DIR_SUFFIX: &str = "-worktrees";

/// The longest name a worktree may have.
///
/// Git's own limit on a branch name is far larger; this one is about
/// the directory name and about how much of a line the viewport can
/// carry.
pub const MAX_NAME_BYTES: usize = 64;

/// One worktree of a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    /// The worktree's path.
    pub path: PathBuf,
    /// The branch checked out in it, without the `refs/heads/` prefix.
    /// A detached HEAD has none.
    pub branch: Option<String>,
}

/// What a worktree operation did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Added {
    /// The worktree's path.
    pub path: PathBuf,
    /// The branch it is on.
    pub branch: String,
    /// Whether the worktree already existed and was reused.
    pub reused: bool,
}

/// What a merge did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    /// The branch the work was merged into.
    pub into: String,
    /// The branch the work came from.
    pub from: String,
}

/// What can go wrong at a worktree.
#[derive(Debug)]
pub enum WorktreeError {
    /// The name is not usable as a directory and a branch.
    Refused(String),
    /// Git said no.
    Git(String),
}

impl std::fmt::Display for WorktreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => write!(f, "{reason}"),
            Self::Git(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for WorktreeError {}

impl From<pluginapi::RpcError> for WorktreeError {
    fn from(error: pluginapi::RpcError) -> Self {
        Self::Git(error.message)
    }
}

/// Checks a worktree name.
///
/// The name becomes a directory name and a branch suffix, so it is held
/// to what both can carry: no separator, no whitespace, no leading
/// dash, nothing that could be read as a path or an option.
pub fn check_name(name: &str) -> Result<(), WorktreeError> {
    if name.is_empty() {
        return Err(WorktreeError::Refused(
            "a worktree needs a name".to_string(),
        ));
    }
    if name.len() > MAX_NAME_BYTES {
        return Err(WorktreeError::Refused(format!(
            "worktree name is {} bytes; the limit is {MAX_NAME_BYTES}",
            name.len()
        )));
    }
    if name == "." || name == ".." {
        return Err(WorktreeError::Refused(
            "a worktree name cannot be a path segment".to_string(),
        ));
    }
    if name.starts_with('-') {
        // A leading dash is legal in a directory name and a legal
        // branch suffix — the branch is prefixed, so it can never be
        // read as an option — but it is a smell, and a name that reads
        // like a flag is a name somebody will get wrong.
        return Err(WorktreeError::Refused(format!(
            "worktree name {name:?} may not start with '-'"
        )));
    }
    if name.ends_with('.') {
        // Git refuses a ref component that ends in a dot, so a name
        // that does would fail later with git's own words. Refusing it
        // here says it in ours.
        return Err(WorktreeError::Refused(format!(
            "worktree name {name:?} may not end with '.'"
        )));
    }
    if !name
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
    {
        return Err(WorktreeError::Refused(format!(
            "worktree name {name:?} may hold only letters, digits, '.', '_' and '-'"
        )));
    }
    Ok(())
}

/// The branch a worktree of that name is on.
pub fn branch_for(name: &str) -> String {
    format!("{BRANCH_PREFIX}{name}")
}

/// The directory the worktrees of `repository` live in: beside it, not
/// inside it.
pub fn worktree_dir(repository: &Path) -> Result<PathBuf, WorktreeError> {
    let parent = repository.parent().ok_or_else(|| {
        WorktreeError::Refused(format!(
            "repository {} has no parent directory to put worktrees beside",
            repository.display()
        ))
    })?;
    let name = repository
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            WorktreeError::Refused(format!(
                "repository {} has no usable name",
                repository.display()
            ))
        })?;
    Ok(parent.join(format!("{name}{WORKTREE_DIR_SUFFIX}")))
}

/// The path one worktree of that name has.
pub fn worktree_path(repository: &Path, name: &str) -> Result<PathBuf, WorktreeError> {
    check_name(name)?;
    Ok(worktree_dir(repository)?.join(name))
}

/// The repository the worktrees live beside: the one that owns the
/// object store.
///
/// This is not always the working tree the caller is standing in. A
/// worktree has its own toplevel but shares the main repository's
/// objects, and the worktrees of a set belong together — so the set is
/// placed beside the **common** repository, not beside whichever
/// worktree the caller happens to be in.
pub fn common_repository(
    git: &Path,
    project: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    let output = match crate::run_git(
        git,
        project,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        timeout,
    ) {
        Ok(output) => output,
        Err(error) => {
            if error.message.starts_with("not-a-repo:") {
                return Err(WorktreeError::Refused(format!(
                    "{} is not inside a git repository",
                    project.display()
                )));
            }
            return Err(error.into());
        }
    };
    let common = String::from_utf8_lossy(&output).trim().to_string();
    if common.is_empty() {
        return Err(WorktreeError::Refused(format!(
            "{} is not inside a repository",
            project.display()
        )));
    }
    let common = PathBuf::from(common);
    // A working tree's common directory is `<root>/.git`; a bare
    // repository's is the repository itself.
    match common.file_name().and_then(|name| name.to_str()) {
        Some(".git") => Ok(common
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or(common.clone())),
        _ => Ok(common),
    }
}

/// The repository's working tree root — where its `.git` lives.
///
/// The project a caller names may be a directory *inside* the
/// repository, so the root is asked of git rather than guessed.
pub fn repository_root(
    git: &Path,
    project: &Path,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    let output = match crate::run_git(git, project, &["rev-parse", "--show-toplevel"], timeout) {
        Ok(output) => output,
        Err(error) => {
            // The runner says "not-a-repo" for a directory that is not
            // inside a repository. A caller that asked for a worktree
            // wants to be told that in words, and wants it as a
            // refusal rather than as a git failure: nothing went
            // wrong with git, the operator named the wrong directory.
            if error.message.starts_with("not-a-repo:") {
                return Err(WorktreeError::Refused(format!(
                    "{} is not inside a git repository",
                    project.display()
                )));
            }
            return Err(error.into());
        }
    };
    let root = String::from_utf8_lossy(&output).trim().to_string();
    if root.is_empty() {
        return Err(WorktreeError::Refused(format!(
            "{} is not inside a repository",
            project.display()
        )));
    }
    Ok(PathBuf::from(root))
}

/// The repository's worktrees.
pub fn list(
    git: &Path,
    repository: &Path,
    timeout: Duration,
) -> Result<Vec<Worktree>, WorktreeError> {
    let output = crate::run_git(
        git,
        repository,
        &["worktree", "list", "--porcelain"],
        timeout,
    )?;
    Ok(parse_worktree_list(&output))
}

/// Parses `git worktree list --porcelain`.
///
/// The porcelain form is a blank-line-separated set of records, each
/// with a `worktree <path>` line and, unless the HEAD is detached, a
/// `branch refs/heads/<name>` line.
fn parse_worktree_list(output: &[u8]) -> Vec<Worktree> {
    let text = String::from_utf8_lossy(output);
    let mut worktrees = Vec::new();
    let mut path: Option<PathBuf> = None;
    let mut branch: Option<String> = None;
    for line in text.lines() {
        if line.is_empty() {
            // A blank line ends a record.
            if let Some(path) = path.take() {
                worktrees.push(Worktree {
                    path,
                    branch: branch.take(),
                });
            }
            branch = None;
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            if let Some(path) = path.take() {
                worktrees.push(Worktree {
                    path,
                    branch: branch.take(),
                });
            }
            path = Some(PathBuf::from(rest));
        } else if let Some(rest) = line.strip_prefix("branch ") {
            branch = Some(rest.strip_prefix("refs/heads/").unwrap_or(rest).to_string());
        }
    }
    if let Some(path) = path {
        worktrees.push(Worktree {
            path,
            branch: branch.take(),
        });
    }
    worktrees
}

/// Whether a branch exists in the repository.
fn branch_exists(
    git: &Path,
    repository: &Path,
    branch: &str,
    timeout: Duration,
) -> Result<bool, WorktreeError> {
    let output = crate::run_git(git, repository, &["branch", "--list", branch], timeout)?;
    Ok(String::from_utf8_lossy(&output)
        .lines()
        .any(|line| line.trim() == branch))
}

/// Creates — or reuses — the worktree of that name.
///
/// The worktree is idempotent: a worktree already on that branch is
/// reused, and a branch that exists without a worktree is checked out
/// rather than recreated.
pub fn add(
    git: &Path,
    repository: &Path,
    name: &str,
    timeout: Duration,
) -> Result<Added, WorktreeError> {
    check_name(name)?;
    let branch = branch_for(name);
    let path = worktree_path(repository, name)?;
    let worktrees = list(git, repository, timeout)?;
    if let Some(existing) = worktrees
        .iter()
        .find(|worktree| worktree.branch.as_deref() == Some(branch.as_str()))
    {
        return Ok(Added {
            path: existing.path.clone(),
            branch,
            reused: true,
        });
    }
    let dir = worktree_dir(repository)?;
    std::fs::create_dir_all(&dir).map_err(|error| {
        WorktreeError::Refused(format!("cannot create {}: {error}", dir.display()))
    })?;
    if path.exists() {
        return Err(WorktreeError::Refused(format!(
            "{} already exists and is not a worktree of this repository",
            path.display()
        )));
    }
    let exists = branch_exists(git, repository, &branch, timeout)?;
    let path_text = path.display().to_string();
    if exists {
        crate::run_git(
            git,
            repository,
            &["worktree", "add", &path_text, &branch],
            timeout,
        )?;
    } else {
        crate::run_git(
            git,
            repository,
            &["worktree", "add", "-b", &branch, &path_text],
            timeout,
        )?;
    }
    Ok(Added {
        path,
        branch,
        reused: false,
    })
}

/// The branch the repository is on.
fn current_branch(
    git: &Path,
    repository: &Path,
    timeout: Duration,
) -> Result<String, WorktreeError> {
    let output = crate::run_git(
        git,
        repository,
        &["symbolic-ref", "--short", "HEAD"],
        timeout,
    )?;
    let branch = String::from_utf8_lossy(&output).trim().to_string();
    if branch.is_empty() {
        return Err(WorktreeError::Refused(
            "the repository has a detached HEAD; there is no branch to merge into".to_string(),
        ));
    }
    Ok(branch)
}

/// Merges a worktree's branch into the repository's current branch.
///
/// The merge is refused before it starts when the repository's working
/// tree is dirty — a merge over uncommitted work can lose it — and a
/// merge that conflicts is aborted, so the repository is left as it was
/// found rather than mid-conflict for someone else to clean up.
pub fn merge(
    git: &Path,
    repository: &Path,
    name: &str,
    timeout: Duration,
) -> Result<Merged, WorktreeError> {
    check_name(name)?;
    let branch = branch_for(name);
    let into = current_branch(git, repository, timeout)?;
    let status = crate::run_git(
        git,
        repository,
        &["status", "--porcelain=v1", "--untracked-files=all"],
        timeout,
    )?;
    if !String::from_utf8_lossy(&status).trim().is_empty() {
        return Err(WorktreeError::Refused(format!(
            "the repository has uncommitted changes; commit or stash them before merging {branch}"
        )));
    }
    let worktrees = list(git, repository, timeout)?;
    if !worktrees
        .iter()
        .any(|worktree| worktree.branch.as_deref() == Some(branch.as_str()))
    {
        return Err(WorktreeError::Refused(format!(
            "no worktree is on {branch}; nothing to merge"
        )));
    }
    match crate::run_git(git, repository, &["merge", "--no-edit", &branch], timeout) {
        Ok(_) => Ok(Merged { into, from: branch }),
        Err(error) => {
            // The conflicting files are read *before* the abort: after
            // the abort there is no conflict left to read. Git writes
            // its conflict report to stdout, so the list is asked for
            // rather than read out of the failure.
            let conflicts = conflicting_files(git, repository, timeout);
            // A conflict leaves the repository mid-merge. Abort it, so
            // the refusal is "it did not merge" rather than "it did not
            // merge, and now you are here".
            let _ = crate::run_git(git, repository, &["merge", "--abort"], timeout);
            let mut message = format!("{branch} did not merge into {into}");
            if let Some(files) = conflicts {
                message.push_str(&format!("; conflicting: {files}"));
            }
            message.push_str(&format!(" ({})", error.message));
            Err(WorktreeError::Git(message))
        }
    }
}

/// The files a conflicted merge left conflicted, if any.
fn conflicting_files(git: &Path, repository: &Path, timeout: Duration) -> Option<String> {
    let output = crate::run_git(
        git,
        repository,
        &["diff", "--name-only", "--diff-filter=U"],
        timeout,
    )
    .ok()?;
    let text = String::from_utf8_lossy(&output);
    let files: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if files.is_empty() {
        None
    } else {
        Some(files.join(", "))
    }
}

/// Removes a worktree.
///
/// Git refuses to remove a worktree with modified or untracked files,
/// and that refusal is the point: a session's journal lives in the
/// working tree as untracked files, so a worktree that holds a
/// transcript cannot be removed by accident.
pub fn remove(
    git: &Path,
    repository: &Path,
    name: &str,
    timeout: Duration,
) -> Result<PathBuf, WorktreeError> {
    check_name(name)?;
    let path = worktree_path(repository, name)?;
    let path_text = path.display().to_string();
    crate::run_git(
        git,
        repository,
        &["worktree", "remove", &path_text],
        timeout,
    )?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_may_be_a_plain_identifier() {
        for name in ["s-1", "worker_2", "a.b", "A1"] {
            assert!(check_name(name).is_ok(), "{name} is a fine name");
        }
    }

    #[test]
    fn a_name_that_could_be_a_path_or_an_option_is_refused() {
        for name in [
            "", ".", "..", "a/b", "a b", "-x", "a;rm", "a\nb", "a$b", "x.",
        ] {
            assert!(check_name(name).is_err(), "{name:?} must be refused");
        }
        let long = "x".repeat(MAX_NAME_BYTES + 1);
        assert!(
            check_name(&long).is_err(),
            "a name past the limit is refused"
        );
        let at_limit = "x".repeat(MAX_NAME_BYTES);
        assert!(check_name(&at_limit).is_ok(), "a name at the limit is fine");
    }

    #[test]
    fn a_branch_lives_in_the_namespaced_prefix() {
        assert_eq!(branch_for("s-1"), "wisp/s-1");
        assert!(
            !branch_for("-x").starts_with('-'),
            "a branch can never be read as an option"
        );
    }

    #[test]
    fn the_worktrees_live_beside_the_repository() {
        let repository = Path::new("/home/x/proj");
        let dir = worktree_dir(repository).expect("the dir is computed");
        assert_eq!(dir, PathBuf::from("/home/x/proj-worktrees"));
        let path = worktree_path(repository, "s-1").expect("the path is computed");
        assert_eq!(path, PathBuf::from("/home/x/proj-worktrees/s-1"));
        assert!(
            !path.starts_with(repository),
            "a worktree inside the repository is untracked noise in its own status"
        );
    }

    #[test]
    fn the_porcelain_list_is_parsed() {
        let output = b"worktree /home/x/proj\nHEAD abc123\nbranch refs/heads/main\n\nworktree /home/x/proj-worktrees/s-1\nHEAD def456\nbranch refs/heads/wisp/s-1\n\nworktree /home/x/detached\nHEAD 789abc\ndetached\n";
        let worktrees = parse_worktree_list(output);
        assert_eq!(worktrees.len(), 3);
        assert_eq!(worktrees[0].path, PathBuf::from("/home/x/proj"));
        assert_eq!(worktrees[0].branch.as_deref(), Some("main"));
        assert_eq!(worktrees[1].branch.as_deref(), Some("wisp/s-1"));
        assert_eq!(worktrees[2].branch, None, "a detached HEAD has no branch");
    }

    #[test]
    fn an_empty_list_is_empty() {
        assert!(parse_worktree_list(b"").is_empty());
    }
}
