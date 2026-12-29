//! `wisp schedules …`: declare cron schedules, manage dynamic
//! creator-owned schedules, check them, run them foreground, and read
//! back the fire journal (`docs/design/schedules-v0.md`,
//! `docs/design/dynamic-schedules-v0.md`).
//!
//! Verbs, one contract:
//!
//! - **`list`** discovers the project's `.wisp-chat/schedules/*.md` files
//!   and dynamic entries, validates them, and prints metadata. It creates
//!   nothing and writes nothing.
//! - **`add` / `update` / `enable` / `disable` / `remove`** mutate the
//!   project's dynamic schedule store (`eve/schedule-dynamic-v0`).
//! - **`check`** validates one static schedule file and prints the next N
//!   fire times, so an operator can see the expression do what they meant.
//! - **`run`** is the runner: foreground only, one fire at a time, static
//!   and dynamic entries beside each other, journaled through
//!   [`FireJournal`]. Ctrl-C ends it cleanly.
//! - **`status`** replays the fire journal lock-free. It creates nothing.
//!
//! Exit codes match `wisp queue`: `0` clean, `1` ran and something failed
//! (or a read failed), `2` a refusal.

use crate::session::{self, ChatSession};
use schedules::dynamic::{
    dynamic_dir, validate_dynamic_payload, validate_name, CreatorAccess, DynamicError,
    DynamicPatch, DynamicSchedule, DynamicTiming, JournalScheduleProvider, NewDynamicSchedule,
    ScheduleProvider, TrustVerdict, CREATOR_PROJECT_OWNER,
};
use schedules::file::{read_schedule, Schedule, ScheduleSet};
use schedules::journal::{journal_dir, read_journal, Fire, FireJournal, FireOutcome, FireRecord};
use schedules::runner::{format_minute, FireDone, FireHandler, Runner, SystemClock, UtcMinute};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Session root `status` falls back to when none is named.
const DEFAULT_ROOT: &str = ".wisp-chat";
/// The journal name every schedules verb falls back to.
const DEFAULT_NAME: &str = "schedules";

/// `wisp schedules list [project-dir] [--json] [--dynamic]`
/// | `wisp schedules add <project-dir> <name> (--cron <expr> | --at <minute>) --payload <json>`
/// | `wisp schedules update <project-dir> <name> [--cron <expr> | --at <minute>] [--payload <json>]`
/// | `wisp schedules enable|disable|remove <project-dir> <name>`
/// | `wisp schedules check <schedule-file> [--count <n>] [--json]`
/// | `wisp schedules run [project-dir] [--session-root <dir>] [--name <schedules>] [--events <path>]`
/// | `wisp schedules status [session-root] [--name <schedules>] [--json]`
pub(crate) const USAGE: &str = "usage: wisp schedules list [project-dir] [--json] [--dynamic] | wisp schedules add <project-dir> <name> (--cron <expr> | --at <minute>) --payload <json> | wisp schedules update <project-dir> <name> [--cron <expr> | --at <minute>] [--payload <json>] | wisp schedules enable|disable|remove <project-dir> <name> | wisp schedules check <schedule-file> [--count <n>] [--json] | wisp schedules run [project-dir] [--session-root <dir>] [--name <schedules>] [--events <path>] | wisp schedules status [session-root] [--name <schedules>] [--json]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    List,
    Add,
    Update,
    Enable,
    Disable,
    Remove,
    Check,
    Run,
    Status,
}

