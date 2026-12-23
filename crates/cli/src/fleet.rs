//! `wisp fleet …`: run a headless fleet and read it back.
//!
//! One `Fleet` owns N isolated sessions under one observer; `run`
//! spawns them, joins them, persists every [`SessionReport`][fleet]
//! beside the session roots, and prints text rows, while `status`
//! re-reads the persisted rows without touching a journal. No
//! frontend surface by design: fleet status is rows for operators
//! who ask (fleet-share-v0).
//!
//! Three rules the rest of this file exists to keep:
//!
//! - **A refused fleet writes nothing.** Parse and bound failures
//!   exit before a thread starts or a record lands. Exit 2 is "did
//!   not run"; exit 1 is a failure or interruption; exit 0 is
//!   "every session opened clean".
//! - **Status never creates.** `status` reads the persisted rows
//!   lock-free, so it is answered while a run is still writing, and
//!   an inspection never materialises a fleet.
//! - **The status file is the observer's memory.** Reports travel
//!   over an mpsc channel to the run process; persisting them is
//!   what lets a later `status` — possibly in another process —
//!   render the same rows.
//!
//! `status --follow` is that last rule read continuously: the rows
//! file is the fleet's record and the fleet writes it as it runs, so
//! the viewport can be watched rather than re-read by hand. It ends
//! on the fleet's own `done` marker, and it paints in place only on a
//! terminal — a piped stdout is a script.

use crate::stop::{install_sigint, nap, StopFlag};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fleet::{FleetSpec, RunOutcome, ScriptEvent, SessionReport, WorkerState};

/// Session count when `--sessions` is absent: enough to show the
/// observer multiplexing, small enough to stay instant.
const DEFAULT_SESSIONS: usize = 4;
/// How many workers may run at once when `--concurrency` is absent.
///
/// The pool is the fleet's memory: a hundred workers open at once are
/// a hundred agents' worth of resident bytes at the same moment, and
/// that is the thing a machine cannot hold. The default is the
/// default session count, so the small fleet nobody asked to be
/// bounded still runs the way it always did.
const DEFAULT_CONCURRENCY: usize = 4;
/// Turn budget per session when `--turns` is absent.
const DEFAULT_TURNS: u32 = 4;
/// Fixture tool every session commits when `--tools` is absent.
const DEFAULT_TOOL: &str = "fleet/echo";
/// Persisted rows beside the `s-{i}` session roots.
const STATUS_FILE: &str = "fleet-status.tsv";

/// The marker line the fleet writes once every worker has stopped.
///
/// The rows file is the fleet's record, and the marker is the fleet's
/// own word that it is over. A follower that has to guess that from
/// the states is guessing; a follower that reads the marker knows.
const DONE_MARKER: &str = "# wisp fleet status: done";

/// The header line every rows file starts with, and what it carries.
///
/// The rows alone cannot say whether the run that wrote them is still
/// alive: a killed `wisp fleet run` leaves `done` unset forever, and a
/// follower that trusts the marker alone blocks with no way to tell a
/// running fleet from a dead one. The writer's pid rides this line, so
/// a follower can ask the operating system the question the rows
/// cannot answer. It is a comment line, so a reader that only wants
/// rows still skips it.
const RUN_HEADER_PREFIX: &str = "# wisp fleet status: run ";

/// The column names a rows file carries after the run header.
const COLUMN_HEADER: &str =
    "# wisp fleet status: session\\topened\\toutcome\\tturns\\tsettled\\tfailed\\tdenied\\terror";

/// How often the follower looks at the rows file, in milliseconds.
const DEFAULT_POLL_MS: u64 = 100;

/// The floor: a follower that spins is a follower that burns the machine.
const MIN_POLL_MS: u64 = 1;

/// The ceiling: past a minute the viewport is a poll, not a follow.
const MAX_POLL_MS: u64 = 60_000;

const USAGE: &str = "usage: wisp fleet run --dir <dir> [--sessions N] [--concurrency C] [--turns M] [--tools a,b] [--project <repo>] | wisp fleet status --dir <dir> [--table] [--follow] [--poll-ms <milliseconds>] | wisp fleet promote --dir <dir> <session>";

/// What one invocation of `wisp fleet` is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    /// Spawn the fleet headless, persist and print its rows.
    Run,
    /// Re-read persisted rows without touching a journal.
    Status,
    /// Open a worker's own session, in that worker's own journal.
    Promote,
}

impl Verb {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "run" => Some(Self::Run),
            "status" => Some(Self::Status),
            "promote" => Some(Self::Promote),
            _ => None,
        }
    }
}

/// A parsed argv line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) verb: Verb,
    /// The fleet dir: session roots live under it, rows beside them.
    pub(crate) dir: PathBuf,
    /// Session count (`run` only).
    pub(crate) sessions: usize,
    /// How many workers may run at once (`run` only).
    pub(crate) concurrency: usize,
    /// Turn budget per session (`run` only).
    pub(crate) turns: u32,
    /// Fixture tool names every session commits (`run` only).
    pub(crate) tools: Vec<String>,
    /// The repository the fleet cultivates (`run` only): each session
    /// works on its own worktree and merges back when it finishes.
    pub(crate) project: Option<PathBuf>,
    /// Render the aligned viewport rather than the key/value rows
    /// (`status` only).
    pub(crate) table: bool,
    /// Follow the fleet's rows as the fleet moves (`status` only).
    pub(crate) follow: bool,
    /// How often the follower looks, in milliseconds (`status` only).
    pub(crate) poll_ms: u64,
    /// The worker to promote (`promote` only).
    pub(crate) session: Option<String>,
}

