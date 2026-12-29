//! `wisp hooks list`: discover and validate declarative hook files
//! (`docs/design/hooks-v1.md`).
//!
//! The listing is read-only: it parses `.wisp-chat/hooks/*.md`, shows each
//! declaration's class, event map, channel scope, enabled flag, and path,
//! and reports invalid files. It starts no session or plugin, executes no
//! hook code, creates nothing, and makes no network call.
//!
//! `wisp hooks receipts <session-root> --session <id> [--json]` replays
//! the session's `hook-receipts/` journal (`docs/design/hook-receipts-v0.md`)
//! lock-free and read-only.

use hooks::declaration::{class_word, discover_all, HookDeclaration, HookDiscovery, HOOKS_DIR};
use hooks::{read_receipts, ReceiptRecord, HOOK_RECEIPTS_DIR};
use std::path::{Path, PathBuf};

pub(crate) const USAGE: &str =
    "usage: wisp hooks list [project-dir] [--json]; wisp hooks receipts <session-root> --session <id> [--json]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) project: PathBuf,
    pub(crate) json: bool,
}

fn json_escape(value: &str) -> String {
    crate::session::json_escape(value)
}

fn plan(rest: &[String]) -> Result<Plan, String> {
    let mut project: Option<PathBuf> = None;
    let mut json = false;
    for arg in rest {
        match arg.as_str() {
            "--json" => json = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown hooks option {other:?}; {USAGE}"));
            }
            other => {
                if project.is_some() {
                    return Err(format!("wisp hooks list takes one project dir; {USAGE}"));
                }
                project = Some(PathBuf::from(other));
            }
        }
    }
    Ok(Plan {
        project: project.unwrap_or_else(|| PathBuf::from(".")),
        json,
    })
}

fn hook_json(hook: &HookDeclaration) -> String {
    let events: Vec<String> = hook
        .events
        .tokens()
        .into_iter()
        .map(|token| format!("\"{}\"", json_escape(&token)))
        .collect();
    format!(
        "{{\"name\":\"{}\",\"class\":\"{}\",\"events\":[{}],\"channel\":\"{}\",\"description\":\"{}\",\"enabled\":{},\"path\":\"{}\"}}",
        json_escape(&hook.name),
        class_word(hook.class),
        events.join(","),
        json_escape(&hook.channel.describe()),
        json_escape(&hook.description),
        hook.enabled,
        json_escape(&hook.path.display().to_string()),
    )
}

/// Renders one discovery pass: the text or JSON payload and whether every
/// discovered file was valid.
pub(crate) fn render(discovery: &HookDiscovery, project: &Path, json: bool) -> (String, bool) {
    let valid = discovery.invalid.is_empty();
    if json {
        let hooks: Vec<String> = discovery.hooks.iter().map(hook_json).collect();
        let invalid: Vec<String> = discovery
            .invalid
            .iter()
            .map(|error| format!("\"{}\"", json_escape(&error.to_string())))
            .collect();
        return (
            format!(
                "{{\"hooks\":[{}],\"invalid\":[{}]}}",
                hooks.join(","),
                invalid.join(",")
            ),
            valid,
        );
    }
    let mut lines = Vec::new();
    for hook in &discovery.hooks {
        lines.push(format!(
            "{} class={} events={} channel={} enabled={} path={}",
            hook.name,
            class_word(hook.class),
            hook.events.describe(),
            hook.channel.describe(),
            hook.enabled,
            hook.path.display()
        ));
    }
    for error in &discovery.invalid {
        lines.push(format!("invalid {error}"));
    }
    if lines.is_empty() {
        lines.push(format!(
            "no hooks under {}",
            project.join(HOOKS_DIR).display()
        ));
    }
    (lines.join("\n"), valid)
}

/// Plan for the read-only receipt view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReceiptsPlan {
    pub(crate) root: PathBuf,
    pub(crate) session: String,
    pub(crate) json: bool,
}

fn plan_receipts(rest: &[String]) -> Result<ReceiptsPlan, String> {
    let mut root: Option<PathBuf> = None;
    let mut session: Option<String> = None;
    let mut json = false;
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--session" => {
                let Some(value) = iter.next() else {
                    return Err(format!("--session needs a session id; {USAGE}"));
                };
                if session.is_some() {
                    return Err(format!("--session given twice; {USAGE}"));
                }
                session = Some(value.clone());
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown hooks receipts option {other:?}; {USAGE}"));
            }
            other => {
                if root.is_some() {
                    return Err(format!(
                        "wisp hooks receipts takes one session root; {USAGE}"
                    ));
                }
                root = Some(PathBuf::from(other));
            }
        }
    }
    let Some(root) = root else {
        return Err(format!(
            "wisp hooks receipts needs a session root; {USAGE}"
        ));
    };
    let Some(session) = session else {
        return Err(format!(
            "wisp hooks receipts needs --session <id>; {USAGE}"
        ));
    };
    Ok(ReceiptsPlan {
        root,
        session,
        json,
    })
}

fn receipt_json(record: &ReceiptRecord) -> String {
    format!(
        "{{\"sequence\":{},\"hook\":\"{}\",\"kind\":\"{}\",\"fact\":\"{}\",\"scope\":\"{}\",\"outcome\":\"{}\",\"order\":{},\"text\":\"{}\"}}",
        record.sequence,
        json_escape(&record.receipt.hook),
        record.receipt.kind.as_str(),
        json_escape(&record.receipt.fact),
        json_escape(&record.receipt.scope),
        record.receipt.outcome.as_str(),
        record.receipt.order,
        json_escape(&record.receipt.text),
    )
}