impl Verb {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "list" => Some(Self::List),
            "add" => Some(Self::Add),
            "update" => Some(Self::Update),
            "enable" => Some(Self::Enable),
            "disable" => Some(Self::Disable),
            "remove" => Some(Self::Remove),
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
    /// The project directory (`list`, `add`, `update`, `enable`,
    /// `disable`, `remove`, `run`) or the target path (`check`,
    /// `status`).
    pub(crate) path: PathBuf,
    /// The session root a run journals under, or a status reads.
    pub(crate) root: PathBuf,
    /// The journal name for run/status, or the schedule name for the
    /// dynamic mutating verbs.
    pub(crate) name: String,
    /// How many next fire times `check` prints.
    pub(crate) count: usize,
    /// JSON projection (`list`, `check`, `status`).
    pub(crate) json: bool,
    /// Where the run's event stream goes (`run --events`).
    pub(crate) events: Option<PathBuf>,
    /// Dynamic timing for `add`/`update` (`--cron`).
    pub(crate) cron: Option<String>,
    /// Dynamic one-time timing for `add`/`update` (`--at`).
    pub(crate) at: Option<String>,
    /// Dynamic payload JSON text for `add`/`update` (`--payload`).
    pub(crate) payload: Option<String>,
    /// `list --dynamic`: list only the dynamic store.
    pub(crate) dynamic_only: bool,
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
    let mut cron: Option<String> = None;
    let mut at: Option<String> = None;
    let mut payload: Option<String> = None;
    let mut dynamic_only = false;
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
                if !matches!(verb, Verb::Run | Verb::Status) {
                    return Err(format!("--name does not apply here; {USAGE}"));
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
                if !matches!(verb, Verb::List | Verb::Check | Verb::Status) {
                    return Err(format!("--json does not apply here; {USAGE}"));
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
            "--cron" | "--at" | "--payload" => {
                let flag = args[index].clone();
                if !matches!(verb, Verb::Add | Verb::Update) {
                    return Err(format!("{flag} does not apply here; {USAGE}"));
                }
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(format!("{flag} needs a value; {USAGE}"));
                };
                let slot = match flag.as_str() {
                    "--cron" => &mut cron,
                    "--at" => &mut at,
                    _ => &mut payload,
                };
                if slot.is_some() {
                    return Err(format!("{flag} given twice; {USAGE}"));
                }
                *slot = Some(value.clone());
            }
            "--dynamic" => {
                if verb != Verb::List {
                    return Err(format!("--dynamic does not apply here; {USAGE}"));
                }
                dynamic_only = true;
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
                cron: None,
                at: None,
                payload: None,
                dynamic_only,
            })
        }
        Verb::Add => {
            if positional.len() != 2 {
                return Err(format!(
                    "wisp schedules add takes <project-dir> <name>; {USAGE}"
                ));
            }
            if cron.is_some() == at.is_some() {
                return Err(format!(
                    "wisp schedules add requires exactly one of --cron or --at; {USAGE}"
                ));
            }
            if payload.is_none() {
                return Err(format!(
                    "wisp schedules add requires --payload <json>; {USAGE}"
                ));
            }
            let project = PathBuf::from(&positional[0]);
            Ok(Plan {
                verb,
                path: project.clone(),
                root: project,
                name: positional[1].clone(),
                count: 0,
                json: false,
                events: None,
                cron,
                at,
                payload,
                dynamic_only: false,
            })
        }
        Verb::Update => {
            if positional.len() != 2 {
                return Err(format!(
                    "wisp schedules update takes <project-dir> <name>; {USAGE}"
                ));
            }
            if cron.is_some() && at.is_some() {
                return Err(format!(
                    "wisp schedules update accepts at most one of --cron or --at; {USAGE}"
                ));
            }
            if cron.is_none() && at.is_none() && payload.is_none() {
                return Err(format!(
                    "wisp schedules update requires --cron, --at, or --payload; {USAGE}"
                ));
            }
            let project = PathBuf::from(&positional[0]);
            Ok(Plan {
                verb,
                path: project.clone(),
                root: project,
                name: positional[1].clone(),
                count: 0,
                json: false,
                events: None,
                cron,
                at,
                payload,
                dynamic_only: false,
            })
        }
        Verb::Enable | Verb::Disable | Verb::Remove => {
            if positional.len() != 2 {
                return Err(format!(
                    "wisp schedules {} takes <project-dir> <name>; {USAGE}",
                    verb_name(verb)
                ));
            }
            let project = PathBuf::from(&positional[0]);
            Ok(Plan {
                verb,
                path: project.clone(),
                root: project,
                name: positional[1].clone(),
                count: 0,
                json: false,
                events: None,
                cron: None,
                at: None,
                payload: None,
                dynamic_only: false,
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
                cron: None,
                at: None,
                payload: None,
                dynamic_only: false,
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
                cron: None,
                at: None,
                payload: None,
                dynamic_only: false,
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
                cron: None,
                at: None,
                payload: None,
                dynamic_only: false,
            })
        }
    }
}

