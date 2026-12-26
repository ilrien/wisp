//! `wisp queue …`: drive a queue of work items headless, and read it back.
//!
//! A queue file is the operator's own ordered list of items. `run` turns
//! each outstanding item into one headless turn in the session under the
//! given root — the same [`ChatSession::exec_turn`] `wisp exec` and
//! `wisp worker` drive — and journals every attempt's start and terminal
//! through [`queue::QueueRun`]. A killed run is resumed by running
//! the same command again: there is no separate resume mode, because
//! every run reads its own journal and continues at the first item
//! without a terminal.
//!
//! Three rules the rest of this file exists to keep:
//!
//! - **A refused queue writes nothing.** Parse, name, digest, and
//!   journal-shape failures exit before the session opens or a record
//!   lands. Exit 2 is "did not run"; exit 1 is "ran, and something in
//!   it failed"; exit 0 is "every item completed".
//! - **An item is a task, not a session line.** `exec_turn` forks on a
//!   leading `/` or `!`, so such an item would run a command — including
//!   `/fanout` — in the queue's own session. The host refuses those
//!   items the way a worker refuses such briefs.
//! - **Reading a root that never ran creates nothing.** `status` replays
//!   the journal lock-free through [`queue::read_queue`], so it is
//!   answered while a run is still writing, and an inspection never
//!   materialises a journal.
//! - **The event stream is a view, not a second truth.** `--events`
//!   writes one JSON object per record as the run journals it, so an
//!   orchestrator can follow a run without polling a terminal. The
//!   journal still holds the durable record; the stream is what the
//!   journal holds, projected.

use crate::session::{self, ChatSession};
use queue::{ItemDone, ItemRunner, Queue, QueueRun, RunId, RunReport, WorkItem};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Session root every queue verb falls back to when none is named: the
/// the default line loop and `wisp exec` use.
const DEFAULT_ROOT: &str = ".wisp-chat";

/// What one invocation of `wisp queue` is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    /// Drive the outstanding items of a queue file, headless.
    Run,
    /// Read one (or every) queue journal under a root.
    Status,
}

impl Verb {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "run" => Some(Self::Run),
            "status" => Some(Self::Status),
            _ => None,
        }
    }
}

/// A parsed argv line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) verb: Verb,
    /// The queue file (`run`) or the session root (`status`).
    pub(crate) path: PathBuf,
    /// The session root a run drives. Defaults to the queue file's
    /// parent, so `wisp queue run queues/fix.queue` journals beside the
    /// file's own directory unless told otherwise.
    pub(crate) root: PathBuf,
    /// The journal name. Defaults to the queue file's stem (`run`) or,
    /// for `status`, to every journal when absent.
    pub(crate) name: Option<String>,
    /// Text (`status`) or JSON (`status --json`) projection.
    pub(crate) json: bool,
    /// Where the run's event stream goes (`run --events`). `-` is
    /// stdout; any other path is a file the run truncates and writes.
    pub(crate) events: Option<PathBuf>,
    /// Explicitly retry items whose last terminal is Unknown
    /// (`run --retry-unknown`), including attempts that left journaled
    /// side effects. Off by default: an uncertain attempt is surfaced
    /// and left for inspection.
    pub(crate) retry_unknown: bool,
}

