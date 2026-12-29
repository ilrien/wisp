//! Opt-in built-in `tool/schedule`: the model-facing creator surface for
//! dynamic schedules (`docs/design/dynamic-schedules-v0.md`).
//!
//! Disabled unless the user config enables `tools.builtins = schedule`.
//! It runs through the ordinary catalog, hard-deny, approval, hook, and
//! journal path as every host tool. Every action refuses in a project
//! whose trust standing is `never` (or unreadable), and each actual fire
//! re-checks the creator's standing independently.

use crate::authority::creator_trust_standing_with;
use config::trust::Trust;
use provider::JVal;
use schedules::dynamic::{
    validate_dynamic_payload, validate_name, DynamicPatch, DynamicSchedule, DynamicTiming,
    JournalScheduleProvider, NewDynamicSchedule, ScheduleProvider, CREATOR_PROJECT_OWNER,
};
use schedules::file::discover_all;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The optional built-in host tool shipped by this module.
pub(crate) const TOOL: &str = "tool/schedule";
/// The `tools.builtins` name that enables this capability.
pub(crate) const BUILTIN_NAME: &str = config::BUILTIN_SCHEDULE;
/// Provider-facing description; kept short because it rides every
/// request whenever the optional built-in is enabled.
pub(crate) const TOOL_DESCRIPTION: &str = "create, inspect, update, enable, disable, or remove dynamic creator-owned schedules stored in this project; action is create, get, list, update, enable, disable, or remove; create takes name, exactly one of cron or at, and a payload object with task and optional context; changes run under the ordinary approval gate and the project's ambient authority";

/// A validated `tool/schedule` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ScheduleAction {
    Create {
        name: String,
        timing: DynamicTiming,
        payload: String,
    },
    Get {
        name: String,
    },
    List,
    Update {
        name: String,
        timing: Option<DynamicTiming>,
        payload: Option<String>,
    },
    Enable {
        name: String,
    },
    Disable {
        name: String,
    },
    Remove {
        name: String,
    },
}

fn field<'a>(fields: &'a [(String, JVal)], key: &str) -> Option<&'a JVal> {
    fields
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn required_name(fields: &[(String, JVal)]) -> Result<String, String> {
    let name = field(fields, "name")
        .and_then(JVal::as_str)
        .ok_or_else(|| "name must be a string".to_string())?;
    validate_name(name).map_err(|error| error.to_string())?;
    Ok(name.to_string())
}

fn parse_timing(fields: &[(String, JVal)]) -> Result<Option<DynamicTiming>, String> {
    let cron = match field(fields, "cron") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| "cron must be a string".to_string())?,
        ),
    };
    let at = match field(fields, "at") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| "at must be a string".to_string())?,
        ),
    };
    match (cron, at) {
        (Some(_), Some(_)) => Err("give one of cron or at, not both".to_string()),
        (Some(text), None) => DynamicTiming::parse_cron(text)
            .map(Some)
            .map_err(|error| error.to_string()),
        (None, Some(text)) => DynamicTiming::parse_once(text)
            .map(Some)
            .map_err(|error| error.to_string()),
        (None, None) => Ok(None),
    }
}

fn stringify_into(value: &JVal, out: &mut String) -> Result<(), String> {
    match value {
        JVal::Null => out.push_str("null"),
        JVal::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        JVal::Int(number) => out.push_str(&number.to_string()),
        JVal::Float(number) => {
            if !number.is_finite() {
                return Err("payload contains a non-finite number".to_string());
            }
            out.push_str(&number.to_string());
        }
        JVal::Str(text) => out.push_str(&provider::esc(text)),
        JVal::Arr(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                stringify_into(item, out)?;
            }
            out.push(']');
        }
        JVal::Obj(pairs) => {
            out.push('{');
            for (index, (key, item)) in pairs.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&provider::esc(key));
                out.push(':');
                stringify_into(item, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn parse_payload(fields: &[(String, JVal)]) -> Result<Option<String>, String> {
    match field(fields, "payload") {
        None => Ok(None),
        Some(JVal::Obj(pairs)) => {
            let mut out = String::from("{");
            for (index, (key, value)) in pairs.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&provider::esc(key));
                out.push(':');
                stringify_into(value, &mut out)?;
            }
            out.push('}');
            if let Err(error) = validate_dynamic_payload(&out) {
                return Err(format!("payload refused: {error}"));
            }
            Ok(Some(out))
        }
        Some(_) => Err("payload must be a JSON object".to_string()),
    }
}

