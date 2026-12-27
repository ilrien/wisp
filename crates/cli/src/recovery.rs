//! Record and reverse bounded text edits using the existing fs/edit tool.

use std::collections::VecDeque;
use std::path::Path;

const MAX_CONTEXT: usize = 4096;
const MAX_LIST: usize = 32;

pub(crate) struct EditReceipt {
    pub call: String,
    root: String,
    pub path: String,
    pub(crate) before: String,
    pub(crate) after: String,
}

pub(crate) struct EditProbe {
    receipt: EditReceipt,
    predicted: String,
}

/// A recorded edit's attribution for a working-tree review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RecordedEdit {
    pub call: String,
    pub path: String,
    /// 1-based inclusive line range in the current working file while the
    /// recorded post-edit lines still match it uniquely on line boundaries.
    pub lines: Option<(usize, usize)>,
}

impl EditProbe {
    pub(crate) fn capture(root: &Path, call: &str, args: &[u8]) -> Option<Self> {
        let fields = provider::parse_json(args).ok()?;
        let path = fields.get("path")?.as_str()?;
        let old = fields.get("expected")?.as_str()?;
        let new = fields.get("replacement")?.as_str()?;
        Self::capture_edit(root, call, path, old, new)
    }

    pub(crate) fn capture_edit(
        root: &Path,
        call: &str,
        path: &str,
        old: &str,
        new: &str,
    ) -> Option<Self> {
        let root = root.canonicalize().ok()?;
        let path = local_file(&root, path).ok()?;
        let before = read_text(&root, &path).ok()?;
        let at = unique_match(&before, old)?;
        if old == new {
            return None;
        }
        let end = at + old.len();
        let start_line = before[..at].rfind('\n').map_or(0, |index| index + 1);
        let end_line = before[end..]
            .find('\n')
            .map_or(before.len(), |index| end + index + 1);
        let after = format!("{}{new}{}", &before[start_line..at], &before[end..end_line]);
        let source = &before[start_line..end_line];
        if after.is_empty() || after.len() > MAX_CONTEXT || source.len() > MAX_CONTEXT {
            return None;
        }
        let predicted = format!("{}{after}{}", &before[..start_line], &before[end_line..]);
        Some(Self {
            receipt: EditReceipt {
                call: call.into(),
                root: root.to_str()?.into(),
                path,
                before: source.into(),
                after,
            },
            predicted,
        })
    }

    pub(crate) fn verify(self) -> Option<EditReceipt> {
        let root = Path::new(&self.receipt.root);
        let path = local_file(root, &self.receipt.path).ok()?;
        let current = read_text(root, &path).ok()?;
        (current == self.predicted).then_some(self.receipt)
    }
}

impl EditReceipt {
    pub(crate) fn encode(&self) -> String {
        use provider::esc;
        format!(
            r#"{{"call":{},"root":{},"path":{},"before":{},"after":{}}}"#,
            esc(&self.call),
            esc(&self.root),
            esc(&self.path),
            esc(&self.before),
            esc(&self.after),
        )
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let fields = provider::parse_json(bytes).ok()?;
        let field = |key: &str| fields.get(key)?.as_str().map(str::to_owned);
        let record = Self {
            call: field("call")?,
            root: field("root")?,
            path: field("path")?,
            before: field("before")?,
            after: field("after")?,
        };
        (!record.after.is_empty()
            && record.after.len() <= MAX_CONTEXT
            && record.before.len() <= MAX_CONTEXT
            && record.before != record.after)
            .then_some(record)
    }

    pub(crate) fn preview(&self) -> String {
        frontend::view::render_unified_diff(&self.path, &self.after, &self.before)
    }

    /// Builds a conditional inverse that the plugin checks again immediately
    /// before applying. Using the current file as the expected value also
    /// rejects changes made while the approval is open.
    pub(crate) fn inverse(&self, project: &Path) -> Result<Vec<u8>, String> {
        let root = project.canonicalize().map_err(|error| error.to_string())?;
        if root != Path::new(&self.root) {
            return Err("This edit belongs to a different project directory".into());
        }
        let path = local_file(&root, &self.path)?;
        let current = read_text(&root, &path)?;
        let at = unique_match(&current, &self.after).ok_or_else(overlap)?;
        let end = at + self.after.len();
        if (at > 0 && current.as_bytes()[at - 1] != b'\n')
            || (!self.after.ends_with('\n') && end != current.len())
        {
            return Err(overlap());
        }
        let restored = format!("{}{}{}", &current[..at], self.before, &current[end..]);
        Ok(format!(
            r#"{{"path":{},"expected":{},"replacement":{}}}"#,
            provider::esc(&path),
            provider::esc(&current),
            provider::esc(&restored),
        )
        .into_bytes())
    }
}

fn overlap() -> String {
    "Edited lines have changed or are ambiguous. Review the recorded inverse and resolve it manually.".into()
}