fn verb_name(verb: Verb) -> &'static str {
    match verb {
        Verb::List => "list",
        Verb::Add => "add",
        Verb::Update => "update",
        Verb::Enable => "enable",
        Verb::Disable => "disable",
        Verb::Remove => "remove",
        Verb::Check => "check",
        Verb::Run => "run",
        Verb::Status => "status",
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
        Verb::Add | Verb::Update | Verb::Enable | Verb::Disable | Verb::Remove => {
            run_mutation(&plan);
        }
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

fn dynamic_json_items(entries: &[DynamicSchedule], now: u64) -> Vec<String> {
    entries
        .iter()
        .map(|entry| {
            let next = entry
                .next_after(now)
                .map(|minute| format_minute(UtcMinute(minute)));
            format!(
                "{{\"name\":\"{}\",\"kind\":\"{}\",\"expression\":\"{}\",\"next\":{},\"enabled\":{},\"state\":\"{}\",\"creator\":\"{}\",\"payload_bytes\":{}}}",
                json_escape(&entry.name),
                entry.timing.kind(),
                json_escape(entry.timing.expression()),
                match next {
                    Some(minute) => format!("\"{}\"", json_escape(&minute)),
                    None => "null".to_string(),
                },
                entry.enabled,
                entry.state.as_str(),
                json_escape(&entry.creator),
                entry.payload.len(),
            )
        })
        .collect()
}

fn dynamic_text_lines(entries: &[DynamicSchedule], now: u64, project: &Path) -> Vec<String> {
    entries
        .iter()
        .map(|entry| {
            let next = entry
                .next_after(now)
                .map(|minute| format_minute(UtcMinute(minute)))
                .unwrap_or_else(|| "never".to_string());
            format!(
                "{} dynamic kind={} expression=\"{}\" next={} enabled={} state={} creator={} payload_bytes={} path={}",
                entry.name,
                entry.timing.kind(),
                entry.timing.expression(),
                next,
                entry.enabled,
                entry.state.as_str(),
                entry.creator,
                entry.payload.len(),
                dynamic_dir(project).display(),
            )
        })
        .collect()
}

/// `list`: discovers the project's static and dynamic schedules for
/// display, collecting invalid static files instead of stopping at the
/// first one. Creates nothing.
fn list(plan: &Plan) -> Result<(String, bool), String> {
    let now = now_minute();
    let provider = JournalScheduleProvider::for_project(&plan.path);
    let dynamic_entries = provider.list().map_err(|error| error.to_string())?;
    if plan.dynamic_only {
        if plan.json {
            let dynamic = dynamic_json_items(&dynamic_entries, now);
            return Ok((
                format!(
                    "{{\"schedules\":[],\"dynamic\":[{}],\"invalid\":[]}}",
                    dynamic.join(",")
                ),
                true,
            ));
        }
        let lines = dynamic_text_lines(&dynamic_entries, now, &plan.path);
        let text = if lines.is_empty() {
            format!(
                "no dynamic schedules under {}",
                dynamic_dir(&plan.path).display()
            )
        } else {
            lines.join("\n")
        };
        return Ok((text, true));
    }
    let discovery = crate::extensions::schedule_discovery(&plan.path);
    let valid = discovery.invalid.is_empty();
    if plan.json {
        let schedules: Vec<String> = discovery
            .schedules
            .iter()
            .map(|schedule| {
                let next = schedule
                    .cron
                    .next_after(now)
                    .map(|minute| format_minute(UtcMinute(minute)));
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
        let dynamic = dynamic_json_items(&dynamic_entries, now);
        let invalid: Vec<String> = discovery
            .invalid
            .iter()
            .map(|error| format!("\"{}\"", json_escape(&error.to_string())))
            .collect();
        return Ok((
            format!(
                "{{\"schedules\":[{}],\"dynamic\":[{}],\"invalid\":[{}]}}",
                schedules.join(","),
                dynamic.join(","),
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
                .map(|minute| format_minute(UtcMinute(minute)))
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
    lines.extend(dynamic_text_lines(&dynamic_entries, now, &plan.path));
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

fn map_dynamic_error(error: DynamicError) -> (i32, String) {
    let code = match &error {
        DynamicError::Invalid(_) | DynamicError::Refused(_) => 2,
        DynamicError::Corrupt(_) | DynamicError::Store(_) => 1,
    };
    (code, error.to_string())
}

fn timing_from_plan(plan: &Plan) -> Result<Option<DynamicTiming>, (i32, String)> {
    match (&plan.cron, &plan.at) {
        (Some(expression), None) => DynamicTiming::parse_cron(expression)
            .map(Some)
            .map_err(map_dynamic_error),
        (None, Some(at)) => DynamicTiming::parse_once(at)
            .map(Some)
            .map_err(map_dynamic_error),
        (None, None) => Ok(None),
        (Some(_), Some(_)) => Err((2, "give one of --cron or --at, not both".to_string())),
    }
}

fn ensure_no_static_collision(project: &Path, name: &str) -> Result<(), (i32, String)> {
    let discovery = crate::extensions::schedule_discovery(project);
    if discovery
        .schedules
        .iter()
        .any(|schedule| schedule.name == name)
    {
        return Err((
            2,
            format!("dynamic schedule {name:?} collides with a static schedule"),
        ));
    }
    Ok(())
}

fn mutation_text(prefix: &str, entry: &DynamicSchedule) -> String {
    format!(
        "{prefix} {} kind={} expression=\"{}\" enabled={} state={} creator={}",
        entry.name,
        entry.timing.kind(),
        entry.timing.expression(),
        entry.enabled,
        entry.state.as_str(),
        entry.creator,
    )
}

fn mutate(plan: &Plan) -> Result<String, (i32, String)> {
    let mut provider = JournalScheduleProvider::for_project(&plan.path);
    match plan.verb {
        Verb::Add => {
            validate_name(&plan.name).map_err(map_dynamic_error)?;
            ensure_no_static_collision(&plan.path, &plan.name)?;
            let Some(timing) = timing_from_plan(plan)? else {
                return Err((2, "add requires --cron or --at".to_string()));
            };
            let Some(payload) = plan.payload.clone() else {
                return Err((2, "add requires --payload <json>".to_string()));
            };
            validate_dynamic_payload(&payload).map_err(map_dynamic_error)?;
            let created = provider
                .create(NewDynamicSchedule::new(
                    plan.name.clone(),
                    timing,
                    payload,
                    CREATOR_PROJECT_OWNER,
                ))
                .map_err(map_dynamic_error)?;
            Ok(mutation_text("added", &created))
        }
        Verb::Update => {
            validate_name(&plan.name).map_err(map_dynamic_error)?;
            ensure_no_static_collision(&plan.path, &plan.name)?;
            let timing = timing_from_plan(plan)?;
            if timing.is_none() && plan.payload.is_none() {
                return Err((2, "update requires timing or payload".to_string()));
            }
            if let Some(payload) = &plan.payload {
                validate_dynamic_payload(payload).map_err(map_dynamic_error)?;
            }
            let mut patch = DynamicPatch::new(CREATOR_PROJECT_OWNER);
            if let Some(timing) = timing {
                patch = patch.with_timing(timing);
            }
            if let Some(payload) = plan.payload.clone() {
                patch = patch.with_payload(payload);
            }
            let updated = provider
                .update(&plan.name, patch)
                .map_err(map_dynamic_error)?;
            Ok(mutation_text("updated", &updated))
        }
        Verb::Enable | Verb::Disable => {
            let enable = plan.verb == Verb::Enable;
            let entry = provider
                .set_enabled(&plan.name, enable)
                .map_err(map_dynamic_error)?;
            Ok(mutation_text(
                if enable { "enabled" } else { "disabled" },
                &entry,
            ))
        }
        Verb::Remove => {
            let removed = provider.remove(&plan.name).map_err(map_dynamic_error)?;
            Ok(format!("removed {}", removed.name))
        }
        _ => Err((2, format!("not a mutating verb: {:?}", plan.verb))),
    }
}

fn run_mutation(plan: &Plan) -> ! {
    match mutate(plan) {
        Ok(text) => {
            println!("{text}");
            std::process::exit(0);
        }
        Err((code, message)) => {
            eprintln!("{message}");
            std::process::exit(code);
        }
    }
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

    fn fire_dynamic(
        &mut self,
        schedule: &DynamicSchedule,
        _fire: &Fire,
    ) -> Result<FireDone, String> {
        let reply = self.chat.exec_turn(schedule.payload.as_str())?;
        Ok(FireDone {
            summary: reply.clone(),
            bytes: reply.len() as u64,
        })
    }
}

/// The CLI's per-fire creator access check: resolves the project's
/// current trust standing from the existing trust store.
#[derive(Debug)]
struct ProjectTrustAccess {
    project_dir: PathBuf,
}

impl CreatorAccess for ProjectTrustAccess {
    fn check(&self, _schedule: &DynamicSchedule) -> TrustVerdict {
        use config::trust::Trust;
        match crate::authority::creator_trust_standing(&self.project_dir) {
            Ok(Some(Trust::Never)) => {
                TrustVerdict::denied("project untrusted (/trust always to load them)")
            }
            Ok(Some(Trust::Always)) => TrustVerdict::allowed("project trusted"),
            Ok(None) => TrustVerdict::allowed("project trust undecided"),
            Err(error) => TrustVerdict::denied(format!("project trust unchecked: {error}")),
        }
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
    let discovery = crate::extensions::schedule_discovery(&plan.path);
    if !discovery.invalid.is_empty() {
        for error in &discovery.invalid {
            eprintln!("schedule refused: {error}");
        }
        std::process::exit(2);
    }
    let mut dynamic_provider = JournalScheduleProvider::for_project(&plan.path);
    let dynamic_entries = ScheduleProvider::list(&dynamic_provider).unwrap_or_else(|error| {
        eprintln!("dynamic schedules refused: {error}");
        std::process::exit(2);
    });
    for entry in &dynamic_entries {
        if discovery
            .schedules
            .iter()
            .any(|schedule| schedule.name == entry.name)
        {
            eprintln!(
                "schedule {:?} is declared both statically and dynamically",
                entry.name
            );
            std::process::exit(2);
        }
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
    let access = ProjectTrustAccess {
        project_dir: plan.path.clone(),
    };
    let mut runner = Runner::with_dynamic(
        sets,
        records.clone(),
        &clock,
        &mut handler,
        journal,
        &mut dynamic_provider,
        &access,
    );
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