/// `wisp fleet run --dir <dir> [--sessions N] [--turns M] [--tools a,b]`
/// or `wisp fleet status --dir <dir>`, parsed without touching the
/// filesystem. Every shape outside that grammar is a usage error, so
/// a mistyped flag can never be read as a fleet dir.
pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    let Some(head) = args.first() else {
        return Err(USAGE.to_string());
    };
    let Some(verb) = Verb::parse(head) else {
        return Err(format!("unknown fleet verb {head:?}; {USAGE}"));
    };
    let mut positional: Vec<String> = Vec::new();
    let mut dir: Option<String> = None;
    let mut sessions = DEFAULT_SESSIONS;
    let mut concurrency = DEFAULT_CONCURRENCY;
    let mut turns = DEFAULT_TURNS;
    let mut tools: Option<Vec<String>> = None;
    let mut project: Option<PathBuf> = None;
    let mut table = false;
    let mut follow = false;
    let mut poll_ms: Option<u64> = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--table" => {
                if verb != Verb::Status {
                    return Err(format!("--table does not apply here; {USAGE}"));
                }
                if table {
                    return Err(format!("--table given twice; {USAGE}"));
                }
                table = true;
            }
            "--follow" => {
                if verb != Verb::Status {
                    return Err(format!("--follow does not apply here; {USAGE}"));
                }
                if follow {
                    return Err(format!("--follow given twice; {USAGE}"));
                }
                follow = true;
            }
            "--poll-ms" => {
                if verb != Verb::Status {
                    return Err(format!("--poll-ms does not apply here; {USAGE}"));
                }
                index += 1;
                let Some(raw) = args.get(index) else {
                    return Err(format!("--poll-ms needs a number; {USAGE}"));
                };
                let value = raw
                    .parse::<u64>()
                    .map_err(|_| format!("--poll-ms needs a number; {USAGE}"))?;
                if !(MIN_POLL_MS..=MAX_POLL_MS).contains(&value) {
                    return Err(format!(
                        "--poll-ms must be between {MIN_POLL_MS} and {MAX_POLL_MS}; {USAGE}"
                    ));
                }
                poll_ms = Some(value);
            }
            "--dir" => {
                index += 1;
                let Some(dir_arg) = args.get(index) else {
                    return Err(format!("--dir needs a directory; {USAGE}"));
                };
                if dir.is_some() {
                    return Err(format!("--dir given twice; {USAGE}"));
                }
                dir = Some(dir_arg.clone());
            }
            "--sessions" => {
                if verb != Verb::Run {
                    return Err(format!("--sessions does not apply to status; {USAGE}"));
                }
                index += 1;
                let Some(count) = args.get(index) else {
                    return Err(format!("--sessions needs a count; {USAGE}"));
                };
                sessions = count
                    .parse()
                    .map_err(|_| format!("--sessions needs a number; {USAGE}"))?;
                if sessions == 0 || sessions > fleet::MAX_SESSIONS {
                    return Err(format!(
                        "--sessions must be 1..={}; {USAGE}",
                        fleet::MAX_SESSIONS
                    ));
                }
            }
            "--concurrency" => {
                if verb != Verb::Run {
                    return Err(format!("--concurrency does not apply to status; {USAGE}"));
                }
                index += 1;
                let Some(count) = args.get(index) else {
                    return Err(format!("--concurrency needs a count; {USAGE}"));
                };
                concurrency = count
                    .parse()
                    .map_err(|_| format!("--concurrency needs a number; {USAGE}"))?;
                if concurrency == 0 || concurrency > fleet::MAX_CONCURRENCY {
                    return Err(format!(
                        "--concurrency must be 1..={}; {USAGE}",
                        fleet::MAX_CONCURRENCY
                    ));
                }
            }
            "--turns" => {
                if verb != Verb::Run {
                    return Err(format!("--turns does not apply to status; {USAGE}"));
                }
                index += 1;
                let Some(budget) = args.get(index) else {
                    return Err(format!("--turns needs a budget; {USAGE}"));
                };
                turns = budget
                    .parse()
                    .map_err(|_| format!("--turns needs a number; {USAGE}"))?;
                if turns == 0 {
                    return Err(format!("--turns must be at least 1; {USAGE}"));
                }
            }
            "--tools" => {
                if verb != Verb::Run {
                    return Err(format!("--tools does not apply to status; {USAGE}"));
                }
                index += 1;
                let Some(names) = args.get(index) else {
                    return Err(format!("--tools needs a comma list; {USAGE}"));
                };
                let parsed: Vec<String> = names
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string)
                    .collect();
                if parsed.is_empty() {
                    return Err(format!("--tools needs at least one name; {USAGE}"));
                }
                tools = Some(parsed);
            }
            "--project" => {
                if verb != Verb::Run {
                    return Err(format!("--project does not apply to status; {USAGE}"));
                }
                index += 1;
                let Some(repo) = args.get(index) else {
                    return Err(format!("--project needs a directory; {USAGE}"));
                };
                if project.is_some() {
                    return Err(format!("--project given twice; {USAGE}"));
                }
                project = Some(PathBuf::from(repo));
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown fleet option {other:?}; {USAGE}"));
            }
            other => {
                positional.push(other.to_string());
            }
        }
        index += 1;
    }
    // `promote` names the worker; every other verb takes none.
    let session = if verb == Verb::Promote {
        match positional.len() {
            1 => Some(positional[0].clone()),
            _ => return Err(format!("fleet promote needs one session; {USAGE}")),
        }
    } else {
        if !positional.is_empty() {
            return Err(USAGE.to_string());
        }
        None
    };
    // The fleet dir is always explicit: a run journals N sessions
    // under it, and a default would scatter `s-{i}` roots wherever
    // the operator happened to stand.
    let Some(dir) = dir else {
        return Err(format!("--dir is required; {USAGE}"));
    };
    Ok(Plan {
        verb,
        dir: PathBuf::from(dir),
        sessions,
        concurrency,
        turns,
        tools: tools.unwrap_or_else(|| vec![DEFAULT_TOOL.to_string()]),
        project,
        table,
        follow,
        poll_ms: poll_ms.unwrap_or(DEFAULT_POLL_MS),
        session,
    })
}