fn unique_match(text: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    let at = text.find(needle)?;
    // Byte windows catch overlapping occurrences too, just as fs/edit does.
    (!text.as_bytes()[at + 1..]
        .windows(needle.len())
        .any(|window| window == needle.as_bytes()))
    .then_some(at)
}

fn local_file(root: &Path, path: &str) -> Result<String, String> {
    let relative = fs::relative_scoped_path(root, path).map_err(|error| error.message)?;
    let joined = root.join(&relative);
    let canonical = joined.canonicalize().map_err(|error| error.to_string())?;
    if joined != canonical
        || relative.components().any(|part| {
            part.as_os_str() == ".git"
                || part.as_os_str() == ".wisp-chat"
                || part
                    .as_os_str()
                    .to_str()
                    .is_none_or(crate::session::is_secret_file_name)
        })
    {
        return Err("Recovery needs a regular project path without symlinks".into());
    }
    relative
        .to_str()
        .map(str::to_owned)
        .ok_or_else(|| "Recovery path is not UTF-8".into())
}

fn read_text(root: &Path, path: &str) -> Result<String, String> {
    let bytes = fs::read_edit_source(root, path).map_err(|error| error.message)?;
    if bytes.contains(&0) {
        return Err("Recovery needs a text file".into());
    }
    String::from_utf8(bytes).map_err(|_| "Recovery needs a UTF-8 text file".into())
}

pub(crate) fn read(
    segments: &Path,
    session: &corelib::SessionId,
    selection: Option<&str>,
) -> Result<VecDeque<EditReceipt>, String> {
    collect(segments, session, selection, true)
}

fn collect(
    segments: &Path,
    session: &corelib::SessionId,
    selection: Option<&str>,
    reject_torn_tail: bool,
) -> Result<VecDeque<EditReceipt>, String> {
    use corelib::journal::ReplayItem;
    let mut edits = VecDeque::new();
    let mut torn_tail = false;
    corelib::segments::replay_session_dir(segments, session, |item| {
        match item {
            ReplayItem::RecoveredTail(_) => {
                if reject_torn_tail {
                    torn_tail = true;
                }
            }
            ReplayItem::Record(record) => {
                let event = record.event();
                if event.kind == corelib::EventKind::Custom {
                    if let Some(body) = event
                        .payload
                        .strip_prefix(looplib::EDIT_RECEIPT_SCHEMA.as_bytes())
                        .and_then(|body| body.strip_prefix(b"\n"))
                    {
                        if let Some(receipt) = EditReceipt::decode(body) {
                            if selection.is_none_or(|call| receipt.call == call) {
                                if edits.len() == MAX_LIST {
                                    edits.pop_front();
                                }
                                edits.push_back(receipt);
                            }
                        }
                    }
                }
            }
        }
        true
    })
    .map_err(|error| error.to_string())?;
    if torn_tail {
        return Err("Journal has an incomplete tail. Repair it before recovering an edit.".into());
    }
    Ok(edits)
}

fn line_range(text: &str, needle: &str) -> Option<(usize, usize)> {
    let at = unique_match(text, needle)?;
    let end = at + needle.len();
    if (at > 0 && text.as_bytes()[at - 1] != b'\n')
        || (!needle.ends_with('\n') && end != text.len())
    {
        return None;
    }
    let start = text[..at].bytes().filter(|byte| *byte == b'\n').count() + 1;
    let count =
        needle.bytes().filter(|byte| *byte == b'\n').count() + usize::from(!needle.ends_with('\n'));
    Some((start, start + count.saturating_sub(1)))
}

/// Resolves recorded receipts to current working-file line ranges.
pub(crate) fn recorded_edits(project: &Path, receipts: &[EditReceipt]) -> Vec<RecordedEdit> {
    let Ok(root) = project.canonicalize() else {
        return Vec::new();
    };
    receipts
        .iter()
        .filter(|receipt| Path::new(&receipt.root) == root.as_path())
        .map(|receipt| {
            let lines = local_file(&root, &receipt.path)
                .ok()
                .and_then(|path| read_text(&root, &path).ok())
                .and_then(|current| line_range(&current, &receipt.after));
            RecordedEdit {
                call: receipt.call.clone(),
                path: receipt.path.clone(),
                lines,
            }
        })
        .collect()
}

