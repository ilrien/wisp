//! `wisp events`: a session's journal as a machine-readable stream.
//!
//! A hundred headless workers with no way to say what they are doing
//! is a hundred processes to poll. This reads one session's durable
//! record and writes it as **one JSON object per event, one line each**
//! — the projection the frontend contract already sanctions, at a
//! transport a supervisor can consume.
//!
//! Five rules the rest of this file exists to keep:
//!
//! - **The journal is the truth.** Every line is a record the session
//!   actually holds; the stream is a projection of it, never a second
//!   one. The payload is base64, the encoding the journal itself uses.
//! - **The stream pages; it never pretends to be the whole.** The
//!   contract's replay is bounded, so a session with more events than
//!   one page holds is read in pages, each one after the last
//!   sequence of the one before. `--after` starts a consumer where it
//!   left off, which is how a supervisor catches up after a gap.
//! - **Reading creates nothing.** A session root that never ran is an
//!   empty stream, not an error and not a new journal.
//! - **The session id is the operator's to state.** There is no
//!   default: reading the wrong session's journal silently is worse
//!   than one more argument.
//! - **The live half is the same stream, followed.** `--follow` reads
//!   the journal again and prints what is new, so the supervisor watches
//!   the session as it runs rather than polling it from outside. It is
//!   still the same projection of the same journal — a follower holds
//!   no truth of its own.

use crate::stop::{install_sigint, nap, StopFlag};
use corelib::segments::SegmentShape;
use corelib::{Sequence, SessionId};
use frontend::events_json::event_to_json;
use frontend::headless::HeadlessRunner;
use frontend::HostError;
use std::path::PathBuf;
use std::time::Duration;

const USAGE: &str = "usage: wisp events --dir <session-root> --session <id> [--after <sequence>] [--follow] [--poll-ms <milliseconds>]";

/// How often a follower looks for new events, in milliseconds. A
/// supervisor wants the fleet to move under it; a hundred followers at
/// this rate is a hundred cheap stats, not a hundred reads.
const DEFAULT_POLL_MS: u64 = 100;

/// The floor: a follower that spins is a follower that burns the machine.
const MIN_POLL_MS: u64 = 1;

/// The ceiling: past a minute the stream is a poll, not a follow.
const MAX_POLL_MS: u64 = 60_000;

/// What one invocation of `wisp events` is asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The session root. Its `segments/` subdirectory holds the
    /// journal — the same root `--session-root` names elsewhere, so
    /// the operator never repeats the layout.
    pub(crate) dir: PathBuf,
    /// The session to read.
    pub(crate) session: String,
    /// The sequence to read *after* — the resume point for a consumer
    /// that already holds a prefix.
    pub(crate) after: Option<u64>,
    /// Follow the journal as it grows, instead of reading it once.
    pub(crate) follow: bool,
    /// How often a follower looks, in milliseconds.
    pub(crate) poll_ms: u64,
}

/// `wisp events --dir <session-root> --session <id> [--after <seq>]
/// [--follow] [--poll-ms <ms>]`, parsed without touching the
/// filesystem. Every shape outside that grammar is a usage error, so a
/// mistyped flag can never be read as a session root.
pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    let mut dir: Option<String> = None;
    let mut session: Option<String> = None;
    let mut after: Option<u64> = None;
    let mut follow = false;
    let mut poll_ms: Option<u64> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--dir" => {
                index += 1;
                let Some(root) = args.get(index) else {
                    return Err(format!("--dir needs a directory; {USAGE}"));
                };
                if dir.is_some() {
                    return Err(format!("--dir given twice; {USAGE}"));
                }
                dir = Some(root.clone());
            }
            "--session" => {
                index += 1;
                let Some(name) = args.get(index) else {
                    return Err(format!("--session needs an id; {USAGE}"));
                };
                if session.is_some() {
                    return Err(format!("--session given twice; {USAGE}"));
                }
                session = Some(name.clone());
            }
            "--after" => {
                index += 1;
                let Some(raw) = args.get(index) else {
                    return Err(format!("--after needs a sequence; {USAGE}"));
                };
                let value = raw
                    .parse::<u64>()
                    .map_err(|_| format!("--after needs a number; {USAGE}"))?;
                if value == 0 {
                    return Err(format!("--after needs a sequence above zero; {USAGE}"));
                }
                after = Some(value);
            }
            "--follow" => {
                follow = true;
            }
            "--poll-ms" => {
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
            other if other.starts_with('-') => {
                return Err(format!("unknown events option {other:?}; {USAGE}"));
            }
            other => {
                return Err(format!("unexpected argument {other:?}; {USAGE}"));
            }
        }
        index += 1;
    }
    let Some(dir) = dir else {
        return Err(format!("--dir is required; {USAGE}"));
    };
    let Some(session) = session else {
        return Err(format!("--session is required; {USAGE}"));
    };
    // A session id the contract would refuse must be refused here too,
    // before a directory is touched.
    SessionId::new(session.clone())
        .map_err(|error| format!("--session {session:?} is not a usable id: {error}"))?;
    // A poll interval without a follower is an option that does
    // nothing: saying so is better than accepting it quietly.
    if poll_ms.is_some() && !follow {
        return Err(format!("--poll-ms needs --follow; {USAGE}"));
    }
    Ok(Plan {
        dir: PathBuf::from(dir),
        session,
        after,
        follow,
        poll_ms: poll_ms.unwrap_or(DEFAULT_POLL_MS),
    })
}