fn outcome_word(outcome: &Option<RunOutcome>) -> &'static str {
    match outcome {
        None => "-",
        Some(RunOutcome::Completed) => "Completed",
        Some(RunOutcome::Cancelled) => "Cancelled",
        Some(RunOutcome::TurnLimit) => "TurnLimit",
        Some(RunOutcome::QuotaExhausted) => "QuotaExhausted",
        Some(RunOutcome::Failed) => "Failed",
    }
}

fn parse_outcome(word: &str) -> Result<Option<RunOutcome>, String> {
    match word {
        "-" => Ok(None),
        "Completed" => Ok(Some(RunOutcome::Completed)),
        "Cancelled" => Ok(Some(RunOutcome::Cancelled)),
        "TurnLimit" => Ok(Some(RunOutcome::TurnLimit)),
        "QuotaExhausted" => Ok(Some(RunOutcome::QuotaExhausted)),
        "Failed" => Ok(Some(RunOutcome::Failed)),
        other => Err(format!("fleet status: bad outcome {other:?}")),
    }
}

/// One text row per session: pixels never enter, fleet mode is
/// headless by construction.
///
/// The row carries the worker's **state** — the one word that says
/// what the operator should do next — beside the counters.
pub(crate) fn render_row(report: &SessionReport) -> String {
    let state = report.state();
    // A queued worker has not had its turn yet: the pool is full,
    // which is not a failure and not a run.
    if state == WorkerState::Queued {
        return format!("{} queued state={}", report.session, state.as_str());
    }
    if state == WorkerState::Cancelled {
        return format!(
            "{} NOT-OPENED outcome=Cancelled state=cancelled",
            report.session
        );
    }
    if !report.opened {
        return format!(
            "{} NOT-OPENED state={} error={}",
            report.session,
            WorkerState::Failed.as_str(),
            report.error.as_deref().unwrap_or("unknown")
        );
    }
    // The counts are the fleet's to know or not to know: a worker
    // that is still running has done calls the fleet cannot see, and
    // a zero for those is a number the table would be inventing.
    let counts = if report.counts_known() {
        format!(
            "turns={} settled={} failed={} denied={}",
            report.turns_completed, report.calls_settled, report.calls_failed, report.calls_denied
        )
    } else {
        "turns=- settled=- failed=- denied=-".to_string()
    };
    format!(
        "{} opened outcome={} state={} {}",
        report.session,
        outcome_word(&report.outcome),
        state.as_str(),
        counts
    )
}

/// The viewport: one aligned row per worker, and nothing else.
///
/// This is the shape a hundred workers need — one line each, the
/// state in a fixed column, and the command that promotes the worker
/// that needs a person. The worker that needs a human is the one the
/// operator can promote, and promoting it opens **that worker's own
/// journal**, not a new session.
pub(crate) fn render_table(reports: &[SessionReport], dir: &Path) -> String {
    let headers = [
        "WORKER", "STATE", "TURNS", "SETTLED", "FAILED", "DENIED", "NOTE",
    ];
    let mut rows: Vec<[String; 7]> = Vec::with_capacity(reports.len());
    for report in reports {
        let state = report.state();
        let note = if matches!(state, WorkerState::Queued | WorkerState::Cancelled) {
            // Nothing to say about a worker that has not started.
            "-".to_string()
        } else if !report.opened {
            report
                .error
                .clone()
                .unwrap_or_else(|| "unknown".to_string())
        } else if state.needs_a_human() {
            format!(
                "wisp fleet promote --dir {} {}",
                dir.display(),
                report.session
            )
        } else {
            report.error.clone().unwrap_or_else(|| "-".to_string())
        };
        // The counts are "-" while the fleet cannot see them: a
        // running worker has done calls the table has no count for,
        // and a zero there would be a number the table invented.
        let count = |value: u32| {
            if report.counts_known() {
                value.to_string()
            } else {
                "-".to_string()
            }
        };
        rows.push([
            report.session.clone(),
            state.as_str().to_string(),
            count(report.turns_completed),
            count(report.calls_settled),
            count(report.calls_failed),
            count(report.calls_denied),
            note,
        ]);
    }
    let mut widths: [usize; 7] = [0; 7];
    for (index, header) in headers.iter().enumerate() {
        widths[index] = header.len();
    }
    for row in &rows {
        for (index, cell) in row.iter().enumerate() {
            widths[index] = widths[index].max(cell.len());
        }
    }
    let render = |cells: &[String; 7]| -> String {
        let mut line = String::new();
        for (index, cell) in cells.iter().enumerate() {
            if index > 0 {
                line.push(' ');
            }
            if index + 1 == cells.len() {
                line.push_str(cell);
            } else {
                line.push_str(cell);
                for _ in cell.len()..widths[index] {
                    line.push(' ');
                }
            }
        }
        line
    };
    let mut lines = Vec::with_capacity(rows.len() + 1);
    let header_cells: [String; 7] = std::array::from_fn(|index| headers[index].to_string());
    lines.push(render(&header_cells));
    for row in &rows {
        lines.push(render(row));
    }
    lines.join("\n")
}