/// Renders replayed receipts in text or JSON.
pub(crate) fn render_receipts(records: &[ReceiptRecord], session: &str, json: bool) -> String {
    if json {
        let receipts: Vec<String> = records.iter().map(receipt_json).collect();
        return format!(
            "{{\"session\":\"{}\",\"receipts\":[{}]}}",
            json_escape(session),
            receipts.join(",")
        );
    }
    let mut lines = Vec::new();
    for record in records {
        lines.push(format!(
            "{} {} kind={} fact={} scope={} outcome={} order={} text={}",
            record.sequence,
            record.receipt.hook,
            record.receipt.kind.as_str(),
            record.receipt.fact,
            record.receipt.scope,
            record.receipt.outcome.as_str(),
            record.receipt.order,
            record.receipt.text,
        ));
    }
    if lines.is_empty() {
        lines.push(format!("no hook receipts for {session}"));
    }
    lines.join("\n")
}

pub(crate) fn run(args: Vec<String>) -> ! {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["--help"] | ["-h"]
        | ["list", "--help"]
        | ["list", "-h"]
        | ["receipts", "--help"]
        | ["receipts", "-h"] => {
            println!("{USAGE}");
            std::process::exit(0);
        }
        ["receipts", rest @ ..] => {
            let rest: Vec<String> = rest.iter().map(|word| word.to_string()).collect();
            match plan_receipts(&rest) {
                Ok(plan) => {
                    let Some(session) = corelib::SessionId::new(&plan.session).ok() else {
                        eprintln!("hooks receipts: invalid session id {:?}", plan.session);
                        std::process::exit(2);
                    };
                    let dir = plan.root.join(HOOK_RECEIPTS_DIR);
                    let records = if dir.is_dir() {
                        match read_receipts(&dir, &session) {
                            Ok(records) => records,
                            Err(error) => {
                                eprintln!("hooks receipts: {error}");
                                std::process::exit(1);
                            }
                        }
                    } else {
                        Vec::new()
                    };
                    println!(
                        "{}",
                        render_receipts(&records, session.as_str(), plan.json)
                    );
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(2);
                }
            }
        }
        ["list", rest @ ..] => {
            let rest: Vec<String> = rest.iter().map(|word| word.to_string()).collect();
            match plan(&rest) {
                Ok(plan) => {
                    let discovery = discover_all(&plan.project);
                    let (text, valid) = render(&discovery, &plan.project, plan.json);
                    println!("{text}");
                    std::process::exit(if valid { 0 } else { 1 });
                }
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(2);
                }
            }
        }
        _ => {
            eprintln!("hooks: {USAGE}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hooks::parse_declaration;

    #[test]
    fn render_shows_event_maps_and_channel_scopes_in_text_and_json() {
        let hook = parse_declaration(
            Path::new("audit.md"),
            "---\nname: audit\nclass: advisory\nevents: session_started, turn_completed\nchannel: slack:thread\ndescription: Audit trail\n---\n",
        )
        .expect("declaration parses");
        let wildcard = parse_declaration(
            Path::new("all.md"),
            "---\nname: all\nclass: observer\nevents: \"*\"\n---\n",
        )
        .expect("wildcard parses");
        let discovery = HookDiscovery {
            hooks: vec![hook, wildcard],
            invalid: vec![hooks::DeclError::Invalid {
                path: PathBuf::from("bad.md"),
                reason: "class permission is an admission gate".to_string(),
            }],
        };
        let (text, valid) = render(&discovery, Path::new("proj"), false);
        assert!(!valid);
        assert!(text.contains("audit class=advisory events=session_started,turn_completed channel=slack:thread enabled=true path=audit.md"), "{text}");
        assert!(
            text.contains("all class=observer events=* channel=* enabled=true path=all.md"),
            "{text}"
        );
        assert!(text.contains("invalid bad.md: class permission"), "{text}");

        let (json, valid) = render(&discovery, Path::new("proj"), true);
        assert!(!valid);
        assert!(json.contains("\"name\":\"audit\""), "{json}");
        assert!(
            json.contains("\"events\":[\"session_started\",\"turn_completed\"]"),
            "{json}"
        );
        assert!(json.contains("\"channel\":\"slack:thread\""), "{json}");
        assert!(json.contains("\"name\":\"all\""), "{json}");
        assert!(json.contains("\"events\":[\"*\"]"), "{json}");
        assert!(json.contains("\"invalid\":[\"bad.md:"), "{json}");
    }

    #[test]
    fn render_reports_an_empty_set_without_creating_anything() {
        let discovery = HookDiscovery {
            hooks: Vec::new(),
            invalid: Vec::new(),
        };
        let (text, valid) = render(&discovery, Path::new("proj"), false);
        assert!(valid);
        assert_eq!(text, "no hooks under proj/.wisp-chat/hooks");
        let (json, valid) = render(&discovery, Path::new("proj"), true);
        assert!(valid);
        assert_eq!(json, "{\"hooks\":[],\"invalid\":[]}");
    }

    #[test]
    fn plan_accepts_a_project_dir_and_json_and_refuses_extra_args() {
        let args =
            |words: &[&str]| -> Vec<String> { words.iter().map(|word| word.to_string()).collect() };
        assert_eq!(
            plan(&args(&[])).expect("default plan"),
            Plan {
                project: PathBuf::from("."),
                json: false
            }
        );
        assert_eq!(
            plan(&args(&["proj", "--json"])).expect("plan"),
            Plan {
                project: PathBuf::from("proj"),
                json: true
            }
        );
        assert!(plan(&args(&["a", "b"])).is_err());
        assert!(plan(&args(&["--bogus"])).is_err());
    }
}