/// Parses and validates the tool's JSON arguments.
pub(crate) fn parse_request(args: &[u8]) -> Result<ScheduleAction, String> {
    let value =
        provider::parse_json(args).map_err(|_| "schedule requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("schedule requires a JSON object".to_string());
    };
    let mut seen = BTreeSet::new();
    for (key, _) in &fields {
        if !seen.insert(key.as_str()) {
            return Err(format!("duplicate field {key:?}"));
        }
    }
    let action = field(&fields, "action")
        .and_then(JVal::as_str)
        .ok_or_else(|| "action must be a string".to_string())?;
    let allowed: &[&str] = match action {
        "create" => &["action", "name", "cron", "at", "payload"],
        "get" | "enable" | "disable" | "remove" => &["action", "name"],
        "list" => &["action"],
        "update" => &["action", "name", "cron", "at", "payload"],
        other => {
            return Err(format!(
                "unknown action {other:?}; expected create, get, list, update, enable, disable, or remove"
            ))
        }
    };
    for (key, _) in &fields {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("unknown field {key:?} for action {action:?}"));
        }
    }
    match action {
        "list" => Ok(ScheduleAction::List),
        "get" => Ok(ScheduleAction::Get {
            name: required_name(&fields)?,
        }),
        "enable" => Ok(ScheduleAction::Enable {
            name: required_name(&fields)?,
        }),
        "disable" => Ok(ScheduleAction::Disable {
            name: required_name(&fields)?,
        }),
        "remove" => Ok(ScheduleAction::Remove {
            name: required_name(&fields)?,
        }),
        "create" => {
            let name = required_name(&fields)?;
            let Some(timing) = parse_timing(&fields)? else {
                return Err("create requires cron or at".to_string());
            };
            let Some(payload) = parse_payload(&fields)? else {
                return Err("create requires payload".to_string());
            };
            Ok(ScheduleAction::Create {
                name,
                timing,
                payload,
            })
        }
        "update" => {
            let name = required_name(&fields)?;
            let timing = parse_timing(&fields)?;
            let payload = parse_payload(&fields)?;
            if timing.is_none() && payload.is_none() {
                return Err("update requires cron, at, or payload".to_string());
            }
            Ok(ScheduleAction::Update {
                name,
                timing,
                payload,
            })
        }
        _ => Err(format!("unknown action {action:?}")),
    }
}

fn ensure_no_static_collision(project_dir: &Path, name: &str) -> Result<(), String> {
    let discovery = discover_all(project_dir);
    if discovery
        .schedules
        .iter()
        .any(|schedule| schedule.name == name)
    {
        return Err(format!(
            "dynamic schedule {name:?} collides with a static schedule"
        ));
    }
    Ok(())
}

fn shape_fields(entry: &DynamicSchedule) -> String {
    format!(
        "\"name\":{},\"kind\":\"{}\",\"expression\":{},\"enabled\":{},\"state\":\"{}\",\"creator\":{},\"payload_bytes\":{}",
        provider::esc(&entry.name),
        entry.timing.kind(),
        provider::esc(entry.timing.expression()),
        entry.enabled,
        entry.state.as_str(),
        provider::esc(&entry.creator),
        entry.payload.len(),
    )
}

fn shape_meta(entry: &DynamicSchedule) -> String {
    format!("{{{}}}", shape_fields(entry))
}

fn shape_get(entry: &DynamicSchedule) -> String {
    format!(
        "{{{},\"payload\":{}}}",
        shape_fields(entry),
        provider::esc(&entry.payload)
    )
}

