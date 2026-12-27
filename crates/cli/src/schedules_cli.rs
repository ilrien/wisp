//! `wisp schedules …`: declare cron schedules, check them, run them
//! foreground, and read back the fire journal (`docs/design/schedules-v0.md`).
//!
//! Four verbs, one contract:
//!
//! - **`list`** discovers the project's `.wisp-chat/schedules/*.md` files,
//!   validates every one, and prints name, cadence, next fire time and
//!   path. It creates nothing and writes nothing.
//! - **`check`** validates one schedule file and prints the next N fire
//!   times, so an operator can see the expression do what they meant.
//! - **`run`** is the runner: foreground only, one fire at a time,
//!   journaled through [`FireJournal`]. Ctrl-C ends it cleanly.
//! - **`status`** replays the fire journal lock-free. It creates nothing.
//!
//! Exit codes match `wisp queue`: `0` clean, `1` ran and something failed
//! (or a read failed), `2` a refusal.

use crate::session::{self, ChatSession};
use schedules::file::{discover_all, read_schedule, Schedule, ScheduleSet};
use schedules::journal::{journal_dir, read_journal, Fire, FireJournal, FireOutcome, FireRecord};
use schedules::runner::{format_minute, FireDone, FireHandler, Runner, SystemClock};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Session root `status` falls back to when none is named.
const DEFAULT_ROOT: &str = ".wisp-chat";
/// The journal name every schedules verb falls back to.
const DEFAULT_NAME: &str = "schedules";

/// `wisp schedules list [project-dir] [--json]`
/// | `wisp schedules check <schedule-file> [--count <n>] [--json]`
/// | `wisp schedules run [project-dir] [--session-root <dir>] [--name <schedules>] [--events <path>]`
/// | `wisp schedules status [session-root] [--name <schedules>] [--json]`
pub(crate) const USAGE: &str = "usage: wisp schedules list [project-dir] [--json] | wisp schedules check <schedule-file> [--count <n>] [--json] | wisp schedules run [project-dir] [--session-root <dir>] [--name <schedules>] [--events <path>] | wisp schedules status [session-root] [--name <schedules>] [--json]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    List,
    Check,
    Run,
    Status,
}

impl Verb {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "list" => Some(Self::List),
            "check" => Some(Self::Check),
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
    /// The project directory (`list`, `run`) or the target path (`check`,
    /// `status`).
    pub(crate) path: PathBuf,
    /// The session root a run journals under, or a status reads.
    pub(crate) root: PathBuf,
    /// The journal name.
    pub(crate) name: String,
    /// How many next fire times `check` prints.
    pub(crate) count: usize,
    /// JSON projection (`list`, `check`, `status`).
    pub(crate) json: bool,
    /// Where the run's event stream goes (`run --events`).
    pub(crate) events: Option<PathBuf>,
}

pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    let Some(head) = args.first() else {
        return Err(USAGE.to_string());
    };
    let Some(verb) = Verb::parse(head) else {
        return Err(format!("unknown schedules verb {head:?}; {USAGE}"));
    };
    let mut positional: Vec<String> = Vec::new();
    let mut root: Option<String> = None;
    let mut name: Option<String> = None;
    let mut count: Option<usize> = None;
    let mut json = false;
    let mut events: Option<PathBuf> = None;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--session-root" => {
                if verb != Verb::Run {
                    return Err(format!("--session-root does not apply here; {USAGE}"));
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
                if matches!(verb, Verb::List | Verb::Check) {
                    return Err(format!("--name does not apply to this verb; {USAGE}"));
                }
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(format!("--name needs a journal name; {USAGE}"));
                };
                if name.is_some() {
                    return Err(format!("--name given twice; {USAGE}"));
                }
                name = Some(value.clone());
            }
            "--count" => {
                if verb != Verb::Check {
                    return Err(format!("--count does not apply here; {USAGE}"));
                }
                index += 1;
                let Some(raw) = args.get(index) else {
                    return Err(format!("--count needs a number; {USAGE}"));
                };
                let Ok(parsed) = raw.parse::<usize>() else {
                    return Err(format!("--count {raw:?} is not a number; {USAGE}"));
                };
                if parsed == 0 {
                    return Err(format!("--count must be at least 1; {USAGE}"));
                }
                if count.is_some() {
                    return Err(format!("--count given twice; {USAGE}"));
                }
                count = Some(parsed);
            }
            "--json" => {
                if verb == Verb::Run {
                    return Err(format!("--json does not apply to run; {USAGE}"));
                }
                json = true;
            }
            "--events" => {
                if verb != Verb::Run {
                    return Err(format!("--events does not apply here; {USAGE}"));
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
            other if other.starts_with('-') => {
                return Err(format!("unknown schedules option {other:?}; {USAGE}"));
            }
            other => positional.push(other.to_string()),
        }
        index += 1;
    }
    let name = name.unwrap_or_else(|| DEFAULT_NAME.to_string());
    match verb {
        Verb::List => {
            if positional.len() > 1 {
                return Err(format!(
                    "wisp schedules list takes one project dir; {USAGE}"
                ));
            }
            let project = positional
                .first()
                .map_or_else(|| PathBuf::from("."), PathBuf::from);
            Ok(Plan {
                verb,
                path: project,
                root: PathBuf::from(DEFAULT_ROOT),
                name,
                count: 0,
                json,
                events: None,
            })
        }
        Verb::Check => {
            if positional.len() != 1 {
                return Err(format!("wisp schedules check takes one file; {USAGE}"));
            }
            Ok(Plan {
                verb,
                path: PathBuf::from(&positional[0]),
                root: PathBuf::from(DEFAULT_ROOT),
                name,
                count: count.unwrap_or(5),
                json,
                events: None,
            })
        }
        Verb::Run => {
            if positional.len() > 1 {
                return Err(format!("wisp schedules run takes one project dir; {USAGE}"));
            }
            let project = positional
                .first()
                .map_or_else(|| PathBuf::from("."), PathBuf::from);
            let root = root.map_or_else(|| project.clone(), PathBuf::from);
            Ok(Plan {
                verb,
                path: project,
                root,
                name,
                count: 0,
                json: false,
                events,
            })
        }
        Verb::Status => {
            if positional.len() > 1 {
                return Err(format!(
                    "wisp schedules status takes one session root; {USAGE}"
                ));
            }
            let root = positional
                .first()
                .map_or_else(|| PathBuf::from(DEFAULT_ROOT), PathBuf::from);
            Ok(Plan {
                verb,
                path: root.clone(),
                root,
                name,
                count: 0,
                json,
                events: None,
            })
        }
    }
}