/// Writes one JSON line to stdout, and says whether the consumer is
/// still there.
///
/// Rust ignores SIGPIPE, so a write to a closed stdout fails with
/// EPIPE and `println!` panics ("failed printing to stdout: Broken
/// pipe"). A supervisor that pipes this stream into `head`, `jq -e`
/// or any short-circuiting consumer got a panic and exit 101 instead
/// of the documented clean exit, and the JSONL stream stopped
/// mid-line. A broken pipe here means the consumer has what it
/// wanted: the stream ends, and the command exits 0.
fn emit(line: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    writeln!(stdout, "{line}")?;
    stdout.flush()
}

/// True when a write failed because the consumer went away.
fn consumer_gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::BrokenPipe
}

/// Writes the session's events, one JSON object per line, to stdout.
///
/// The replay is bounded, so this pages: it reads a page, writes it,
/// and asks for the next one after the last sequence it wrote. A
/// consumer that reads the whole stream sees every event, in order,
/// without the command ever holding the whole session in memory.
/// Streams one plan's events; shared with `wisp exec --format json`,
/// whose receipt is the run's own events through this same grammar.
pub(crate) fn stream(plan: &Plan) -> Result<(), String> {
    stream_range(plan, None, &mut emit)
}

/// Projects a settled invocation's journal range, inclusive of its last record.
pub(crate) fn stream_through(plan: &Plan, through: u64) -> Result<(), String> {
    stream_range(plan, Some(through), &mut emit)
}