/// Best-effort attribution for working-tree review. A torn journal tail keeps
/// the receipts before it; an unreadable journal attributes nothing.
pub(crate) fn review_marks(
    segments: &Path,
    session: &corelib::SessionId,
    project: &Path,
) -> Vec<RecordedEdit> {
    let Ok(edits) = collect(segments, session, None, false) else {
        return Vec::new();
    };
    let edits: Vec<EditReceipt> = edits.into_iter().collect();
    recorded_edits(project, &edits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receipt_round_trips_quoted_and_multibyte_text() {
        let receipt = EditReceipt {
            call: "call-1".into(),
            root: "/fixture".into(),
            path: "notes \"one\".txt".into(),
            before: "α\n".into(),
            after: "β\n".into(),
        };
        let decoded = EditReceipt::decode(receipt.encode().as_bytes()).unwrap();
        assert_eq!(decoded.path, receipt.path);
        assert_eq!(decoded.before, receipt.before);
        assert_eq!(decoded.after, receipt.after);
    }

    #[test]
    fn recorded_edits_match_whole_lines_only_once_and_only_in_this_project() {
        let root = testsupport::scratch::scratch("wisp-edit-marks");
        std::fs::write(root.join("note.txt"), "keep\ndup\ndup\nfirst\nsecond\n").unwrap();
        let receipt = |root_path: &str, call: &str, after: &str| EditReceipt {
            call: call.into(),
            root: root_path.into(),
            path: "note.txt".into(),
            before: "before\n".into(),
            after: after.into(),
        };
        let canonical = root.canonicalize().unwrap();
        let canonical = canonical.to_str().unwrap();
        let marks = recorded_edits(
            root.as_path(),
            &[
                receipt(canonical, "call-1", "first\nsecond\n"),
                receipt(canonical, "call-2", "missing\n"),
                receipt(canonical, "call-3", "dup\n"),
                receipt("/elsewhere", "call-4", "first\nsecond\n"),
            ],
        );
        assert_eq!(marks.len(), 3);
        assert_eq!(marks[0].call, "call-1");
        assert_eq!(marks[0].lines, Some((4, 5)));
        assert_eq!(marks[1].lines, None, "changed lines are not attributed");
        assert_eq!(marks[2].lines, None, "ambiguous lines are not attributed");

        std::fs::write(root.join("note.txt"), "keep\nfirst\nsecond\n").unwrap();
        let boundary = recorded_edits(
            root.as_path(),
            &[receipt(canonical, "call-5", "first\nsecond\n")],
        );
        assert_eq!(boundary[0].lines, Some((2, 3)));
    }

    #[test]
    fn line_range_requires_whole_line_boundaries() {
        assert_eq!(line_range("a\nb\nc\n", "b\n"), Some((2, 2)));
        assert_eq!(line_range("a\nb\nc\n", "b\nc\n"), Some((2, 3)));
        assert_eq!(line_range("a\nb\nb\n", "b\n"), None);
        assert_eq!(line_range("prefix b\nc\n", "b\n"), None);
        assert_eq!(line_range("a\nb", "b"), Some((2, 2)));
        assert_eq!(line_range("a\nb\nrest", "b"), None);
    }

    #[test]
    fn inverse_refuses_a_receipt_from_a_different_project() {
        let root = testsupport::scratch::scratch("wisp-edit-other-root");
        std::fs::write(root.join("note.txt"), "after\n").unwrap();
        let receipt = EditReceipt {
            call: "call-1".into(),
            root: "/different/project".into(),
            path: "note.txt".into(),
            before: "before\n".into(),
            after: "after\n".into(),
        };
        assert!(receipt
            .inverse(root.as_path())
            .unwrap_err()
            .contains("different project directory"));
    }

    #[cfg(unix)]
    #[test]
    fn probe_accepts_absolute_paths_through_symlinked_ancestors() {
        let base = testsupport::scratch::scratch("wisp-edit-alias");
        let root = base.as_path().join("project");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("note.txt"), "before\n").unwrap();
        let alias = base.as_path().join("alias");
        std::os::unix::fs::symlink(&root, &alias).unwrap();
        let path = alias.join("note.txt");
        let args = format!(
            r#"{{"path":{},"expected":"before","replacement":"after"}}"#,
            provider::esc(&path.to_string_lossy())
        );
        let probe = EditProbe::capture(&root, "call-1", args.as_bytes())
            .expect("absolute path through a symlinked ancestor captures");
        std::fs::write(root.join("note.txt"), "after\n").unwrap();
        let receipt = probe.verify().expect("recorded edit verifies");
        assert_eq!(receipt.path, "note.txt");
    }

    #[test]
    fn probe_requires_the_expected_file_transition_and_refuses_ambiguous_inverses() {
        let root = testsupport::scratch::scratch("wisp-edit-receipt");
        let file = root.join("note.txt");
        std::fs::write(&file, "original\nsecond line\n").unwrap();
        let args = br#"{"path":"note.txt","expected":"original","replacement":"changed"}"#;
        assert!(EditProbe::capture(root.as_path(), "call-1", args)
            .unwrap()
            .verify()
            .is_none());
        let probe = EditProbe::capture(root.as_path(), "call-1", args).unwrap();
        std::fs::write(&file, "changed\nsecond line\n").unwrap();
        let recorded = probe.verify().unwrap();
        std::fs::write(&file, "changed\nsecond line\nchanged\n").unwrap();
        assert!(recorded
            .inverse(root.as_path())
            .unwrap_err()
            .contains("ambiguous"));
        std::fs::write(&file, "changed\noperator edit\n").unwrap();
        let args = recorded.inverse(root.as_path()).unwrap();
        let json = provider::parse_json(&args).unwrap();
        assert_eq!(
            json.get("replacement").unwrap().as_str(),
            Some("original\noperator edit\n")
        );
    }
}