/// Entry point for `wisp schedules …`.
pub(crate) fn run(args: Vec<String>) -> ! {
    if args.len() == 1 && matches!(args[0].as_str(), "--help" | "-h") {
        println!("{USAGE}");
        std::process::exit(0);
    }
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    match plan.verb {
        Verb::List => match list(&plan) {
            Ok((text, valid)) => {
                println!("{text}");
                std::process::exit(if valid { 0 } else { 1 });
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        },
        Verb::Check => match check(&plan) {
            Ok(text) => {
                println!("{text}");
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
        },
        Verb::Run => run_schedules(&plan),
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

fn now_minute() -> u64 {
    <SystemClock as schedules::runner::Clock>::now(&SystemClock).minute()
}

fn json_escape(value: &str) -> String {
    session::json_escape(value)
}

/// `list`: discovers the project's schedules for display, collecting
/// invalid files instead of stopping at the first one.
fn list(plan: &Plan) -> Result<(String, bool), String> {
    let discovery = discover_all(&plan.path);
    let valid = discovery.invalid.is_empty();
    let now = now_minute();
    if plan.json {
        let schedules: Vec<String> = discovery
            .schedules
            .iter()
            .map(|schedule| {
                let next = schedule
                    .cron
                    .next_after(now)
                    .map(|minute| format_minute(schedules::runner::UtcMinute(minute)));
                format!(
                    "{{\"name\":\"{}\",\"cron\":\"{}\",\"description\":\"{}\",\"enabled\":{},\"next\":{},\"path\":\"{}\"}}",
                    json_escape(&schedule.name),
                    json_escape(&schedule.expression),
                    json_escape(&schedule.description),
                    schedule.enabled,
                    match next {
                        Some(minute) => format!("\"{}\"", json_escape(&minute)),
                        None => "null".to_string(),
                    },
                    json_escape(&schedule.path.display().to_string()),
                )
            })
            .collect();
        let invalid: Vec<String> = discovery
            .invalid
            .iter()
            .map(|error| format!("\"{}\"", json_escape(&error.to_string())))
            .collect();
        return Ok((
            format!(
                "{{\"schedules\":[{}],\"invalid\":[{}]}}",
                schedules.join(","),
                invalid.join(",")
            ),
            valid,
        ));
    }
    let mut lines = Vec::new();
    for schedule in &discovery.schedules {
        let next = if schedule.enabled {
            schedule
                .cron
                .next_after(now)
                .map(|minute| format_minute(schedules::runner::UtcMinute(minute)))
                .unwrap_or_else(|| "never".to_string())
        } else {
            "never".to_string()
        };
        lines.push(format!(
            "{} cron=\"{}\" next={} enabled={} path={}",
            schedule.name,
            schedule.expression,
            next,
            schedule.enabled,
            schedule.path.display()
        ));
    }
    for error in &discovery.invalid {
        lines.push(format!("invalid {error}"));
    }
    if lines.is_empty() {
        lines.push(format!(
            "no schedules under {}",
            plan.path.join(schedules::file::SCHEDULES_DIR).display()
        ));
    }
    Ok((lines.join("\n"), valid))
}

/// `check`: validates one file and prints its next fire times.
fn check(plan: &Plan) -> Result<String, String> {
    let schedule = read_schedule(&plan.path).map_err(|error| error.to_string())?;
    let now = now_minute();
    let mut cursor = now;
    let mut times = Vec::with_capacity(plan.count);
    while times.len() < plan.count {
        let Some(next) = schedule.cron.next_after(cursor) else {
            break;
        };
        times.push(format_minute(schedules::runner::UtcMinute(next)));
        cursor = next;
    }
    if plan.json {
        let times: Vec<String> = times
            .iter()
            .map(|minute| format!("\"{}\"", json_escape(minute)))
            .collect();
        return Ok(format!(
            "{{\"name\":\"{}\",\"cron\":\"{}\",\"next\":[{}]}}",
            json_escape(&schedule.name),
            json_escape(&schedule.expression),
            times.join(","),
        ));
    }
    let mut lines = vec![format!(
        "{} cron=\"{}\" body={}B path={}",
        schedule.name,
        schedule.expression,
        schedule.body.len(),
        plan.path.display()
    )];
    for minute in times {
        lines.push(format!("next {minute}"));
    }
    Ok(lines.join("\n"))
}

/// One fire per schedule turn, in the session the run holds for its
/// lifetime.
struct TurnHandler<'session> {
    chat: &'session mut ChatSession,
}

impl FireHandler for TurnHandler<'_> {
    fn fire(&mut self, schedule: &Schedule, _fire: &Fire) -> Result<FireDone, String> {
        let reply = self.chat.exec_turn(schedule.body.as_str())?;
        Ok(FireDone {
            summary: reply.clone(),
            bytes: reply.len() as u64,
        })
    }
}

/// Where a run's event stream goes: one JSON object per fact, one line
/// each, flushed as it goes.
struct EventWriter {
    file: Option<std::io::BufWriter<std::fs::File>>,
}

impl EventWriter {
    fn open(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::create(path)
            .map_err(|error| format!("schedules events: write {}: {error}", path.display()))?;
        Ok(Self {
            file: Some(std::io::BufWriter::new(file)),
        })
    }

    fn write(&mut self, record: &FireRecord) {
        let line = record_to_json(record);
        if let Some(file) = self.file.as_mut() {
            if file.write_all(line.as_bytes()).is_err() || file.write_all(b"\n").is_err() {
                return;
            }
            let _ = file.flush();
        }
    }
}

/// One fire fact as a JSON object (no trailing newline).
fn record_to_json(record: &FireRecord) -> String {
    let (kind, name, minute) = match record {
        FireRecord::FireDue { name, minute } => ("fire-due", name, minute),
        FireRecord::FireStarted { name, minute, .. } => ("fire-started", name, minute),
        FireRecord::FireSettled { name, minute, .. } => ("fire-settled", name, minute),
        FireRecord::FireDeferred { name, minute } => ("fire-deferred", name, minute),
        FireRecord::FireCoalesced { name, minute, .. } => ("fire-coalesced", name, minute),
    };
    let mut out = format!(
        "{{\"schema\":\"eve/schedule-events-v0\",\"event\":\"{}\",\"name\":\"{}\",\"minute\":\"{}\"",
        kind,
        json_escape(name),
        json_escape(minute),
    );
    match record {
        FireRecord::FireSettled {
            outcome,
            reason,
            bytes,
            ..
        } => {
            out.push_str(&format!(
                ",\"outcome\":\"{}\",\"reason\":\"{}\",\"bytes\":{bytes}",
                outcome.as_str(),
                json_escape(reason),
            ));
        }
        FireRecord::FireCoalesced { into, .. } => {
            out.push_str(&format!(",\"into\":\"{}\"", json_escape(into)));
        }
        _ => {}
    }
    out.push('}');
    out
}

/// One line per fact for a human reading the run.
fn record_line(record: &FireRecord) -> String {
    match record {
        FireRecord::FireDue { name, minute } => format!("due {name}@{minute}"),
        FireRecord::FireStarted { name, minute, .. } => format!("started {name}@{minute}"),
        FireRecord::FireSettled {
            name,
            minute,
            outcome,
            reason,
            bytes,
            ..
        } => {
            if reason.is_empty() {
                format!(
                    "settled {name}@{minute} {} ({bytes} bytes)",
                    outcome.as_str()
                )
            } else {
                format!(
                    "settled {name}@{minute} {}: {}",
                    outcome.as_str(),
                    first_line(reason)
                )
            }
        }
        FireRecord::FireDeferred { name, minute } => format!("deferred {name}@{minute}"),
        FireRecord::FireCoalesced { name, minute, into } => {
            format!("coalesced {name}@{minute} into {into}")
        }
    }
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    let mut end = line.len().min(160);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    line[..end].to_string()
}

/// `run`: the foreground runner.
fn run_schedules(plan: &Plan) -> ! {
    let discovery = discover_all(&plan.path);
    if !discovery.invalid.is_empty() {
        for error in &discovery.invalid {
            eprintln!("schedule refused: {error}");
        }
        std::process::exit(2);
    }
    let live = crate::provider_selection::discover_live(Some(&plan.root)).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    std::fs::create_dir_all(&plan.root).unwrap_or_else(|error| {
        eprintln!(
            "cannot create session root {}: {error}",
            plan.root.display()
        );
        std::process::exit(1);
    });
    let mut chat = ChatSession::open(&plan.root, live).unwrap_or_else(|error| {
        eprintln!("schedules session failed: {error}");
        std::process::exit(1);
    });
    let stop = crate::stop::StopFlag::new();
    crate::stop::install_sigint(&stop);
    chat.set_exec_stop(&stop);
    let session = corelib::SessionId::new("chat").expect("static session id");
    let dir = journal_dir(&plan.root, &plan.name);
    let mut journal = FireJournal::open(
        &dir,
        session.clone(),
        corelib::BranchId::new("b").expect("static branch"),
    )
    .unwrap_or_else(|error| {
        eprintln!("schedules journal refused: {error}");
        std::process::exit(2);
    });
    let records = journal.records().unwrap_or_else(|error| {
        eprintln!("schedules journal refused: {error}");
        std::process::exit(2);
    });
    let mut events = plan.events.as_deref().map(|path| {
        EventWriter::open(path).unwrap_or_else(|error| {
            eprintln!("{error}");
            std::process::exit(1);
        })
    });
    let sets = ScheduleSet {
        schedules: discovery.schedules,
    };
    let mut handler = TurnHandler { chat: &mut chat };
    let clock = SystemClock;
    let mut runner = Runner::new(sets, records.clone(), &clock, &mut handler, journal);
    let mut seen = records.len();
    while !stop.stopped() {
        let did = runner.tick();
        let facts = runner.records();
        while seen < facts.len() {
            let record = &facts[seen];
            println!("{}", record_line(record));
            if let Some(writer) = events.as_mut() {
                writer.write(record);
            }
            seen += 1;
        }
        if !did && !stop.stopped() {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
    let failed = runner.records().iter().any(|record| {
        matches!(
            record,
            FireRecord::FireSettled {
                outcome: FireOutcome::Failed,
                ..
            }
        )
    });
    std::process::exit(if failed { 1 } else { 0 });
}

/// A fire as a reader sees it: the last terminal wins, a start without
/// a terminal is open, a due without a start is pending, a deferred
/// without a terminal is deferred.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FireLine {
    name: String,
    minute: String,
    state: &'static str,
    reason: String,
    bytes: u64,
}

fn project(records: &[FireRecord]) -> Vec<FireLine> {
    let mut order: Vec<(String, String)> = Vec::new();
    for record in records {
        let (name, minute) = match record {
            FireRecord::FireDue { name, minute }
            | FireRecord::FireStarted { name, minute, .. }
            | FireRecord::FireSettled { name, minute, .. }
            | FireRecord::FireDeferred { name, minute }
            | FireRecord::FireCoalesced { name, minute, .. } => (name.clone(), minute.clone()),
        };
        if !order.iter().any(|(n, m)| *n == name && *m == minute) {
            order.push((name, minute));
        }
    }
    let mut out = Vec::with_capacity(order.len());
    for (name, minute) in order {
        let mut state = "pending";
        let mut reason = String::new();
        let mut bytes = 0u64;
        for record in records {
            match record {
                FireRecord::FireSettled {
                    name: n,
                    minute: m,
                    outcome,
                    reason: r,
                    bytes: b,
                    ..
                } if *n == name && *m == minute => {
                    state = match outcome {
                        FireOutcome::Completed => "completed",
                        FireOutcome::Failed => "failed",
                        FireOutcome::Unknown => "unknown",
                    };
                    reason = r.clone();
                    bytes = *b;
                }
                FireRecord::FireStarted {
                    name: n, minute: m, ..
                } if *n == name && *m == minute => {
                    if state != "completed" && state != "failed" && state != "unknown" {
                        state = "interrupted";
                    }
                }
                FireRecord::FireDeferred { name: n, minute: m } if *n == name && *m == minute => {
                    if state == "pending" {
                        state = "deferred";
                    }
                }
                FireRecord::FireCoalesced {
                    name: n, minute: m, ..
                } if *n == name && *m == minute => {
                    if state == "pending" {
                        state = "coalesced";
                    }
                }
                FireRecord::FireDue { name: n, minute: m } if *n == name && *m == minute => {}
                _ => {}
            }
        }
        out.push(FireLine {
            name,
            minute,
            state,
            reason,
            bytes,
        });
    }
    out
}

/// `status`: replay the journal lock-free and print its fires.
fn status(plan: &Plan) -> Result<String, String> {
    let dir = journal_dir(&plan.root, &plan.name);
    if !dir.is_dir() {
        return Err(format!(
            "--name {:?} names no schedules journal under {}",
            plan.name,
            plan.root.join(schedules::journal::SCHEDULES_DIR).display()
        ));
    }
    let records = read_journal(
        &dir,
        &corelib::SessionId::new("chat").expect("static session id"),
    )
    .map_err(|error| {
        format!(
            "schedules journal at {} is unreadable: {error}",
            dir.display()
        )
    })?;
    let fires = project(&records);
    if plan.json {
        let items: Vec<String> = fires
            .iter()
            .map(|fire| {
                format!(
                    "{{\"name\":\"{}\",\"minute\":\"{}\",\"state\":\"{}\",\"reason\":\"{}\",\"bytes\":{}}}",
                    json_escape(&fire.name),
                    json_escape(&fire.minute),
                    fire.state,
                    json_escape(&first_line(&fire.reason)),
                    fire.bytes,
                )
            })
            .collect();
        return Ok(format!(
            "{{\"schedules\":\"{}\",\"fires\":[{}]}}",
            json_escape(&plan.name),
            items.join(",")
        ));
    }
    if fires.is_empty() {
        return Ok(format!("schedules {name}: no fires", name = plan.name));
    }
    let mut lines = Vec::with_capacity(fires.len() + 1);
    lines.push(format!("schedules: {}", plan.name));
    for fire in &fires {
        let detail = if fire.reason.is_empty() {
            String::new()
        } else {
            format!(": {}", first_line(&fire.reason))
        };
        lines.push(format!(
            "  {}@{}: {}{detail}",
            fire.name, fire.minute, fire.state
        ));
    }
    Ok(lines.join("\n"))
}