/// `wisp queue run <queue-file> [--session-root <dir>] [--name <queue>]
/// [--events <path>] [--retry-unknown]`
/// or `wisp queue status [session-root] [--name <queue>] [--json]`,
/// parsed without touching the filesystem. Every shape outside that
/// grammar is a usage error, so a mistyped flag can never be read as a
/// queue file.
pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    const USAGE: &str = "usage: wisp queue run <queue-file> [--session-root <dir>] [--name <queue>] [--events <path>] [--retry-unknown] | wisp queue status [session-root] [--name <queue>] [--json]";
    let Some(head) = args.first() else {
        return Err(USAGE.to_string());
    };
    let Some(verb) = Verb::parse(head) else {
        return Err(format!("unknown queue verb {head:?}; {USAGE}"));
    };
    let mut positional: Vec<String> = Vec::new();
    let mut root: Option<String> = None;
    let mut name: Option<String> = None;
    let mut json = false;
    let mut events: Option<PathBuf> = None;
    let mut retry_unknown = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--session-root" => {
                if verb != Verb::Run {
                    return Err(format!("--session-root does not apply to status; {USAGE}"));
                }
                index += 1;
                let Some(dir) = args.get(index) else {
                    return Err(format!("--session-root needs a directory; {USAGE}"));
                };
                if root.is_some() {
                    return Err(format!("--session-root given twice; {USAGE}"));
                }
                root = Some(dir.clone());
            }
            "--name" => {
                index += 1;
                let Some(queue) = args.get(index) else {
                    return Err(format!("--name needs a queue name; {USAGE}"));
                };
                if name.is_some() {
                    return Err(format!("--name given twice; {USAGE}"));
                }
                name = Some(queue.clone());
            }
            "--json" => {
                if verb != Verb::Status {
                    return Err(format!("--json does not apply to run; {USAGE}"));
                }
                json = true;
            }
            "--events" => {
                if verb != Verb::Run {
                    return Err(format!("--events does not apply to status; {USAGE}"));
                }
                index += 1;
                let Some(path) = args.get(index) else {
                    return Err(format!("--events needs a path; {USAGE}"));
                };
                if events.is_some() {
                    return Err(format!("--events given twice; {USAGE}"));
                }
                events = Some(PathBuf::from(path));
            }
            "--retry-unknown" => {
                if verb != Verb::Run {
                    return Err(format!("--retry-unknown does not apply to status; {USAGE}"));
                }
                if retry_unknown {
                    return Err(format!("--retry-unknown given twice; {USAGE}"));
                }
                retry_unknown = true;
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown queue option {other:?}; {USAGE}"));
            }
            other => {
                positional.push(other.to_string());
            }
        }
        index += 1;
    }
    match verb {
        Verb::Run => {
            if positional.len() != 1 {
                return Err(format!("wisp queue run takes one queue file; {USAGE}"));
            }
            let file = PathBuf::from(&positional[0]);
            let root = root.map_or_else(
                || {
                    file.parent()
                        .map_or_else(|| PathBuf::from(DEFAULT_ROOT), Path::to_path_buf)
                },
                PathBuf::from,
            );
            Ok(Plan {
                verb,
                path: file,
                root,
                name,
                json: false,
                events,
                retry_unknown,
            })
        }
        Verb::Status => {
            if positional.len() > 1 {
                return Err(format!("wisp queue status takes one session root; {USAGE}"));
            }
            let root = positional
                .first()
                .map_or_else(|| PathBuf::from(DEFAULT_ROOT), PathBuf::from);
            Ok(Plan {
                verb,
                path: root.clone(),
                root,
                name,
                json,
                events: None,
                retry_unknown: false,
            })
        }
    }
}

/// Entry point for `wisp queue …`. Exit 0 is every item completed, 1 is
/// a run with a failure (or a read that failed), 2 is a refusal.
pub(crate) fn run(args: Vec<String>) -> ! {
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    match plan.verb {
        Verb::Run => run_queue(&plan),
        Verb::Status => match status(&plan) {
            Ok(text) => {
                println!("{text}");
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        },
    }
}

/// The journal directory for a queue name under a session root.
fn journal_dir(root: &Path, name: &str) -> PathBuf {
    root.join(queue::QUEUE_DIR).join(name)
}

/// The default journal name for a queue file: its stem. A stem that is
/// not a store name is a usage error naming `--name`, not a guess.
fn default_name(file: &Path) -> Result<String, String> {
    let stem = file
        .file_stem()
        .and_then(|raw| raw.to_str())
        .unwrap_or_default();
    if !queue::valid_queue_name(stem) {
        return Err(format!(
            "queue file stem {stem:?} is not a queue name; pass --name <queue>"
        ));
    }
    Ok(stem.to_string())
}

/// One headless turn per item, in the run's own session. The borrow is
/// the session the run holds for its whole run — a queue run is
/// single-writer, like the session it drives.
struct TurnRunner<'session> {
    chat: &'session mut ChatSession,
    root: PathBuf,
    session: corelib::SessionId,
}