fn stream_range(
    plan: &Plan,
    through: Option<u64>,
    write: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> Result<(), String> {
    if through.is_some_and(|end| plan.after.is_some_and(|start| start >= end)) {
        return Ok(());
    }
    let session_id = SessionId::new(plan.session.clone())
        .map_err(|error| format!("session id refused: {error}"))?;
    let segments = plan.dir.join("segments");
    // A root that never ran is an empty stream, not an error: a
    // supervisor polls a hundred roots and most of them may not have
    // started yet. The note on stderr says *which* root is empty, so
    // this is never a silent empty success — and it creates nothing.
    if !segments.exists() {
        eprintln!("events: no session at {} yet", plan.dir.display());
        return Ok(());
    }
    if !segments.is_dir() {
        return Err(format!("events: {} is not a directory", segments.display()));
    }
    let runner = HeadlessRunner::open(&segments, session_id, "wisp-events")
        .map_err(|error| format!("events: open {}: {error}", segments.display()))?;
    let mut after = plan.after;
    loop {
        let cursor = match after {
            Some(value) => {
                Some(Sequence::new(value).map_err(|error| format!("--after refused: {error}"))?)
            }
            None => None,
        };
        let page = runner
            .replay(cursor)
            .map_err(|error| format!("events: read {}: {error}", segments.display()))?;
        let mut last = after;
        for event in &page.events {
            if through.is_some_and(|end| event.sequence > end) {
                return Ok(());
            }
            if let Err(error) = write(&event_to_json(event)) {
                if consumer_gone(&error) {
                    return Ok(());
                }
                return Err(format!("events: write: {error}"));
            }
            if through == Some(event.sequence) {
                return Ok(());
            }
            if event.sequence > 0 {
                last = Some(event.sequence);
            }
        }
        if !page.truncated {
            break;
        }
        // A truncated page with no forward progress would spin: stop
        // rather than loop, and let the consumer see what there was.
        if last == after {
            break;
        }
        after = last;
    }
    Ok(())
}

/// The live half: the same stream, followed.
///
/// The follower re-reads the journal and prints what is new, so a
/// supervisor watches a session as it runs. Four rules make it a
/// follower and not a poll loop:
///
/// - **A torn head is not a failure.** The writer's last frame may
///   still be moving under its writer, so the follower waits for the
///   repair instead of declaring the prefix dead. The cursor never
///   moves backwards, so nothing is lost and nothing is printed twice.
/// - **Nothing new means no read.** The journal's *shape* — each
///   segment's length and modification time — is compared before every
///   read, so an idle session costs a stat per segment instead of a
///   replay of its whole history. That is what makes watching a
///   hundred sessions at once affordable.
/// - **A root that has not started yet is waited for**, the way
///   `tail -f` waits for a file to appear: a supervisor may attach
///   before the session it watches exists.
/// - **The interrupt is the stop condition.** The stream has no
///   "session ended" event — the journal's kinds are `message`,
///   `call-admitted`, `call-settled`, `usage`, `custom` — so Ctrl-C
///   ends the follow, and the follower exits 0 with everything it has
///   read.
fn follow(plan: &Plan) -> Result<(), String> {
    let session_id = SessionId::new(plan.session.clone())
        .map_err(|error| format!("session id refused: {error}"))?;
    let segments = plan.dir.join("segments");
    if segments.exists() && !segments.is_dir() {
        return Err(format!("events: {} is not a directory", segments.display()));
    }
    let stop = StopFlag::new();
    install_sigint(&stop);
    let runner = HeadlessRunner::open(&segments, session_id, "wisp-events")
        .map_err(|error| format!("events: open {}: {error}", segments.display()))?;
    let interval = Duration::from_millis(plan.poll_ms);
    let mut cursor: Option<Sequence> = match plan.after {
        Some(value) => {
            Some(Sequence::new(value).map_err(|error| format!("--after refused: {error}"))?)
        }
        None => None,
    };
    // The shape the last read saw. `None` means "never read", so the
    // first poll always reads.
    let mut shape: Option<Vec<SegmentShape>> = None;
    // Set when a page was cut short: the next read must happen even
    // though the journal has not moved, because the *page* was the
    // limit, not the journal.
    let mut force = false;
    let mut said_waiting = false;
    let mut said_torn = false;
    loop {
        if stop.stopped() {
            return Ok(());
        }
        if !segments.exists() {
            if !said_waiting {
                said_waiting = true;
                eprintln!(
                    "events: waiting for {} — no session there yet",
                    plan.dir.display()
                );
            }
            nap(&stop, interval);
            continue;
        }
        // The shape gate. The shape is read *before* the journal, so a
        // writer that appends while the read runs leaves the shape
        // changed and the next poll reads again rather than trusting a
        // shape that is already stale.
        let now = corelib::segments::segment_set_shape(&segments)
            .map_err(|error| format!("events: read {}: {error}", segments.display()))?;
        if !force && shape.as_ref() == Some(&now) {
            nap(&stop, interval);
            continue;
        }
        force = false;
        match runner.replay(cursor) {
            Ok(page) => {
                shape = Some(now);
                let before = cursor;
                for event in &page.events {
                    if let Err(error) = emit(&event_to_json(event)) {
                        if consumer_gone(&error) {
                            return Ok(());
                        }
                        return Err(format!("events: write: {error}"));
                    }
                    if event.sequence > 0 {
                        cursor = Some(
                            Sequence::new(event.sequence).expect("a non-zero sequence is valid"),
                        );
                    }
                }
                if page.truncated && cursor != before {
                    // More to read: page again at once, without
                    // waiting — the bounded page is not the end.
                    force = true;
                    continue;
                }
                said_torn = false;
                nap(&stop, interval);
            }
            Err(HostError::RecoveryPending) => {
                // The writer's tail is mid-frame. It may still move, so
                // the follower waits for the repair rather than
                // declaring the prefix dead. The shape is *not*
                // remembered: the repair itself changes it, and the
                // next poll must read the repaired journal.
                if !said_torn {
                    said_torn = true;
                    eprintln!(
                        "events: the journal head is torn — waiting for the writer to repair it"
                    );
                }
                nap(&stop, interval);
            }
            Err(error) => {
                return Err(format!("events: read {}: {error}", segments.display()));
            }
        }
    }
}

/// Entry point for `wisp events`. Exit 0 is a stream read, 1 is a read
/// that failed, 2 is a refusal that read nothing.
pub(crate) fn run(args: Vec<String>) -> ! {
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let outcome = if plan.follow {
        follow(&plan)
    } else {
        stream(&plan)
    };
    match outcome {
        Ok(()) => std::process::exit(0),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use corelib::quota::QuotaConfig;
    use corelib::segments::{LockedSegmentWriter, SegmentConfig};
    use corelib::writer::WriteMode;
    use corelib::{BranchId, EventEnvelope, EventKind, SchemaVersion};

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn a_receipt_excludes_events_committed_by_the_next_writer() {
        let scratch = testsupport::scratch::scratch("wisp-receipt-range");
        let root = scratch.as_path();
        let session = SessionId::new("chat").unwrap();
        let open_writer = || {
            LockedSegmentWriter::create_or_recover_with_quota(
                &root.join("segments"),
                session.clone(),
                WriteMode::Strict,
                SegmentConfig {
                    max_segment_bytes: 1 << 20,
                },
                QuotaConfig {
                    budget_bytes: 1 << 20,
                },
            )
            .unwrap()
            .0
        };
        let append = |writer: &mut LockedSegmentWriter, sequence: u64| {
            let event = EventEnvelope {
                session: session.clone(),
                branch: BranchId::new("main").unwrap(),
                sequence: Sequence::new(sequence).unwrap(),
                parent: Sequence::new(sequence - 1).ok(),
                kind: EventKind::Message,
                call: None,
                plugin: None,
                schema: SchemaVersion::V0,
                payload: b"fixture".to_vec(),
            };
            writer
                .append(corelib::encode_envelope(&event).as_bytes())
                .unwrap();
        };
        {
            let mut writer = open_writer();
            append(&mut writer, 1);
            append(&mut writer, 2);
            writer.commit().unwrap();
        }
        {
            let mut later_writer = open_writer();
            append(&mut later_writer, 3);
            later_writer.commit().unwrap();
        }
        let plan = Plan {
            dir: root.to_path_buf(),
            session: session.as_str().to_string(),
            after: Some(1),
            follow: false,
            poll_ms: 0,
        };
        let mut lines = Vec::new();
        stream_range(&plan, Some(2), &mut |line| {
            lines.push(line.to_owned());
            Ok(())
        })
        .unwrap();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("\"sequence\":2"));
    }

    #[test]
    fn a_plan_needs_a_root_and_a_session() {
        assert!(plan(&words(&[])).is_err());
        assert!(plan(&words(&["--dir"])).is_err());
        assert!(plan(&words(&["--dir", "r"])).is_err(), "no session");
        assert!(plan(&words(&["--dir", "r", "--dir", "s"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--session", "a", "--session", "b"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--session"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--after"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--after", "0"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--after", "x"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--bogus"])).is_err());
        assert!(plan(&words(&["--dir", "r", "stray"])).is_err());
    }

    #[test]
    fn a_plan_takes_an_optional_cursor() {
        let parsed = plan(&words(&["--dir", "r", "--session", "s-1"])).expect("the plan parses");
        assert_eq!(parsed.dir, PathBuf::from("r"));
        assert_eq!(parsed.session, "s-1");
        assert_eq!(parsed.after, None);
        let full = plan(&words(&["--dir", "r", "--session", "s-1", "--after", "12"]))
            .expect("the plan parses");
        assert_eq!(full.session, "s-1");
        assert_eq!(full.after, Some(12));
    }

    #[test]
    fn a_plan_reads_once_unless_it_is_told_to_follow() {
        let plain = plan(&words(&["--dir", "r", "--session", "s-1"])).expect("the plan parses");
        assert!(!plain.follow);
        assert_eq!(plain.poll_ms, DEFAULT_POLL_MS);
        let followed =
            plan(&words(&["--dir", "r", "--session", "s-1", "--follow"])).expect("the plan parses");
        assert!(followed.follow);
    }

    #[test]
    fn a_poll_interval_needs_a_follower_and_a_sane_value() {
        assert!(
            plan(&words(&[
                "--dir",
                "r",
                "--session",
                "s-1",
                "--poll-ms",
                "50"
            ]))
            .is_err(),
            "an interval without --follow does nothing"
        );
        let parsed = plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--follow",
            "--poll-ms",
            "50",
        ]))
        .expect("the plan parses");
        assert_eq!(parsed.poll_ms, 50);
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--follow",
            "--poll-ms",
            "0"
        ]))
        .is_err());
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--follow",
            "--poll-ms",
            "x"
        ]))
        .is_err());
        assert!(plan(&words(&[
            "--dir",
            "r",
            "--session",
            "s-1",
            "--follow",
            "--poll-ms",
            "60001",
        ]))
        .is_err());
    }

    #[test]
    fn an_unusable_session_id_refuses_before_a_directory_is_touched() {
        // A session id is printable ASCII without a quote or a
        // backslash; a space is ordinary, so the refused case is the
        // byte the contract refuses, not a word it dislikes.
        assert!(plan(&words(&["--dir", "r", "--session", "not a session"])).is_ok());
        assert!(plan(&words(&["--dir", "r", "--session", "bad\"id"])).is_err());
        assert!(plan(&words(&["--dir", "r", "--session", ""])).is_err());
    }
}
