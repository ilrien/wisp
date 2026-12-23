//! The session's branch tree (`docs/design/session-branch-v0.md`).
//!
//! A branch is a **parent pointer on the turn markers**. The journal
//! is linear and append-only, and the markers' parent pointers are
//! what make the turns a tree: a fork moves the session's tip to an
//! earlier marker and rewrites nothing, so the path the session leaves
//! stays in the journal with its own turns.
//!
//! A branch that is left is **summarised**, and the summary is what
//! says what that path was doing without re-reading it. The summary is
//! a ledger and not a narrative: it says what was asked on the branch
//! and what came back, and it cannot claim more than the journal
//! holds.
//!
//! Nothing here reads a wall clock and nothing here writes: the
//! journal is the only truth, and the tree is read out of it.

use corelib::journal::ReplayItem;
use corelib::segments::replay_session_dir;
use corelib::{EventKind, Sequence, SessionId};
use looplib::{TurnMarker, TurnTree};
use std::path::Path;

/// Largest text one line contributes to a branch summary.
///
/// A branch can hold a very long line — a pasted file, a wall of shell
/// output — and a summary that quotes it whole is a summary nobody
/// reads. The bound is on the *summary*, not on the journal: the
/// journal keeps every byte.
pub const MAX_LINE_CHARS: usize = 160;

/// Largest number of tree rows `/tree` prints.
///
/// A session with a thousand turns is a wall, and a wall is not a
/// view. The rows shown are the **newest** ones — the tip of the path
/// the session is on is the row an operator is looking for — and the
/// count of what was left out is said out loud.
pub const MAX_TREE_ROWS: usize = 50;

/// One turn of a branch, as the branch's own record of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnDigest {
    /// The turn's number.
    pub turn: u32,
    /// How the turn ended.
    pub outcome: String,
    /// The turn's lines: what was asked and what came back, in order.
    pub lines: Vec<String>,
}

impl TurnDigest {
    /// The turn's one-line summary.
    pub fn summary(&self) -> String {
        let mut out = format!("turn {} {}", self.turn, self.outcome);
        for line in &self.lines {
            out.push_str("; ");
            out.push_str(line);
        }
        out
    }
}