impl TurnRunner<'_> {
    /// The tool names journaled in the session since `from` (an
    /// exclusive cursor). The queue journal's `from` cursor and the
    /// session journal's sequence numbers are the same counter, so the
    /// attempt's actual tool side effects are exactly the admitted
    /// calls in `(from, now]`. Any journal fault is returned as an
    /// error — the queue treats it as uncertain rather than retrying
    /// blind.
    fn session_effects(&self, from: Option<u64>) -> Result<Vec<String>, String> {
        let segments = self.root.join("segments");
        let mut effects: Vec<String> = Vec::new();
        corelib::segments::replay_session_dir(&segments, &self.session, |item| {
            if let corelib::journal::ReplayItem::Record(record) = item {
                let event = record.event();
                if from.is_some_and(|start| event.sequence.get() <= start) {
                    return true;
                }
                if event.kind == corelib::EventKind::CallAdmitted {
                    let text = String::from_utf8_lossy(&event.payload);
                    let first = text.lines().next().unwrap_or_default();
                    let label = first
                        .strip_prefix("tool=")
                        .filter(|name| !name.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            event
                                .call
                                .as_ref()
                                .map(|call| format!("call:{}", call.as_str()))
                        })
                        .unwrap_or_else(|| "unknown-tool".to_string());
                    // A call classified read-only by shape (fs/read,
                    // git/status, tool/read, ...) cannot have mutated
                    // the tree through its own method, so it is not an
                    // uncertain effect; every other admitted call is.
                    // The classification is the approval gate's own
                    // shape rule, so a lying catalog entry is a policy
                    // problem the gate already owns, not a queue retry
                    // decision.
                    if pluginapi::approval::destructive_class(&label).is_none() {
                        return true;
                    }
                    if !effects.contains(&label) {
                        effects.push(label);
                    }
                }
            }
            true
        })
        .map_err(|error| format!("session journal replay failed: {error}"))?;
        Ok(effects)
    }
}

impl ItemRunner for TurnRunner<'_> {
    fn run_item(&mut self, item: &WorkItem, _run: &RunId) -> Result<ItemDone, String> {
        let task = String::from_utf8_lossy(&item.task);
        // A task is a task, not a session line. `exec_turn` forks on a
        // leading `/` or `!`, so such an item would run a command in
        // the queue's own session — including `/fanout`, which would
        // nest a fan-out inside a queue with no depth cap. Refuse it
        // the way a worker refuses such a brief.
        if task.trim_start().starts_with('/') || task.trim_start().starts_with('!') {
            return Err("a queue item must be a task, not a session command".to_string());
        }
        // Headless has no approver: a pending Ask fails the item
        // instead of hanging a run nobody is watching. `exec_turn`
        // already refuses it; the queue journals that refusal.
        let reply = self.chat.exec_turn(task.as_ref())?;
        Ok(ItemDone::new(reply.clone(), reply.len() as u64))
    }

    fn cursor(&self) -> Option<u64> {
        self.chat.high_water()
    }

    fn journaled_effects(&self, from: Option<u64>) -> Result<Vec<String>, String> {
        self.session_effects(from)
    }
}

