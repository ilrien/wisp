//! The composer's `@` picker: project files and recent chats.
//!
//! The picker is a promise. Every file it offers is a file the
//! resolver in `session::expand_mentions` will actually inline, and
//! every chat it offers is a directory that resolver will accept as
//! a chat reference. A surface that suggests a name the submit then
//! refuses is worse than one that suggests nothing: the operator
//! picks the candidate it recommended and gets an error for it.
//!
//! So the rules are not restated here. Candidacy is
//! `complete::mention_survives_submit` (in root, not secret-shaped,
//! a regular file) plus `complete::ignored_paths` (the project's
//! own gitignore, checked in batches so a large tree does not spawn
//! one Git process per candidate), and a chat is
//! `session::chat_reference`'s shape: a dot directory whose
//! `segments` hold exactly one session.
//!
//! Two sources, one list each, because they resolve differently: a
//! file's bytes enter the provider-bound text, a chat enters it as a
//! pointer. The operator sees which is which before choosing.

use super::{json_string, selected, Failure, Host, Params};
use crate::complete as completion;
use std::path::{Path, PathBuf};

/// Directory names the picker never walks into. Not a security
/// boundary — `mention_survives_submit` is — but a budget: `target/`
/// and `node_modules/` are thousands of files nobody mentions, and a
/// picker that spends ten thousand stats to answer a keystroke is
/// unusable in exactly the repositories that need it most.
const SKIP_DIRS: [&str; 6] = [".git", "node_modules", "target", "vendor", "dist", ".venv"];

/// How deep the walk goes. A mention is a deliberate reference to a
/// file the operator is thinking about; anything past this depth is
/// better typed than picked.
const MAX_DEPTH: usize = 6;

/// How many entries the walk may visit before it stops. Bounded so a
/// stray `~` project or a generated tree cannot make the endpoint
/// hang; the cap is on the walk, not on the answer.
const MAX_VISITED: usize = 20_000;

/// How many files and chats the picker shows.
const MAX_FILES: usize = 40;
const MAX_CHATS: usize = 12;

/// `GET /api/v0/mentions` — candidates for the composer's `@` picker.
///
/// `q` is the text after the `@` being typed: a case-insensitive
/// substring match on the path, ranked so a basename hit comes first.
/// An empty `q` lists the project's entry points.
pub(super) fn candidates(host: &Host, params: &Params) -> Result<String, Failure> {
    let project = selected(host, params)?;
    let query = params.get("q").map(String::as_str).unwrap_or("").trim();
    let current = params.get("key").map(String::as_str).unwrap_or("");
    let files = project_files(&project.dir, query);
    let chats = project_chats(&project.dir, &project.sessions, current, query);
    Ok(format!(
        r#"{{"files":[{}],"chats":[{}]}}"#,
        files
            .iter()
            .map(|(path, spelling)| {
                format!(
                    r#"{{"path":{},"mention":{}}}"#,
                    json_string(path),
                    json_string(spelling)
                )
            })
            .collect::<Vec<_>>()
            .join(","),
        chats
            .iter()
            .map(|chat| format!(
                r#"{{"key":{},"mention":{},"bytes":{},"modified":{}}}"#,
                json_string(&chat.key),
                json_string(&chat.mention),
                chat.bytes,
                chat.modified
            ))
            .collect::<Vec<_>>()
            .join(",")
    ))
}

