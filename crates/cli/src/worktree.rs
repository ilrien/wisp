//! `wisp worktree`: one working tree per agent.
//!
//! Two agents in one repository do not merely overwrite each other's
//! files: they contend for the same index, the same lock file, and the
//! same branch. Git's answer is a **worktree** — a second working tree
//! of the same repository, on its own branch, sharing the object store
//! but not the index.
//!
//! This is the fleet's answer to the same problem, and it is the shape
//! a supervisor drives:
//!
//! ```text
//! wisp worktree add --project <repo> --name <name>
//! wisp worktree list [--project <repo>]
//! wisp worktree merge --project <repo> --name <name>
//! wisp worktree remove --project <repo> --name <name>
//! ```
//!
//! - `--project` is the repository (it defaults to the current
//!   directory, and it may be a directory *inside* the repository).
//! - `--name` is the worktree's identity. Its branch is `wisp/<name>`,
//!   so an agent's branch never collides with the repository's own and
//!   can never be read as an option.
//!
//! The worktrees live **beside** the repository, in `<repo>-worktrees/`.
//! Beside, not inside: a directory inside the repository is untracked
//! noise in the repository's own status.
//!
//! Nothing here reaches the network, and nothing here is a plugin
//! method: a session does not get to make worktrees for itself. The
//! rules are in `docs/design/worktree-v0.md`.

use git::worktree::{self, WorktreeError};
use std::path::PathBuf;
use std::time::Duration;

const USAGE: &str =
    "usage: wisp worktree <add|list|merge|remove> [--project <dir>] [--name <name>]";

/// How long a git invocation may take before it is killed.
const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// What one invocation of `wisp worktree` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Plan {
    /// Create — or reuse — the worktree of that name.
    Add {
        /// The repository the worktree belongs to.
        project: PathBuf,
        /// The worktree's name.
        name: String,
    },
    /// List the repository's worktrees.
    List {
        /// The repository.
        project: PathBuf,
    },
    /// Merge the worktree's branch into the repository's branch.
    Merge {
        /// The repository.
        project: PathBuf,
        /// The worktree's name.
        name: String,
    },
    /// Remove the worktree.
    Remove {
        /// The repository.
        project: PathBuf,
        /// The worktree's name.
        name: String,
    },
}

/// `wisp worktree <verb> [--project <dir>] [--name <name>]`, parsed
/// without touching the filesystem.
pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    let Some(head) = args.first() else {
        return Err(USAGE.to_string());
    };
    let verb = match head.as_str() {
        "add" => "add",
        "list" => "list",
        "merge" => "merge",
        "remove" => "remove",
        other => return Err(format!("unknown worktree verb {other:?}; {USAGE}")),
    };
    let mut project: Option<String> = None;
    let mut name: Option<String> = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--project" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(format!("--project needs a directory; {USAGE}"));
                };
                if project.is_some() {
                    return Err(format!("--project given twice; {USAGE}"));
                }
                project = Some(value.clone());
            }
            "--name" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(format!("--name needs a name; {USAGE}"));
                };
                if name.is_some() {
                    return Err(format!("--name given twice; {USAGE}"));
                }
                name = Some(value.clone());
            }
            other => return Err(format!("unknown worktree option {other:?}; {USAGE}")),
        }
        index += 1;
    }
    let project = PathBuf::from(project.unwrap_or_else(|| ".".to_string()));
    let named = |name: Option<String>, verb: &str| -> Result<String, String> {
        let Some(name) = name else {
            return Err(format!(
                "--name is required for `wisp worktree {verb}`; {USAGE}"
            ));
        };
        worktree::check_name(&name).map_err(|error| error.to_string())?;
        Ok(name)
    };
    Ok(match verb {
        "add" => Plan::Add {
            project,
            name: named(name, "add")?,
        },
        "list" => Plan::List { project },
        "merge" => Plan::Merge {
            project,
            name: named(name, "merge")?,
        },
        _ => Plan::Remove {
            project,
            name: named(name, "remove")?,
        },
    })
}

/// Entry point for `wisp worktree`. Exit 0 is the work done, 1 is a git
/// that said no, 2 is a refusal that changed nothing.
pub(crate) fn run(args: Vec<String>) -> ! {
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let git = match crate::loadout::resolve_git_binary() {
        Ok(git) => git,
        Err(error) => {
            eprintln!("wisp worktree: {error}");
            std::process::exit(2);
        }
    };
    let repository = match worktree::common_repository(&git, &project_of(&plan), GIT_TIMEOUT) {
        Ok(root) => root,
        Err(error) => fail(error),
    };
    let outcome = match &plan {
        Plan::Add { name, .. } => {
            worktree::add(&git, &repository, name, GIT_TIMEOUT).map(|added| {
                format!(
                    "worktree: {} (branch {}{})",
                    added.path.display(),
                    added.branch,
                    if added.reused { ", reused" } else { "" }
                )
            })
        }
        Plan::List { .. } => {
            worktree::list(&git, &repository, GIT_TIMEOUT).map(|worktrees| render_list(&worktrees))
        }
        Plan::Merge { name, .. } => worktree::merge(&git, &repository, name, GIT_TIMEOUT)
            .map(|merged| format!("merged: {} into {}", merged.from, merged.into)),
        Plan::Remove { name, .. } => worktree::remove(&git, &repository, name, GIT_TIMEOUT)
            .map(|path| format!("removed: {}", path.display())),
    };
    match outcome {
        Ok(text) => {
            println!("{text}");
            std::process::exit(0);
        }
        Err(error) => fail(error),
    }
}