/// Drives one queue file to close. Prints one line per item plus the
/// run's totals; exits 0 only when every item completed.
fn run_queue(plan: &Plan) -> ! {
    let name = match plan.name.clone() {
        Some(name) => name,
        None => match default_name(&plan.path) {
            Ok(name) => name,
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
        },
    };
    let queue = match Queue::read_file(&name, &plan.path) {
        Ok(queue) => queue,
        Err(error) => {
            eprintln!("queue refused: {error}");
            std::process::exit(2);
        }
    };
    let live = crate::provider_selection::discover_live(Some(&plan.root)).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    // The parse above already refused, so creating the root here
    // cannot journal a prefix of a bad queue — the same order `wisp
    // exec` uses.
    std::fs::create_dir_all(&plan.root).unwrap_or_else(|error| {
        eprintln!(
            "cannot create session root {}: {error}",
            plan.root.display()
        );
        std::process::exit(1);
    });
    let mut chat = ChatSession::open(&plan.root, live).unwrap_or_else(|error| {
        eprintln!("queue session failed: {error}");
        std::process::exit(1);
    });
    let stop = crate::stop::StopFlag::new();
    crate::stop::install_sigint(&stop);
    chat.set_exec_stop(&stop);
    let queue_stop = queue::StopFlag::from_shared(stop.shared());
    let policy = chat.run_policy();
    let dir = journal_dir(&plan.root, &name);
    let queue_run = QueueRun::open(
        &dir,
        corelib::SessionId::new("chat").expect("static session id"),
        corelib::BranchId::new("b").expect("static branch"),
        queue::JournalConfig::default(),
        &queue,
    )
    .unwrap_or_else(|error| {
        eprintln!("queue refused: {error}");
        std::process::exit(2);
    });
    let session_id = chat.session_id();
    let mut runner = TurnRunner {
        chat: &mut chat,
        root: plan.root.clone(),
        session: session_id,
    };
    // The event stream opens *after* the queue parsed and the journal
    // opened: a refused run writes nothing at all, not even an empty
    // stream file.
    let events_to_stdout = plan.events.as_deref() == Some(Path::new("-"));
    let queue_run = match plan.events.as_deref() {
        Some(path) => {
            let writer = EventWriter::open(path).unwrap_or_else(|error| {
                eprintln!("{error}");
                std::process::exit(1);
            });
            queue_run.with_sink(writer)
        }
        None => queue_run,
    }
    .with_retry_unknown(plan.retry_unknown);
    // Ctrl-C raises the shared latch: the active session turn cancels,
    // the in-flight attempt settles `Unknown`, the run closes `stopped`
    // with the rest pending, and the next `wisp queue run` continues.
    let report = queue_run
        .run(&queue, policy, &queue_stop, &mut runner)
        .unwrap_or_else(|error| {
            eprintln!("queue run failed: {error}");
            std::process::exit(1);
        });
    // With the stream on stdout, the human report goes to stderr: a
    // pipe into `jq` must see NDJSON and nothing else.
    if events_to_stdout {
        let mut stderr = std::io::stderr();
        print_report(&plan.root, &name, &report, &mut stderr);
    } else {
        let mut stdout = std::io::stdout();
        print_report(&plan.root, &name, &report, &mut stdout);
    }
    if report.failed == 0 && report.unknown == 0 && report.pending == 0 && !report.stopped {
        std::process::exit(0);
    }
    std::process::exit(1);
}

/// Where a run's event stream goes: one JSON object per record, one
/// line each, flushed as it goes so a consumer watching the stream
/// sees a transition while the run is still running.
///
/// A file is truncated when the run opens it — the stream describes
/// *this* run — and stdout is left alone, so `--events -` keeps stdout
/// pure NDJSON for a pipe.
struct EventWriter {
    file: Option<std::io::BufWriter<std::fs::File>>,
}

impl EventWriter {
    /// Opens the stream. `-` is stdout; any other path is a file the
    /// run truncates. The file is opened *after* the queue parsed and
    /// the journal opened, so a refused run writes nothing at all.
    fn open(path: &Path) -> Result<Self, String> {
        if path == Path::new("-") {
            return Ok(Self { file: None });
        }
        let file = std::fs::File::create(path)
            .map_err(|error| format!("queue events: write {}: {error}", path.display()))?;
        Ok(Self {
            file: Some(std::io::BufWriter::new(file)),
        })
    }

    /// Writes one record as one line.
    fn write(&mut self, record: &queue::QueueRecord) {
        let line = queue::record_to_json(record);
        match self.file.as_mut() {
            Some(file) => {
                if file.write_all(line.as_bytes()).is_err() || file.write_all(b"\n").is_err() {
                    return;
                }
                // Flushed per record: a consumer tailing the file must
                // see the transition, not wait for the run to end.
                let _ = file.flush();
            }
            None => println!("{line}"),
        }
    }
}

impl queue::RecordSink for EventWriter {
    fn record(&mut self, record: &queue::QueueRecord) {
        self.write(record);
    }
}