/// The tree as lines: one per turn, oldest first.
///
/// A turn that is not on the path the session continues on is marked
/// `abandoned`, and the path's tip is marked `current`. The marks are
/// the point of the view: the journal holds every turn, and the tree
/// says which of them the session is on.
pub fn render(tree: &TurnTree, current: Option<Sequence>) -> Vec<String> {
    let path: Vec<Sequence> = current
        .map(|at| {
            tree.path_to(at)
                .iter()
                .map(|node| node.at)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    tree.nodes()
        .iter()
        .map(|node| {
            let parent = node
                .parent
                .and_then(|at| tree.at(at))
                .map(|parent| format!("t{}", parent.turn))
                .unwrap_or_else(|| "root".to_string());
            let mut line = format!("  t{} {}  parent {parent}", node.turn, node.outcome.word());
            if !path.contains(&node.at) {
                line.push_str("  abandoned");
            }
            if current == Some(node.at) {
                line.push_str("  current");
            }
            line
        })
        .collect()
}

/// The rows `/tree` shows, newest first when there are too many.
///
/// The rows are the newest ones because the tip of the path is what
/// the operator is looking for, and the count of what was left out is
/// returned with them: a truncated view that does not say it is
/// truncated is a lie.
pub fn visible_rows(lines: &[String]) -> (Vec<String>, usize) {
    if lines.len() <= MAX_TREE_ROWS {
        return (lines.to_vec(), 0);
    }
    let hidden = lines.len() - MAX_TREE_ROWS;
    let start = lines.len() - MAX_TREE_ROWS;
    (lines[start..].to_vec(), hidden)
}

/// The turns of a branch, read out of the journal in one walk.
///
/// A turn's frames are the ones between its parent's marker and its
/// own, so the walk buffers a turn's lines until its marker says which
/// turn they were; a turn that is not wanted is dropped and the walk
/// continues. One walk, because a journal is read once: at scale it is
/// the largest thing in the room.
pub fn digests(
    segments: &Path,
    session: &SessionId,
    wanted: &[Sequence],
) -> Result<Vec<TurnDigest>, String> {
    let mut digests: Vec<TurnDigest> = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    replay_session_dir(segments, session, |item| {
        let ReplayItem::Record(record) = item else {
            return true;
        };
        let event = record.event();
        match event.kind {
            EventKind::Message => {
                // A call's output is a tool's result, not a line of the
                // conversation: the branch's story is what was asked and
                // what came back.
                if event.call.is_none() {
                    let text = String::from_utf8_lossy(&event.payload);
                    lines.push(format!("assistant: {}", bounded(&text)));
                }
            }
            EventKind::Custom => {
                if let Some(note) = note_body(&event.payload, looplib::USER_NOTE_SCHEMA) {
                    lines.push(format!("you: {}", bounded(&note)));
                } else if let Some(body) = note_body(&event.payload, looplib::STEER_NOTE_SCHEMA) {
                    // A steered message is a prompt from a supervisor:
                    // it is the operator's line as far as the branch's
                    // story is concerned.
                    if let Some((_token, message)) = body.split_once('\n') {
                        lines.push(format!("you: {}", bounded(message)));
                    }
                } else if let Some(marker) = TurnMarker::parse(&event.payload, event.sequence) {
                    if wanted.contains(&marker.at) {
                        digests.push(TurnDigest {
                            turn: marker.turn,
                            outcome: marker.outcome.word().to_string(),
                            lines: lines.clone(),
                        });
                    }
                    lines.clear();
                }
            }
            _ => {}
        }
        true
    })
    .map_err(|error| format!("branch read failed: {error}"))?;
    Ok(digests)
}

/// The summaries of the abandoned branches the journal holds.
///
/// The summary is what says what a branch was doing, so a reader of
/// the tree can be told the story as well as the shape.
pub fn summaries(segments: &Path, session: &SessionId) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    replay_session_dir(segments, session, |item| {
        let ReplayItem::Record(record) = item else {
            return true;
        };
        let event = record.event();
        if event.kind != EventKind::Custom {
            return true;
        }
        let text = String::from_utf8_lossy(&event.payload);
        if let Some(body) = text
            .strip_prefix(looplib::ABANDONED_SCHEMA)
            .and_then(|body| body.strip_prefix('\n'))
        {
            out.push(body.to_string());
        }
        true
    })
    .map_err(|error| format!("branch read failed: {error}"))?;
    Ok(out)
}

/// The summary of an abandoned branch: one line per turn.
///
/// The summary is a ledger and not a narrative. It says what was asked
/// on the branch and what came back, and it cannot claim more than the
/// journal holds — which is the point: the branch is still in the
/// journal, and this is what lets a reader know it without reading it.
pub fn summarise(digests: &[TurnDigest]) -> String {
    if digests.is_empty() {
        return "the branch held no turns".to_string();
    }
    digests
        .iter()
        .map(|digest| digest.summary())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The header the summary is journaled under: the turns it covers.
///
/// The header names the turns, so a reader knows *what* is being
/// described and not only that something was.
pub fn header(digests: &[TurnDigest]) -> String {
    match (digests.first(), digests.last()) {
        (Some(first), Some(last)) => {
            format!(
                "turns={}..{} count={}",
                first.turn,
                last.turn,
                digests.len()
            )
        }
        _ => "turns=none count=0".to_string(),
    }
}

/// One line of a turn's summary, bounded so a branch's summary cannot
/// grow without limit.
fn bounded(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= MAX_LINE_CHARS {
        return text.to_string();
    }
    let head: String = text.chars().take(MAX_LINE_CHARS).collect();
    format!("{head}...")
}

/// The body of a note frame, or `None` when the frame is another kind
/// of custom entry.
fn note_body(payload: &[u8], schema: &str) -> Option<String> {
    let text = String::from_utf8_lossy(payload);
    text.strip_prefix(schema)
        .and_then(|body| body.strip_prefix('\n'))
        .map(|body| body.to_string())
}