/// Ends the command with the exit code the failure deserves.
///
/// A **refusal** changed nothing and says why: exit 2. A **git that
/// said no** is a failure of the operation: exit 1. The two are
/// different facts, and a script that asked for a worktree deserves to
/// be able to tell them apart.
fn fail(error: WorktreeError) -> ! {
    match error {
        WorktreeError::Refused(reason) => {
            eprintln!("wisp worktree: {reason}");
            std::process::exit(2);
        }
        WorktreeError::Git(message) => {
            eprintln!("wisp worktree: {message}");
            std::process::exit(1);
        }
    }
}

/// The directory the plan names, or the current one.
fn project_of(plan: &Plan) -> PathBuf {
    match plan {
        Plan::Add { project, .. }
        | Plan::List { project }
        | Plan::Merge { project, .. }
        | Plan::Remove { project, .. } => project.clone(),
    }
}

/// Makes the worktree of that name and moves this process into it.
///
/// This is the worker's half of the isolation: a worker that was given
/// a worktree works in it, so two workers do not share an index, a
/// lock file, or a branch. The tree is made **before** the session
/// opens — it is the session's working directory, not something the
/// session makes for itself — and the move is the process's own, so
/// every path the session resolves afterwards is inside the tree.
///
/// The worktree's name is the worker's own identity, so the tree a
/// worker works in is the tree that worker's branch lives on and the
/// tree `wisp worktree merge` merges back.
pub(crate) fn enter(name: &str) {
    let git = match crate::loadout::resolve_git_binary() {
        Ok(git) => git,
        Err(error) => {
            eprintln!("wisp worker: {error}");
            std::process::exit(2);
        }
    };
    let project = std::env::current_dir().unwrap_or_else(|error| {
        eprintln!("wisp worker: cannot read the working directory: {error}");
        std::process::exit(2);
    });
    let repository = match worktree::common_repository(&git, &project, GIT_TIMEOUT) {
        Ok(repository) => repository,
        Err(error) => {
            eprintln!("wisp worker: {error}");
            std::process::exit(2);
        }
    };
    let added = match worktree::add(&git, &repository, name, GIT_TIMEOUT) {
        Ok(added) => added,
        Err(error) => {
            eprintln!("wisp worker: {error}");
            std::process::exit(2);
        }
    };
    if let Err(error) = std::env::set_current_dir(&added.path) {
        eprintln!(
            "wisp worker: cannot work in {}: {error}",
            added.path.display()
        );
        std::process::exit(2);
    }
    // The tree the worker works in is said out loud: the supervisor
    // reads the worker's stderr, and "where did my agent's work go"
    // is a question the answer should already be on the record.
    eprintln!("worktree: working in {}", added.path.display());
}

/// The worktrees, one aligned row each.
///
/// The row is the path and the branch, because those are the two
/// facts a supervisor needs: where the work is, and what it will be
/// merged as.
fn render_list(worktrees: &[worktree::Worktree]) -> String {
    if worktrees.is_empty() {
        return "no worktrees".to_string();
    }
    let width = worktrees
        .iter()
        .map(|worktree| worktree.path.display().to_string().len())
        .max()
        .unwrap_or(0);
    let mut lines = Vec::with_capacity(worktrees.len());
    for worktree in worktrees {
        let path = worktree.path.display().to_string();
        let branch = worktree.branch.as_deref().unwrap_or("(detached)");
        lines.push(format!("{path:<width$}  {branch}", width = width));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn a_verb_is_required() {
        assert!(plan(&[]).is_err());
        assert!(plan(&words(&["nope"])).is_err());
    }

    #[test]
    fn a_name_is_required_where_it_is_meaningful() {
        assert!(plan(&words(&["add", "--project", "/repo"])).is_err());
        assert!(plan(&words(&["merge", "--project", "/repo"])).is_err());
        assert!(plan(&words(&["remove", "--project", "/repo"])).is_err());
        // The list needs no name: it lists what is there.
        assert!(plan(&words(&["list", "--project", "/repo"])).is_ok());
    }

    #[test]
    fn a_name_that_could_be_a_path_is_refused() {
        assert!(plan(&words(&["add", "--project", "/repo", "--name", "a/b"])).is_err());
        assert!(plan(&words(&["add", "--project", "/repo", "--name", "-x"])).is_err());
        assert!(plan(&words(&["add", "--project", "/repo", "--name", "s-1"])).is_ok());
    }

    #[test]
    fn the_project_defaults_to_the_current_directory() {
        let parsed = plan(&words(&["list"])).expect("the plan parses");
        assert_eq!(
            parsed,
            Plan::List {
                project: PathBuf::from(".")
            }
        );
    }

    #[test]
    fn an_option_given_twice_is_refused() {
        assert!(plan(&words(&["list", "--project", "/a", "--project", "/b"])).is_err());
        assert!(plan(&words(&[
            "add",
            "--project",
            "/a",
            "--name",
            "s-1",
            "--name",
            "s-2"
        ]))
        .is_err());
        assert!(plan(&words(&["list", "--nope"])).is_err());
    }

    #[test]
    fn the_list_is_aligned() {
        let worktrees = vec![
            worktree::Worktree {
                path: PathBuf::from("/home/x/proj"),
                branch: Some("main".to_string()),
            },
            worktree::Worktree {
                path: PathBuf::from("/home/x/proj-worktrees/s-1"),
                branch: Some("wisp/s-1".to_string()),
            },
        ];
        let rendered = render_list(&worktrees);
        let lines: Vec<&str> = rendered.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with("main"));
        assert!(lines[1].ends_with("wisp/s-1"));
        assert_eq!(
            lines[0].find("main").expect("the branch is there"),
            lines[1].find("wisp/s-1").expect("the branch is there"),
            "the branches line up"
        );
    }

    #[test]
    fn an_empty_list_says_so() {
        assert_eq!(render_list(&[]), "no worktrees");
    }
}