/// Rows in session order plus one summary line: opened count,
/// outcome buckets, and session errors.
pub(crate) fn render_report(reports: &[SessionReport]) -> String {
    let mut rows: Vec<String> = reports.iter().map(render_row).collect();
    let opened = reports.iter().filter(|report| report.opened).count();
    let completed = reports
        .iter()
        .filter(|report| report.outcome == Some(RunOutcome::Completed))
        .count();
    let failed_calls: u32 = reports.iter().map(|report| report.calls_failed).sum();
    let denied_calls: u32 = reports.iter().map(|report| report.calls_denied).sum();
    let errored = reports
        .iter()
        .filter(|report| report.error.is_some())
        .count();
    rows.push(format!(
        "fleet: {}/{} opened, {} completed, {} failed calls, {} denied calls, {} session errors",
        opened,
        reports.len(),
        completed,
        failed_calls,
        denied_calls,
        errored
    ));
    rows.join("\n")
}

/// Escapes one TSV field.
///
/// The three escapes make a field separator-safe; every other character
/// is copied through AS ITS OWN UTF-8 SELF. The walk used to be
/// byte-wise (`push(byte as char)`), which mapped each UTF-8
/// continuation byte onto its own Latin-1 scalar: a worker error naming
/// a path with `é` (0xC3 0xA9) was written as `Ã©`, read back as four
/// garbage scalars, and `wisp fleet status` printed a path that was not
/// the one the fleet failed on. Round-tripping stayed stable after that
/// — the corruption was baked into the file — which made it look like
/// the fleet had reported the string.
fn escape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    for character in field.chars() {
        match character {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn unescape(field: &str) -> Result<String, String> {
    let mut out = String::with_capacity(field.len());
    let mut characters = field.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match characters.next() {
            Some('\\') => out.push('\\'),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => {
                return Err(format!("fleet status: bad escape \\{other}"));
            }
            None => return Err("fleet status: trailing backslash".to_string()),
        }
    }
    Ok(out)
}

fn split_fields(line: &str) -> Result<Vec<String>, String> {
    // Split on unescaped tabs: an escaped character (including an
    // escaped tab) belongs to its field, never to the separator. The
    // walk is over characters, not bytes, so a multi-byte name survives
    // the split exactly as `escape` wrote it.
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut characters = line.chars();
    while let Some(character) = characters.next() {
        if character == '\\' {
            let Some(next) = characters.next() else {
                return Err("fleet status: trailing backslash".to_string());
            };
            current.push(character);
            current.push(next);
            continue;
        }
        if character == '\t' {
            fields.push(std::mem::take(&mut current));
            continue;
        }
        current.push(character);
    }
    fields.push(current);
    Ok(fields)
}

/// Encodes reports as tab-separated rows: session, opened, outcome,
/// turns, settled, failed, denied, error. The error is escaped, so a
/// session failure naming a weird path can never break the parse.
///
/// The `done` marker is the fleet's last word: it is written only by
/// the final write, after every worker has stopped, so a follower
/// knows the fleet is over without inferring it from the states.
fn encode_reports(reports: &[SessionReport], done: bool) -> String {
    let mut text = format!("{}{}\n", RUN_HEADER_PREFIX, std::process::id());
    text.push_str(COLUMN_HEADER);
    text.push('\n');
    for report in reports {
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            escape(&report.session),
            u8::from(report.opened),
            outcome_word(&report.outcome),
            report.turns_completed,
            report.calls_settled,
            report.calls_failed,
            report.calls_denied,
            escape(report.error.as_deref().unwrap_or(""))
        ));
    }
    if done {
        text.push_str(DONE_MARKER);
        text.push('\n');
    }
    text
}

fn parse_number(word: &str, what: &str) -> Result<u32, String> {
    word.parse()
        .map_err(|_| format!("fleet status: bad {what} {word:?}"))
}