/// Executes a validated action against the project's dynamic store.
pub(crate) fn execute(project_dir: &Path, action: ScheduleAction) -> Result<String, String> {
    let mut provider = JournalScheduleProvider::for_project(project_dir);
    match action {
        ScheduleAction::Create {
            name,
            timing,
            payload,
        } => {
            ensure_no_static_collision(project_dir, &name)?;
            let entry = provider
                .create(NewDynamicSchedule::new(
                    name,
                    timing,
                    payload,
                    CREATOR_PROJECT_OWNER,
                ))
                .map_err(|error| error.to_string())?;
            Ok(shape_meta(&entry))
        }
        ScheduleAction::Get { name } => {
            match provider.get(&name).map_err(|error| error.to_string())? {
                Some(entry) => Ok(shape_get(&entry)),
                None => Err(format!("dynamic schedule {name:?} not found")),
            }
        }
        ScheduleAction::List => {
            let entries = provider.list().map_err(|error| error.to_string())?;
            let items: Vec<String> = entries.iter().map(shape_meta).collect();
            Ok(format!("{{\"schedules\":[{}]}}", items.join(",")))
        }
        ScheduleAction::Update {
            name,
            timing,
            payload,
        } => {
            ensure_no_static_collision(project_dir, &name)?;
            let mut patch = DynamicPatch::new(CREATOR_PROJECT_OWNER);
            if let Some(timing) = timing {
                patch = patch.with_timing(timing);
            }
            if let Some(payload) = payload {
                patch = patch.with_payload(payload);
            }
            let entry = provider
                .update(&name, patch)
                .map_err(|error| error.to_string())?;
            Ok(shape_meta(&entry))
        }
        ScheduleAction::Enable { name } => {
            let entry = provider
                .set_enabled(&name, true)
                .map_err(|error| error.to_string())?;
            Ok(shape_meta(&entry))
        }
        ScheduleAction::Disable { name } => {
            let entry = provider
                .set_enabled(&name, false)
                .map_err(|error| error.to_string())?;
            Ok(shape_meta(&entry))
        }
        ScheduleAction::Remove { name } => {
            let entry = provider.remove(&name).map_err(|error| error.to_string())?;
            Ok(shape_meta(&entry))
        }
    }
}

/// Runs the tool: trust-gated, parsed, then executed against the project.
pub(crate) fn run(project_dir: &Path, args: &[u8]) -> Result<String, String> {
    run_with_store(project_dir, config::trust::default_path(), args)
}