/// One line per item from the journal just written, plus the run's
/// totals. The lines come from a fresh replay rather than the report
/// so the output is what was journaled, including the interrupted
/// attempts a resumed run settled as unknown.
fn print_report(root: &Path, name: &str, report: &RunReport, out: &mut dyn std::io::Write) {
    let projection = queue::read_queue(
        &journal_dir(root, name),
        &corelib::SessionId::new("chat").expect("static session id"),
    )
    .unwrap_or_else(|error| {
        eprintln!("queue journal unreadable after the run: {error}");
        std::process::exit(1);
    });
    for item in &projection.items {
        let detail = match item.state {
            queue::ItemState::Completed => format!("completed ({} bytes)", item.bytes),
            queue::ItemState::Failed => format!("failed: {}", first_line(&item.last_reason)),
            queue::ItemState::Unknown if !item.effects.is_empty() => format!(
                "unknown (uncertain effects: {}): {}",
                item.effects.join(", "),
                first_line(&item.last_reason)
            ),
            queue::ItemState::Unknown => format!("unknown: {}", first_line(&item.last_reason)),
            queue::ItemState::Interrupted => "interrupted (no terminal journaled)".to_string(),
            queue::ItemState::Pending => "pending".to_string(),
        };
        let _ = writeln!(out, "item {} — {detail}", item.id.as_str());
    }
    let _ = writeln!(
        out,
        "queue {name} {}: {} completed, {} failed, {} unknown, {} pending of {}{}",
        report.run.as_str(),
        report.completed,
        report.failed,
        report.unknown,
        report.pending,
        report.completed + report.failed + report.unknown + report.pending,
        if report.stopped {
            " (stopped early)"
        } else {
            ""
        },
    );
}

/// Reads one (or every) queue journal under a root. A root with no
/// journal answers without creating one; a journal that will not
/// replay is unreadable, not empty.
fn status(plan: &Plan) -> Result<String, String> {
    let names = journal_names(plan)?;
    let mut blocks = Vec::with_capacity(names.len());
    for name in &names {
        let projection = queue::read_queue(
            &journal_dir(&plan.root, name),
            &corelib::SessionId::new("chat").expect("static session id"),
        )
        .map_err(|error| {
            format!(
                "queue journal at {} is unreadable: {error}",
                journal_dir(&plan.root, name).display()
            )
        })?;
        blocks.push(render_queue(name, &projection, plan.json));
    }
    if plan.json && names.len() != 1 {
        return Ok(format!("{{\"queues\":[{}]}}", blocks.join(",")));
    }
    Ok(blocks.join("\n"))
}