/// Decodes the rows file: the reports it holds, and whether the fleet
/// said it was done.
fn decode_reports(text: &str) -> Result<(Vec<SessionReport>, bool), String> {
    let mut reports = Vec::new();
    let mut done = false;
    for (index, line) in text.lines().enumerate() {
        if line == DONE_MARKER {
            done = true;
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields = split_fields(line)?;
        if fields.len() != 8 {
            return Err(format!(
                "fleet status: line {} has {} fields, expected 8",
                index + 1,
                fields.len()
            ));
        }
        let opened = match fields[1].as_str() {
            "0" => false,
            "1" => true,
            other => return Err(format!("fleet status: bad opened flag {other:?}")),
        };
        let error = unescape(&fields[7])?;
        reports.push(SessionReport {
            session: unescape(&fields[0])?,
            opened,
            outcome: parse_outcome(&fields[2])?,
            turns_completed: parse_number(&fields[3], "turns")?,
            calls_settled: parse_number(&fields[4], "settled")?,
            calls_failed: parse_number(&fields[5], "failed")?,
            calls_denied: parse_number(&fields[6], "denied")?,
            error: if error.is_empty() { None } else { Some(error) },
        });
    }
    Ok((reports, done))
}

fn status_path(dir: &Path) -> PathBuf {
    dir.join(STATUS_FILE)
}

/// The pid of the process that wrote this rows file, when it says so.
fn run_writer(text: &str) -> Option<u32> {
    let line = text.lines().next()?;
    let pid = line.strip_prefix(RUN_HEADER_PREFIX)?;
    pid.trim().parse().ok()
}

/// Whether the process that wrote the rows file is still running.
///
/// Three answers, not two: `Some(true)` when the writer is alive,
/// `Some(false)` when it is gone, and `None` when this platform cannot
/// say. A wrong "gone" verdict would end a follower watching a live
/// fleet, so a platform without `/proc` answers nothing at all.
#[cfg(target_os = "linux")]
fn writer_is_live(pid: u32) -> Option<bool> {
    Some(Path::new("/proc").join(pid.to_string()).exists())
}

#[cfg(not(target_os = "linux"))]
fn writer_is_live(_pid: u32) -> Option<bool> {
    None
}

/// Persists rows atomically (exclusive sibling temp + rename): a
/// killed run never leaves a half status file, and `status` reads a
/// complete write or nothing.
///
/// The `done` marker rides the final write only: while the fleet runs,
/// the file holds the rows and no verdict, so a follower knows the
/// fleet is still going.
fn persist_reports(dir: &Path, reports: &[SessionReport], done: bool) -> Result<(), String> {
    let path = status_path(dir);
    let text = encode_reports(reports, done);
    let pid = std::process::id();
    for attempt in 0..100 {
        let tmp = path.with_extension(format!("{pid}-{attempt}.tmp"));
        // The temp is `O_EXCL` and pid-qualified so concurrent runs
        // never share — or hijack — each other's status file.
        let file = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!("fleet: write {}: {error}", path.display()));
            }
        };
        let write = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut file = file;
            file.write_all(text.as_bytes())?;
            drop(file);
            std::fs::rename(&tmp, &path)?;
            Ok(())
        })();
        if write.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        return write.map_err(|error| format!("fleet: write {}: {error}", path.display()));
    }
    Err(format!("fleet: write {}: temp contention", path.display()))
}

/// The canned smoke script: identical in every session, one text
/// turn plus one echo call per fixture tool, then the end. Empty-JSON
/// args pass the gate against the fixture tools' empty schemas, so
/// every call settles and the rows show it.
fn smoke_script(tools: &[String]) -> Vec<ScriptEvent> {
    let mut script = vec![ScriptEvent::Text("fleet smoke".to_string())];
    for (index, tool) in tools.iter().enumerate() {
        script.push(ScriptEvent::ToolCall {
            id: format!("smoke-{index}"),
            name: tool.clone(),
            args: b"{}".to_vec(),
        });
    }
    script.push(ScriptEvent::TurnEnd);
    script.push(ScriptEvent::RunEnd);
    script
}