pub(crate) fn run_with_store(
    project_dir: &Path,
    store_path: Result<PathBuf, config::trust::TrustError>,
    args: &[u8],
) -> Result<String, String> {
    let action = parse_request(args)?;
    let standing = match creator_trust_standing_with(project_dir, store_path) {
        Ok(standing) => standing,
        Err(error) => return Err(format!("project trust unchecked: {error}")),
    };
    if standing == Some(Trust::Never) {
        return Err(
            "project untrusted: dynamic schedules disabled (/trust always to load them)"
                .to_string(),
        );
    }
    execute(project_dir, action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use config::trust::TrustError;
    use schedules::dynamic::{dynamic_dir, read_dynamic_records, DynamicRecord};

    fn scratch(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wisp-schedule-tool-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch root");
        path
    }

    fn run_ok(project: &Path, store: &Path, args: &str) -> String {
        run_with_store(project, Ok(store.to_path_buf()), args.as_bytes())
            .unwrap_or_else(|error| panic!("tool call failed: {error}"))
    }

    #[test]
    fn parses_every_action_and_refuses_bad_arguments() {
        assert!(matches!(
            parse_request(br#"{"action":"list"}"#).expect("list parses"),
            ScheduleAction::List
        ));
        assert!(matches!(
            parse_request(
                br#"{"action":"create","name":"digest","cron":"*/5 * * * *","payload":{"task":"Summarize"}}"#
            )
            .expect("create parses"),
            ScheduleAction::Create { .. }
        ));
        assert!(matches!(
            parse_request(
                br#"{"action":"create","name":"once","at":"2026-12-29T10:00Z","payload":{"task":"Go"}}"#
            )
            .expect("once parses"),
            ScheduleAction::Create {
                timing,
                ..
            } if timing.kind() == "once"
        ));
        assert!(matches!(
            parse_request(br#"{"action":"get","name":"digest"}"#).expect("get parses"),
            ScheduleAction::Get { .. }
        ));
        assert!(matches!(
            parse_request(br#"{"action":"update","name":"digest","payload":{"task":"New"}}"#)
                .expect("update parses"),
            ScheduleAction::Update {
                timing: None,
                payload: Some(_),
                ..
            }
        ));

        for bad in [
            "{}",
            "[]",
            r#"{"action":"bogus"}"#,
            r#"{"action":"create","name":"x","cron":"* * * * *","at":"2026-12-29T10:00Z","payload":{"task":"x"}}"#,
            r#"{"action":"create","name":"x","payload":{"task":"x"}}"#,
            r#"{"action":"create","name":"x","cron":"* * * * *"}"#,
            r#"{"action":"create","name":"x","cron":"* * * * *","payload":{"task":""}}"#,
            r#"{"action":"create","name":"bad name","cron":"* * * * *","payload":{"task":"x"}}"#,
            r#"{"action":"update","name":"x"}"#,
            r#"{"action":"list","name":"x"}"#,
            r#"{"action":"get","name":"x","extra":1}"#,
            r#"{"action":"get","name":"x","name":"y"}"#,
        ] {
            assert!(
                parse_request(bad.as_bytes()).is_err(),
                "arguments {bad:?} must refuse"
            );
        }
    }

    #[test]
    fn tool_creates_lists_gets_updates_enables_disables_and_removes() {
        let project = scratch("lifecycle");
        let store = project.join("trust");
        let created = run_ok(
            &project,
            &store,
            r#"{"action":"create","name":"digest","cron":"*/5 * * * *","payload":{"task":"Summarize","context":"daily"}}"#,
        );
        assert!(created.contains("\"name\":\"digest\""), "{created}");
        assert!(created.contains("\"kind\":\"cron\""), "{created}");
        assert!(
            created.contains("\"creator\":\"project-owner\""),
            "{created}"
        );
        assert!(created.contains("\"state\":\"active\""), "{created}");
        assert!(created.contains("\"payload_bytes\":"), "{created}");
        assert!(
            !created.contains("\"payload\":"),
            "meta omits payload: {created}"
        );

        let listed = run_ok(&project, &store, r#"{"action":"list"}"#);
        assert!(listed.starts_with("{\"schedules\":["), "{listed}");
        assert!(listed.contains("\"name\":\"digest\""), "{listed}");
        assert!(
            !listed.contains("Summarize"),
            "list omits payload: {listed}"
        );

        let got = run_ok(&project, &store, r#"{"action":"get","name":"digest"}"#);
        assert!(got.contains("\"payload\":"), "{got}");
        assert!(got.contains("Summarize"), "{got}");

        let disabled = run_ok(&project, &store, r#"{"action":"disable","name":"digest"}"#);
        assert!(disabled.contains("\"enabled\":false"), "{disabled}");
        let enabled = run_ok(&project, &store, r#"{"action":"enable","name":"digest"}"#);
        assert!(enabled.contains("\"enabled\":true"), "{enabled}");

        let updated = run_ok(
            &project,
            &store,
            r#"{"action":"update","name":"digest","at":"2026-12-29T10:00Z","payload":{"task":"Once"}}"#,
        );
        assert!(updated.contains("\"kind\":\"once\""), "{updated}");
        assert!(updated.contains("2026-12-29T10:00Z"), "{updated}");

        let removed = run_ok(&project, &store, r#"{"action":"remove","name":"digest"}"#);
        assert!(removed.contains("\"name\":\"digest\""), "{removed}");
        let missing = run_with_store(
            &project,
            Ok(store.clone()),
            br#"{"action":"get","name":"digest"}"#,
        )
        .expect_err("removed schedule is missing");
        assert!(missing.contains("not found"), "{missing}");

        let records = read_dynamic_records(&dynamic_dir(&project)).expect("records");
        assert!(records.iter().any(|record| matches!(
            record,
            DynamicRecord::Created { name, creator, .. }
                if name == "digest" && creator == CREATOR_PROJECT_OWNER
        )));
    }

    #[test]
    fn tool_refuses_untrusted_unchecked_and_static_collision() {
        let project = scratch("refusals");
        let key = config::trust::canonical_key(&project).expect("canonical key");

        let store = project.join("trust-never");
        std::fs::write(&store, format!("{key} = never\n")).expect("trust writes");
        let error = run_with_store(&project, Ok(store), br#"{"action":"list"}"#)
            .expect_err("never refuses");
        assert!(error.contains("project untrusted"), "{error}");
        assert!(!dynamic_dir(&project).exists(), "refusal creates nothing");

        let malformed = project.join("trust-bad");
        std::fs::write(&malformed, "not a trust line\n").expect("trust writes");
        let error = run_with_store(&project, Ok(malformed), br#"{"action":"list"}"#)
            .expect_err("unreadable store refuses");
        assert!(error.contains("project trust unchecked"), "{error}");

        let error = run_with_store(
            &project,
            Err(TrustError::Io {
                path: PathBuf::from("trust"),
                message: "HOME unset".to_string(),
            }),
            br#"{"action":"list"}"#,
        )
        .expect_err("path error refuses");
        assert!(error.contains("project trust unchecked"), "{error}");

        let static_dir = project.join(".wisp-chat").join("schedules");
        std::fs::create_dir_all(&static_dir).expect("schedules dir");
        std::fs::write(
            static_dir.join("static.md"),
            "---\nname: static\ncron: \"* * * * *\"\n---\nBody.\n",
        )
        .expect("static writes");
        let allowed_store = project.join("trust-missing");
        let error = run_with_store(
            &project,
            Ok(allowed_store),
            br#"{"action":"create","name":"static","cron":"* * * * *","payload":{"task":"x"}}"#,
        )
        .expect_err("static collision refuses");
        assert!(error.contains("collides"), "{error}");
    }
}