/// Newest segment write, in milliseconds since the epoch.
///
/// The workspace's own `modified` is in whole seconds, which is right
/// for a list a person reads ("today", "yesterday") and wrong for this
/// one: three chats written a moment apart tie at second precision, and
/// a picker whose "recent" collapses to alphabetical is not recent.
fn modified_millis(chat: &Path) -> u64 {
    std::fs::read_dir(chat.join("segments"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.metadata().ok()?.modified().ok())
        .filter_map(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|age| age.as_millis() as u64)
        .max()
        .unwrap_or(0)
}

/// One chat candidate on the wire.
struct ChatCandidate {
    key: String,
    /// The spelling the grammar accepts, as for a file: a chat
    /// directory name is a path too, so the same rule applies rather
    /// than a second, weaker one.
    mention: String,
    bytes: u64,
    /// Milliseconds since the epoch of the newest segment write: the
    /// picker's "recent" is measured, not guessed from the name.
    modified: u64,
}

fn project_files(root: &Path, query: &str) -> Vec<(String, String)> {
    let Ok(root) = std::fs::canonicalize(root) else {
        return Vec::new();
    };
    let needle = query.to_lowercase();
    let mut matches: Vec<(u8, String)> = Vec::new();
    let mut visited = 0usize;
    let mut queue: Vec<(PathBuf, String, usize)> = vec![(root.clone(), String::new(), 0)];
    while let Some((dir, prefix, depth)) = queue.pop() {
        if depth > MAX_DEPTH || visited > MAX_VISITED {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_VISITED {
                break;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            // A dot directory is a journal, a VCS, or a tool's cache —
            // never a mention target. Dot *files* (`.env`, `.gitignore`)
            // are checked below: the resolver's own rules decide, and
            // it refuses the bearer-shaped ones by name.
            let relative = format!("{prefix}{name}");
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if is_dir {
                if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
                    continue;
                }
                queue.push((entry.path(), format!("{relative}/"), depth + 1));
                continue;
            }
            if !needle.is_empty() && !relative.to_lowercase().contains(&needle) {
                continue;
            }
            let rank = if needle.is_empty() || relative.to_lowercase().starts_with(&needle) {
                0
            } else if name.to_lowercase().contains(&needle) {
                1
            } else {
                2
            };
            matches.push((rank, relative));
        }
    }
    matches.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut files = Vec::new();
    let mut cursor = 0;
    while cursor < matches.len() && files.len() < MAX_FILES {
        let end = (cursor + completion::IGNORE_BATCH_LIMIT).min(matches.len());
        let relatives: Vec<String> = matches[cursor..end]
            .iter()
            .map(|(_, path)| path.clone())
            .collect();
        let ignored = completion::ignored_paths(&root, &relatives);
        for (_, (relative, ignored)) in matches[cursor..end]
            .iter()
            .zip(relatives.into_iter().zip(ignored))
        {
            if ignored || !completion::mention_survives_submit(&root, &relative) {
                continue;
            }
            // The picker inserts the spelling the grammar accepts, not
            // the path it happens to be displayed as: a name holding a
            // space is quoted, and a name no form can express is not
            // offered at all (`session::mention_form`).
            let Some(spelling) = crate::session::mention_form(&relative) else {
                continue;
            };
            files.push((relative, spelling));
            if files.len() == MAX_FILES {
                break;
            }
        }
        cursor = end;
    }
    files
}

fn project_chats(
    root: &Path,
    sessions: &std::collections::BTreeMap<String, corelib::SessionId>,
    current: &str,
    query: &str,
) -> Vec<ChatCandidate> {
    let Ok(root) = std::fs::canonicalize(root) else {
        return Vec::new();
    };
    let needle = query.to_lowercase();
    let mut chats: Vec<ChatCandidate> = Vec::new();
    // The project's own session list is authoritative for which
    // directories are chats, so a stray directory cannot be offered
    // and a chat with a built-in name (`chat`) is not missed.
    for key in sessions.keys() {
        if key == current || key == "new" {
            continue;
        }
        let target = root.join(key);
        let Some(chat) = crate::session::chat_reference(&root, &target) else {
            continue;
        };
        if !needle.is_empty() && !chat.key.to_lowercase().contains(&needle) {
            continue;
        }
        let Some(mention) = crate::session::mention_form(&chat.key) else {
            continue;
        };
        chats.push(ChatCandidate {
            mention,
            key: chat.key,
            bytes: chat.bytes,
            modified: modified_millis(&target),
        });
    }
    // Most recently written first: a chat is offered because the
    // operator was in it recently, so an alphabetical list would put
    // the interesting one wherever its name happens to fall.
    chats.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.key.cmp(&b.key)));
    chats.truncate(MAX_CHATS);
    chats
}