fn run_fleet(plan: &Plan) -> i32 {
    let spec = FleetSpec {
        sessions: plan.sessions,
        concurrency: plan.concurrency,
        turns_each: plan.turns,
        tools: plan.tools.clone(),
        // One brief per worker. The fixture's brief is the same for
        // every worker today; the fleet still holds one script per
        // session, because a fleet that repeats a brief is a fixture
        // pretending to be a fleet.
        scripts: (0..plan.sessions)
            .map(|_| smoke_script(&plan.tools))
            .collect(),
        project: plan.project.clone(),
    };
    let stop = StopFlag::new();
    install_sigint(&stop);
    let (handle, mut observer) =
        match fleet::spawn_with_cancellation(&plan.dir, &spec, stop.shared()) {
            Ok(fleet) => fleet,
            Err(error) => {
                eprintln!("fleet run: {error}");
                return 2;
            }
        };
    // The rows are a view of the fleet *while it runs*: the status
    // file is written as the fleet moves, so a supervisor watching
    // from another shell sees the workers it has now — queued,
    // running, waiting — and not only the ones that will be left when
    // the last brief finishes.
    let mut previous: Vec<SessionReport> = Vec::new();
    loop {
        let rows = observer.poll();
        if rows != previous {
            previous = rows.clone();
            if let Err(error) = persist_reports(&plan.dir, &rows, false) {
                eprintln!("{error}");
                stop.raise();
                handle.join();
                return 1;
            }
        }
        if handle.is_finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    handle.join();
    // The fleet's last word, after every worker has stopped: the rows
    // and the marker that says the fleet is over.
    let mut reports = observer.poll();
    reports.sort_by(|a, b| a.session.cmp(&b.session));
    if let Err(error) = persist_reports(&plan.dir, &reports, true) {
        eprintln!("{error}");
        return 1;
    }
    println!("{}", render_report(&reports));
    // An interrupt still publishes all terminal rows before it exits.
    if !stop.stopped()
        && reports
            .iter()
            .all(|report| report.opened && report.error.is_none())
    {
        0
    } else {
        1
    }
}

fn run_status(plan: &Plan) -> i32 {
    let path = status_path(&plan.dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("fleet status: read {}: {error}", path.display());
            return 1;
        }
    };
    match decode_reports(&text) {
        Ok((reports, _done)) => {
            if plan.table {
                println!("{}", render_table(&reports, &plan.dir));
            } else {
                println!("{}", render_report(&reports));
            }
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

/// The live viewport: the fleet's rows as the fleet moves.
///
/// The rows file is the fleet's record and the fleet writes it as it
/// runs, so the viewport can be *watched* rather than re-read by
/// hand. On a terminal the table is repainted in place — that is what
/// a viewport is. On a pipe each changed table is appended instead,
/// because a piped stdout is a script and a script must not be handed
/// a screen full of escapes.
///
/// The fleet's own marker ends the watch: the rows file says `done`
/// once every worker has stopped, so the follower ends by itself. The
/// interrupt is the other way out, and it ends the watch the same way:
/// a viewport the operator has walked away from should not keep the
/// terminal.
fn run_status_follow(plan: &Plan) -> i32 {
    let path = status_path(&plan.dir);
    let stop = StopFlag::new();
    install_sigint(&stop);
    let interval = Duration::from_millis(plan.poll_ms);
    let terminal = std::io::stdout().is_terminal();
    let mut shown: Option<String> = None;
    let mut painted = 0usize;
    let mut said_waiting = false;
    loop {
        if stop.stopped() {
            return 0;
        }
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                let (reports, done) = match decode_reports(&text) {
                    Ok(decoded) => decoded,
                    Err(error) => {
                        eprintln!("{error}");
                        return 1;
                    }
                };
                let writer = run_writer(&text);
                if shown.as_deref() != Some(text.as_str()) {
                    shown = Some(text);
                    let view = if plan.table {
                        render_table(&reports, &plan.dir)
                    } else {
                        render_report(&reports)
                    };
                    paint_viewport(&view, terminal, &mut painted);
                }
                if done {
                    return 0;
                }
                // The marker is the fleet's own word that it is over,
                // but a killed run never writes it: it leaves `done`
                // unset forever, and a follower would block with no
                // way to tell a running fleet from a dead one. The
                // header names the writer, so the operating system
                // answers the question the rows cannot.
                if let Some(pid) = writer {
                    if writer_is_live(pid) == Some(false) {
                        eprintln!(
                            "fleet status: the run that wrote {} (pid {pid}) is gone and never wrote its done marker; the rows are what it left",
                            path.display()
                        );
                        return 1;
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A fleet that has not started yet: the rows file is
                // not there, and the operator is watching for it. The
                // note says so once, not once a poll.
                if !said_waiting {
                    said_waiting = true;
                    eprintln!("fleet status: waiting for {}", path.display());
                }
            }
            Err(error) => {
                eprintln!("fleet status: read {}: {error}", path.display());
                return 1;
            }
        }
        nap(&stop, interval);
    }
}

/// Paints the viewport: repainted in place on a terminal, appended on
/// a pipe.
///
/// The repaint moves the cursor back over the rows the last paint
/// wrote, so the table updates where it is instead of scrolling past.
///
/// The sequences are written out rather than taken from the terminal
/// crate: the dependency now lives in the restored fullscreen driver,
/// the active shell/line views need only these two cursor operations.
fn paint_viewport(view: &str, terminal: bool, painted: &mut usize) {
    if !terminal {
        println!("{view}");
        return;
    }
    if *painted > 0 {
        // Back over the rows the last paint wrote, then clear what is
        // below them.
        print!("\u{1b}[{painted}A\r\u{1b}[J");
    }
    println!("{view}");
    *painted = view.lines().count();
}

/// The worker's own root, and the journal it actually ran.
///
/// Promotion opens the session a worker ran, in that worker's own
/// journal — never a new session in a new root, which would look like
/// the same worker and carry none of its history.
fn worker_root(dir: &Path, session: &str) -> Result<PathBuf, String> {
    let root = dir.join(session);
    if !root.is_dir() {
        return Err(format!(
            "fleet promote: no worker {session:?} under {}",
            dir.display()
        ));
    }
    if !root.join("segments").is_dir() {
        return Err(format!(
            "fleet promote: {session:?} ran nothing: no journal under {}",
            root.display()
        ));
    }
    Ok(root)
}

/// Promotes a worker: opens its own session, in its own journal.
///
/// A piped stdout is a script, and a script must not be dropped into
/// an interactive session, so the piped form prints the command
/// instead of running it. The command is the promotion.
fn run_promote(plan: &Plan) -> i32 {
    let Some(session) = plan.session.as_deref() else {
        eprintln!("fleet promote: a session is required; {USAGE}");
        return 2;
    };
    let root = match worker_root(&plan.dir, session) {
        Ok(root) => root,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    if !std::io::stdout().is_terminal() {
        println!("wisp chat {}", root.display());
        return 0;
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("fleet promote: {error}");
            return 1;
        }
    };
    match std::process::Command::new(exe)
        .arg("chat")
        .arg(&root)
        .status()
    {
        Ok(status) => status.code().unwrap_or(1),
        Err(error) => {
            eprintln!("fleet promote: {error}");
            1
        }
    }
}

/// Entry point for `wisp fleet …`. Exit 0 is every session opened
/// clean, 1 is an interruption or failure, and 2 is a
/// refusal that wrote nothing.
pub(crate) fn run(args: Vec<String>) -> ! {
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let code = match plan.verb {
        Verb::Run => run_fleet(&plan),
        Verb::Status => {
            if plan.follow {
                run_status_follow(&plan)
            } else {
                run_status(&plan)
            }
        }
        Verb::Promote => run_promote(&plan),
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    #[test]
    fn plan_needs_a_verb_and_a_dir() {
        assert!(plan(&args(&[])).is_err());
        assert!(plan(&args(&["sail"])).is_err());
        assert!(plan(&args(&["run"])).is_err());
        assert!(plan(&args(&["status"])).is_err());
        assert!(plan(&args(&["run", "--dir", "f", "--dir", "g"])).is_err());
    }

    #[test]
    fn plan_takes_a_project_only_for_run() {
        let parsed = plan(&args(&["run", "--dir", "f", "--project", "r"])).expect("parses");
        assert_eq!(parsed.project, Some(PathBuf::from("r")));
        assert!(plan(&args(&["status", "--dir", "f", "--project", "r"])).is_err());
        assert!(plan(&args(&[
            "run",
            "--dir",
            "f",
            "--project",
            "r",
            "--project",
            "s"
        ]))
        .is_err());
        assert!(plan(&args(&["run", "--dir", "f", "--project"])).is_err());
        let plain = plan(&args(&["run", "--dir", "f"])).expect("parses");
        assert_eq!(plain.project, None);
    }

    #[test]
    fn plan_takes_a_table_only_for_status_and_a_session_only_for_promote() {
        assert!(plan(&args(&["status", "--dir", "f", "--table"])).is_ok());
        assert!(plan(&args(&["run", "--dir", "f", "--table"])).is_err());
        assert!(plan(&args(&["promote", "--dir", "f", "--table", "s-0"])).is_err());
        assert!(plan(&args(&["promote", "--dir", "f"])).is_err());
        assert!(plan(&args(&["promote", "--dir", "f", "s-0", "s-1"])).is_err());
        assert!(plan(&args(&["status", "--dir", "f", "s-0"])).is_err());
        let parsed = plan(&args(&["promote", "--dir", "f", "s-0"])).expect("parses");
        assert_eq!(parsed.verb, Verb::Promote);
        assert_eq!(parsed.session.as_deref(), Some("s-0"));
        let table = plan(&args(&["status", "--dir", "f", "--table"])).expect("parses");
        assert!(table.table, "the table flag is carried");
    }

    /// The live viewport: `--follow` belongs to `status`, and the poll
    /// interval is the follower's own.
    #[test]
    fn a_follow_belongs_to_the_status_verb_and_carries_its_interval() {
        let parsed = plan(&args(&["status", "--dir", "f", "--follow"])).expect("parses");
        assert!(parsed.follow, "the follow flag is carried");
        assert_eq!(parsed.poll_ms, DEFAULT_POLL_MS, "the default interval");
        let timed = plan(&args(&[
            "status",
            "--dir",
            "f",
            "--follow",
            "--poll-ms",
            "50",
        ]))
        .expect("parses");
        assert_eq!(timed.poll_ms, 50);
        assert!(plan(&args(&["run", "--dir", "f", "--follow"])).is_err());
        assert!(plan(&args(&["promote", "--dir", "f", "--follow", "s-0"])).is_err());
        assert!(plan(&args(&["status", "--dir", "f", "--follow", "--follow"])).is_err());
        assert!(plan(&args(&[
            "status",
            "--dir",
            "f",
            "--follow",
            "--poll-ms",
            "0"
        ]))
        .is_err());
        assert!(plan(&args(&[
            "status",
            "--dir",
            "f",
            "--follow",
            "--poll-ms",
            "x"
        ]))
        .is_err());
    }

    #[test]
    fn plan_bounds_sessions_and_rejects_status_flags() {
        assert!(plan(&args(&["run", "--dir", "f", "--sessions", "0"])).is_err());
        assert!(plan(&args(&["run", "--dir", "f", "--sessions", "101"])).is_err());
        assert!(plan(&args(&["run", "--dir", "f", "--turns", "0"])).is_err());
        assert!(plan(&args(&["run", "--dir", "f", "--tools", ""])).is_err());
        assert!(plan(&args(&["status", "--dir", "f", "--sessions", "2"])).is_err());
        assert!(plan(&args(&["run", "--dir", "f", "stowaway"])).is_err());
        let parsed = plan(&args(&[
            "run",
            "--dir",
            "f",
            "--sessions",
            "3",
            "--turns",
            "7",
            "--tools",
            "a/b, c/d",
        ]))
        .expect("parses");
        assert_eq!(parsed.sessions, 3);
        assert_eq!(parsed.turns, 7);
        assert_eq!(parsed.tools, vec!["a/b".to_string(), "c/d".to_string()]);
    }

    #[test]
    fn rows_render_opened_unopened_and_summary() {
        let reports = vec![
            SessionReport {
                session: "s-0".to_string(),
                opened: true,
                outcome: Some(RunOutcome::Completed),
                turns_completed: 1,
                calls_settled: 1,
                calls_failed: 0,
                calls_denied: 0,
                error: None,
            },
            SessionReport {
                session: "s-1".to_string(),
                opened: false,
                outcome: None,
                turns_completed: 0,
                calls_settled: 0,
                calls_failed: 0,
                calls_denied: 0,
                error: Some("open: lock held".to_string()),
            },
        ];
        let text = render_report(&reports);
        assert!(text.contains(
            "s-0 opened outcome=Completed state=done turns=1 settled=1 failed=0 denied=0"
        ));
        assert!(text.contains("s-1 NOT-OPENED state=failed error=open: lock held"));
        assert!(text.contains("fleet: 1/2 opened"));
    }

    #[test]
    fn status_rows_round_trip_through_escape() {
        let reports = vec![SessionReport {
            session: "s-0".to_string(),
            opened: false,
            outcome: None,
            turns_completed: 0,
            calls_settled: 0,
            calls_failed: 0,
            calls_denied: 0,
            // Tabs, newlines, backslashes AND multi-byte characters in
            // errors must survive. The multi-byte half was the defect:
            // the codec walked bytes and re-emitted each as a `char`,
            // so `é` came back as `Ã©` and `status` printed a path the
            // fleet never failed on.
            error: Some("open: weird\tpath\nwith\\both é".to_string()),
        }];
        let (decoded, done) =
            decode_reports(&encode_reports(&reports, false)).expect("round trips");
        assert_eq!(decoded, reports);
        assert!(!done, "a running fleet's rows say nothing about the end");
        assert!(decode_reports("s-0\t1\tCompleted\t1\t0\t0\t0\n").is_err());
        assert!(decode_reports("s-0\t2\tCompleted\t1\t0\t0\t0\t\n").is_err());
        assert!(decode_reports("s-0\t1\tExploded\t1\t0\t0\t0\t\n").is_err());
    }

    /// A rows file whose writer died without a done marker is
    /// reported as a dead run, not watched forever.
    ///
    /// A killed `wisp fleet run` never writes the marker, so the rows
    /// file says nothing about the end and a follower blocked with no
    /// way to tell a running fleet from a dead one. The header names the
    /// writer, so the operating system answers it: a pid that is gone
    /// (this fixture writes one that cannot be running) ends the read
    /// with a named reason instead of an endless wait.
    #[test]
    fn a_rows_file_from_a_dead_writer_is_reported_as_a_dead_run() {
        let reports = vec![SessionReport {
            session: "s-0".to_string(),
            opened: true,
            outcome: None,
            turns_completed: 0,
            calls_settled: 0,
            calls_failed: 0,
            calls_denied: 0,
            error: None,
        }];
        let encoded = encode_reports(&reports, false);
        let pid = run_writer(&encoded).expect("the header names the writer");
        assert_eq!(pid, std::process::id(), "this process wrote it");
        // The verdict the follower applies: a live writer here, so the
        // watch continues; a dead one would end it.
        assert_eq!(
            writer_is_live(pid),
            Some(true),
            "the writer of a live run is live"
        );
        // A pid that cannot be running (beyond pid_max) reads as gone
        // on the platform that can answer at all.
        #[cfg(target_os = "linux")]
        assert_eq!(
            writer_is_live(u32::MAX),
            Some(false),
            "a pid past pid_max is not a live process"
        );
        // A file with no header answers nothing, so an older rows file
        // keeps the pre-existing marker-only rule instead of being
        // declared dead.
        let rows_only = "# wisp fleet status: session\topened\toutcome\tturns\tsettled\tfailed\tdenied\terror\ns-0\t1\t\t0\t0\t0\t0\t\n";
        assert_eq!(run_writer(rows_only), None, "no header, no verdict");
    }

    /// The fleet's last word: the marker rides the final write only,
    /// and a follower reads it as the fleet saying it is over.
    #[test]
    fn the_done_marker_says_the_fleet_is_over_and_only_the_last_write_carries_it() {
        let reports = vec![SessionReport {
            session: "s-0".to_string(),
            opened: true,
            outcome: Some(RunOutcome::Completed),
            turns_completed: 1,
            calls_settled: 1,
            calls_failed: 0,
            calls_denied: 0,
            error: None,
        }];
        let (decoded, done) = decode_reports(&encode_reports(&reports, true)).expect("round trips");
        assert_eq!(decoded, reports, "the rows survive the marker");
        assert!(done, "the final write says the fleet is over");
        let (_, running) = decode_reports(&encode_reports(&reports, false)).expect("round trips");
        assert!(!running, "a live write says nothing about the end");
    }
}