/// Which journals a status reads: the named one, or every journal
/// under `<root>/queues` in sorted order.
fn journal_names(plan: &Plan) -> Result<Vec<String>, String> {
    if let Some(name) = plan.name.clone() {
        if !queue::valid_queue_name(&name) {
            return Err(format!("--name {name:?} is not a queue name"));
        }
        let dir = journal_dir(&plan.root, &name);
        if !dir.is_dir() {
            // A named queue that does not exist is a REFUSAL, not an
            // empty read. Returning no blocks made `wisp queue status
            // --name typo` print nothing and exit 0, so a mistyped or
            // stale name was indistinguishable from a real queue with
            // no items — and a script that gates on the exit status treated
            // the absence as a clean read. The unnamed form keeps the
            // permissive behaviour, because there absence covers every
            // queue rather than one named object.
            return Err(format!(
                "--name {name:?} names no queue under {}",
                plan.root.join(queue::QUEUE_DIR).display()
            ));
        }
        return Ok(vec![name]);
    }
    let queues = plan.root.join(queue::QUEUE_DIR);
    let mut names = Vec::new();
    let entries = match std::fs::read_dir(&queues) {
        Ok(entries) => entries,
        Err(_) => return Ok(Vec::new()),
    };
    for entry in entries {
        let entry = entry.map_err(|error| format!("queue listing failed: {error}"))?;
        if entry
            .file_type()
            .map_err(|error| format!("queue listing failed: {error}"))?
            .is_dir()
        {
            if let Some(name) = entry.file_name().to_str() {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    Ok(names)
}

/// One queue's projection, as text or JSON. Text shows every item with
/// its state, its attempt count, and the last run that touched it;
/// JSON shows the same facts for a script.
fn render_queue(name: &str, projection: &queue::QueueProjection, json: bool) -> String {
    if json {
        return render_json(name, projection);
    }
    let mut lines = vec![format!("queue: {name}")];
    for run in &projection.runs {
        lines.push(format!(
            "  {}: {} ({} completed, {} failed, {} unknown)",
            run.run.as_str(),
            if run.closed {
                if run.stopped {
                    "closed (stopped early)"
                } else {
                    "closed"
                }
            } else {
                "open (interrupted)"
            },
            run.completed,
            run.failed,
            run.unknown,
        ));
    }
    let (mut completed, mut failed, mut unknown, mut pending) = (0, 0, 0, 0);
    for item in &projection.items {
        match item.state {
            queue::ItemState::Completed => completed += 1,
            queue::ItemState::Failed => failed += 1,
            queue::ItemState::Unknown => unknown += 1,
            queue::ItemState::Interrupted | queue::ItemState::Pending => pending += 1,
        }
        let effect_note = if item.effects.is_empty() {
            String::new()
        } else {
            format!(" (uncertain effects: {})", item.effects.join(", "))
        };
        let mut line = format!(
            "  {}: {}{} — attempts {}, last {}",
            item.id.as_str(),
            item.state.as_str(),
            effect_note,
            item.attempts,
            item.last_run
                .as_ref()
                .map_or("-".to_string(), |run| run.as_str().to_string()),
        );
        if !item.last_reason.is_empty() {
            line.push_str(": ");
            line.push_str(&first_line(&item.last_reason));
        }
        lines.push(line);
    }
    lines.push(format!(
        "  totals: {completed} completed, {failed} failed, {unknown} unknown, {pending} pending of {}",
        projection.items.len()
    ));
    lines.join("\n")
}

fn render_json(name: &str, projection: &queue::QueueProjection) -> String {
    let mut items = Vec::with_capacity(projection.items.len());
    for item in &projection.items {
        let effects = item
            .effects
            .iter()
            .map(|tool| format!("\"{}\"", session::json_escape(tool)))
            .collect::<Vec<_>>()
            .join(",");
        items.push(format!(
            "{{\"id\":\"{}\",\"state\":\"{}\",\"attempts\":{},\"last_run\":{},\"reason\":\"{}\",\"bytes\":{},\"to\":{},\"effects\":[{}]}}",
            session::json_escape(item.id.as_str()),
            item.state.as_str(),
            item.attempts,
            match item.last_run.as_ref() {
                Some(run) => format!("\"{}\"", session::json_escape(run.as_str())),
                None => "null".to_string(),
            },
            session::json_escape(&first_line(&item.last_reason)),
            item.bytes,
            match item.to {
                Some(sequence) => sequence.to_string(),
                None => "null".to_string(),
            },
            effects,
        ));
    }
    let mut runs = Vec::with_capacity(projection.runs.len());
    for run in &projection.runs {
        runs.push(format!(
            "{{\"run\":\"{}\",\"closed\":{},\"stopped\":{},\"completed\":{},\"failed\":{},\"unknown\":{}}}",
            session::json_escape(run.run.as_str()),
            run.closed,
            run.stopped,
            run.completed,
            run.failed,
            run.unknown,
        ));
    }
    format!(
        "{{\"queue\":\"{}\",\"items\":[{}],\"runs\":[{}]}}",
        session::json_escape(name),
        items.join(","),
        runs.join(",")
    )
}

/// First line, bounded: a reason shown in full is a journal dump, not
/// a status line.
fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn run_needs_exactly_one_queue_file() {
        let refused = plan(&words(&["run", "a.queue", "b.queue"])).expect_err("two files refuse");
        assert!(refused.contains("one queue file"), "{refused}");
        assert!(plan(&words(&["run"])).is_err(), "no file refuses");
    }

    #[test]
    fn run_defaults_the_root_to_the_files_parent() {
        let plan = plan(&words(&["run", "queues/fix.queue"])).expect("the plan parses");
        assert_eq!(plan.root, PathBuf::from("queues"));
        assert_eq!(plan.path, PathBuf::from("queues/fix.queue"));
        assert_eq!(plan.name, None);
    }

    #[test]
    fn run_rejects_unknown_flags_before_touching_anything() {
        assert!(plan(&words(&["run", "a.queue", "--json"])).is_err());
        assert!(plan(&words(&["run", "a.queue", "--bogus"])).is_err());
        assert!(plan(&words(&["status", "root", "--session-root", "x"])).is_err());
        assert!(plan(&words(&["frobnicate"])).is_err());
        assert!(plan(&[]).is_err());
    }

    #[test]
    fn run_takes_an_events_path_and_status_does_not() {
        let parsed = plan(&words(&["run", "a.queue", "--events", "stream.ndjson"]))
            .expect("the plan parses");
        assert_eq!(parsed.events, Some(PathBuf::from("stream.ndjson")));
        assert!(
            plan(&words(&["run", "a.queue", "--events"])).is_err(),
            "an events flag with no path refuses"
        );
        assert!(
            plan(&words(&[
                "run", "a.queue", "--events", "a", "--events", "b"
            ]))
            .is_err(),
            "two events paths refuse"
        );
        assert!(
            plan(&words(&["status", "root", "--events", "a"])).is_err(),
            "the stream is a run's, not a status's"
        );
        assert!(
            plan(&words(&["run", "a.queue", "--retry-unknown"]))
                .expect("the explicit retry parses")
                .retry_unknown,
            "the retry flag belongs to run"
        );
        assert!(
            plan(&words(&[
                "run",
                "a.queue",
                "--retry-unknown",
                "--retry-unknown"
            ]))
            .is_err(),
            "a repeated retry flag refuses"
        );
        assert!(
            plan(&words(&["status", "root", "--retry-unknown"])).is_err(),
            "the retry flag is a run's, not a status's"
        );
    }

    #[test]
    fn status_takes_an_optional_root_name_and_json() {
        let bare = plan(&words(&["status"])).expect("bare status parses");
        assert_eq!(bare.root, PathBuf::from(DEFAULT_ROOT));
        assert_eq!(bare.name, None);
        assert!(!bare.json);
        let full =
            plan(&words(&["status", "r", "--name", "q", "--json"])).expect("full status parses");
        assert_eq!(full.root, PathBuf::from("r"));
        assert_eq!(full.name, Some("q".to_string()));
        assert!(full.json);
        assert!(
            plan(&words(&["status", "a", "b"])).is_err(),
            "two roots refuse"
        );
    }

    #[test]
    fn bad_stems_name_the_repair() {
        assert!(default_name(Path::new("queues/has space.queue")).is_err());
        assert!(default_name(Path::new("queues/ok.queue")).is_ok());
    }

    /// A named queue that does not exist is refused, not reported empty.
    ///
    /// `journal_names` returned no names as soon as the named
    /// directory was absent, so `wisp queue status --name typo` printed
    /// nothing and exited 0: a mistyped or stale name was
    /// indistinguishable from a real queue with no items, and a script
    /// that gates on the exit status read the absence as a clean
    /// result. The unnamed form stays permissive — there, absence covers
    /// every queue rather than one named object.
    #[test]
    fn status_refuses_a_named_queue_that_does_not_exist() {
        let dir = testsupport::scratch::scratch("wisp-queue-status-named");
        let plan = Plan {
            verb: Verb::Status,
            path: dir.as_path().to_path_buf(),
            root: dir.as_path().to_path_buf(),
            name: Some("missing".to_string()),
            json: false,
            events: None,
            retry_unknown: false,
        };
        let error = status(&plan).expect_err("a named queue that does not exist is refused");
        assert!(
            error.contains("\"missing\" names no queue"),
            "the refusal names the queue it looked for: {error}"
        );
    }

    #[test]
    fn status_reads_nothing_when_nothing_ran() {
        let dir = testsupport::scratch::scratch("wisp-queue-status");
        let plan = Plan {
            verb: Verb::Status,
            path: dir.as_path().to_path_buf(),
            root: dir.as_path().to_path_buf(),
            name: None,
            json: false,
            events: None,
            retry_unknown: false,
        };
        let text = status(&plan).expect("an unrereadable root is empty, not an error");
        assert_eq!(text, "");
        assert!(
            !dir.as_path().join(queue::QUEUE_DIR).exists(),
            "the read created nothing"
        );
    }
}
