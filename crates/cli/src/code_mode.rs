//! Opt-in built-in `tool/code`: a host-executed tool-composition
//! script (`docs/design/code-mode-v0.md`).
//!
//! Disabled unless the user config enables `tools.builtins = code`
//! (eve parity: opt-in, never in the default loadout). The grammar is
//! deliberately small: one line per step, an optional `let` binding, and
//! `$name` / `$name.path` references to earlier step results. The host
//! parses the script, then the session executes each step as an
//! ordinary tool call through the same approval gate, admission,
//! executor, and journal paths as a direct call.

use provider::JVal;
use std::collections::{BTreeMap, BTreeSet};

/// The optional built-in host tool shipped by this module.
pub(crate) const TOOL: &str = "tool/code";
/// The `tools.builtins` name that enables this capability.
pub(crate) const BUILTIN_NAME: &str = config::BUILTIN_CODE;
/// Provider-facing description; kept short because it rides every
/// request whenever the optional built-in is enabled.
pub(crate) const TOOL_DESCRIPTION: &str = "run a small host-executed script that calls cataloged tools in order; script has one step per line as `let name = tool/name {json}` or `tool/name {json}` with optional `$name` or `$name.path` references to earlier results; no loops or conditionals; returns status ok with bound vars, error, step_failed, denied, time_bound, or output_bound";

/// Maximum script size in bytes.
pub(crate) const MAX_SCRIPT_BYTES: usize = 8192;
/// Maximum steps in one script.
pub(crate) const MAX_STEPS: usize = 16;
/// Maximum JSON argument-object size for one step.
pub(crate) const MAX_STEP_ARGS_BYTES: usize = 4096;
/// Maximum JSON result size returned to the model.
pub(crate) const MAX_RESULT_BYTES: usize = 16384;
/// Maximum script runtime before no further step starts, in seconds.
pub(crate) const MAX_SCRIPT_SECONDS: u64 = 120;
/// Maximum optional name label length.
pub(crate) const MAX_NAME_BYTES: usize = 64;
/// Maximum variable name length.
pub(crate) const MAX_VAR_BYTES: usize = 32;
/// Maximum tool name length.
pub(crate) const MAX_TOOL_NAME_BYTES: usize = 128;
/// The journal schema for a started script.
pub(crate) const START_SCHEMA: &str = "eve/code-start-v0";
/// The journal schema for a finished script.
pub(crate) const TERMINAL_SCHEMA: &str = "eve/code-terminal-v0";

/// A validated `tool/code` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodeRequest {
    pub(crate) script: String,
    pub(crate) name: Option<String>,
}

/// One parsed script step.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Step {
    pub(crate) var: Option<String>,
    pub(crate) tool: String,
    pub(crate) args: JVal,
}

/// One journaled script start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodeStart {
    pub(crate) call: String,
    pub(crate) name: Option<String>,
    pub(crate) steps: usize,
}

impl CodeStart {
    pub(crate) fn encode(&self) -> String {
        let name = match &self.name {
            Some(name) => provider::esc(name),
            None => "null".to_string(),
        };
        format!(
            "{{\"call\":{},\"name\":{},\"steps\":{}}}",
            provider::esc(&self.call),
            name,
            self.steps
        )
    }
}

/// One journaled script terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodeTerminal {
    pub(crate) call: String,
    pub(crate) outcome: String,
    pub(crate) steps_executed: usize,
}

impl CodeTerminal {
    pub(crate) fn encode(&self) -> String {
        format!(
            "{{\"call\":{},\"outcome\":{},\"steps_executed\":{}}}",
            provider::esc(&self.call),
            provider::esc(&self.outcome),
            self.steps_executed
        )
    }
}

/// Parses and validates the tool's JSON arguments. Every failure is a
/// named reason the model reads.
pub(crate) fn parse_request(args: &[u8]) -> Result<CodeRequest, String> {
    let value =
        provider::parse_json(args).map_err(|_| "code requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("code requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "script" && key != "name" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let script = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "script")
        .and_then(|(_, value)| value.as_str())
        .ok_or_else(|| "script is required and must be a string".to_string())?;
    if script.trim().is_empty() {
        return Err("script must not be empty".to_string());
    }
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(format!("script exceeds {MAX_SCRIPT_BYTES} bytes"));
    }
    let name = match fields.iter().rev().find(|(key, _)| key == "name") {
        None => None,
        Some((_, value)) => {
            let name = value
                .as_str()
                .ok_or_else(|| "name must be a string".to_string())?;
            if name.is_empty() || name.len() > MAX_NAME_BYTES {
                return Err(format!("name must be 1..={MAX_NAME_BYTES} bytes"));
            }
            if !name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
            {
                return Err("name may contain only letters, digits, '_', '-' and '.'".to_string());
            }
            Some(name.to_string())
        }
    };
    Ok(CodeRequest {
        script: script.to_string(),
        name,
    })
}

/// Parses one script into its ordered steps. Every failure is a named
/// grammar error the caller returns as the tool result.
pub(crate) fn parse_script(script: &str) -> Result<Vec<Step>, String> {
    if script.len() > MAX_SCRIPT_BYTES {
        return Err(format!("script exceeds {MAX_SCRIPT_BYTES} bytes"));
    }
    let mut steps = Vec::new();
    let mut declared: BTreeSet<String> = BTreeSet::new();
    for (line_index, raw) in script.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let step =
            parse_step(line).map_err(|reason| format!("line {}: {reason}", line_index + 1))?;
        check_references(&step.args, &declared)
            .map_err(|reason| format!("line {}: {reason}", line_index + 1))?;
        if let Some(var) = &step.var {
            if !declared.insert(var.clone()) {
                return Err(format!(
                    "line {}: variable {var} is already bound",
                    line_index + 1
                ));
            }
        }
        steps.push(step);
        if steps.len() > MAX_STEPS {
            return Err(format!("script exceeds {MAX_STEPS} steps"));
        }
    }
    if steps.is_empty() {
        return Err("script has no steps".to_string());
    }
    Ok(steps)
}

fn parse_step(line: &str) -> Result<Step, String> {
    let (var, rest) = if let Some(after_let) = line.strip_prefix("let ") {
        let (var_raw, rest) = after_let
            .split_once('=')
            .ok_or_else(|| "expected `let <name> = <tool> <json>`".to_string())?;
        let var = var_raw.trim();
        if !is_var(var) {
            return Err(format!("invalid variable name {var:?}"));
        }
        (Some(var.to_string()), rest.trim_start())
    } else {
        (None, line)
    };
    let split = rest
        .find(char::is_whitespace)
        .ok_or_else(|| "expected `<tool> <json-object>`".to_string())?;
    let tool = &rest[..split];
    let args_text = rest[split..].trim();
    if tool.is_empty()
        || tool.len() > MAX_TOOL_NAME_BYTES
        || !tool
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '/' | '-'))
    {
        return Err(format!("invalid tool name {tool:?}"));
    }
    if let Some(reason) = step_refusal(tool) {
        return Err(reason);
    }
    if args_text.is_empty() {
        return Err(format!("{tool}: missing JSON argument object"));
    }
    if args_text.len() > MAX_STEP_ARGS_BYTES {
        return Err(format!(
            "{tool}: arguments exceed {MAX_STEP_ARGS_BYTES} bytes"
        ));
    }
    let args = provider::parse_json(args_text.as_bytes())
        .map_err(|error| format!("{tool}: arguments are not JSON ({error})"))?;
    if !matches!(args, JVal::Obj(_)) {
        return Err(format!("{tool}: arguments must be a JSON object"));
    }
    Ok(Step {
        var,
        tool: tool.to_string(),
        args,
    })
}

/// Tools that park or route the turn themselves and therefore cannot be
/// steps in a script.
pub(crate) fn step_refusal(tool: &str) -> Option<String> {
    if tool == TOOL
        || tool == crate::ask_question::ASK_QUESTION_TOOL
        || tool == crate::sleep_tool::TOOL
        || tool == crate::catalog_tools::EVE_TOOL_TOOL
    {
        return Some(format!("{tool} cannot be called inside a script"));
    }
    None
}

fn is_var(text: &str) -> bool {
    if text.is_empty() || text.len() > MAX_VAR_BYTES {
        return false;
    }
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

/// Parses a value reference: `$var` or `$var.path.segments`. Anything
/// that is not exactly a reference is a literal string.
fn reference(text: &str) -> Option<(&str, Vec<&str>)> {
    let rest = text.strip_prefix('$')?;
    let mut parts = rest.split('.');
    let head = parts.next()?;
    if !is_var(head) {
        return None;
    }
    let path: Vec<&str> = parts.collect();
    if path.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some((head, path))
}

fn check_references(value: &JVal, declared: &BTreeSet<String>) -> Result<(), String> {
    match value {
        JVal::Str(text) => {
            if let Some((root, _)) = reference(text) {
                if !declared.contains(root) {
                    return Err(format!("references unknown variable ${root}"));
                }
            }
            Ok(())
        }
        JVal::Arr(items) => {
            for item in items {
                check_references(item, declared)?;
            }
            Ok(())
        }
        JVal::Obj(pairs) => {
            for (_, item) in pairs {
                check_references(item, declared)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Resolves every `$var[.path]` string value against the bound variables.
pub(crate) fn resolve_args(args: &JVal, vars: &BTreeMap<String, JVal>) -> Result<JVal, String> {
    match args {
        JVal::Str(text) => match reference(text) {
            Some((root, path)) => {
                let mut current = vars
                    .get(root)
                    .ok_or_else(|| format!("undefined variable ${root}"))?;
                for key in path {
                    current = current
                        .get(key)
                        .or_else(|| key.parse::<usize>().ok().and_then(|i| current.nth(i)))
                        .ok_or_else(|| format!("variable ${root} has no value at {key:?}"))?;
                }
                Ok(current.clone())
            }
            None => Ok(JVal::Str(text.clone())),
        },
        JVal::Arr(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(resolve_args(item, vars)?);
            }
            Ok(JVal::Arr(out))
        }
        JVal::Obj(pairs) => {
            let mut out = Vec::with_capacity(pairs.len());
            for (key, item) in pairs {
                out.push((key.clone(), resolve_args(item, vars)?));
            }
            Ok(JVal::Obj(out))
        }
        other => Ok(other.clone()),
    }
}

/// Encodes a JSON value back into its wire text.
pub(crate) fn encode_json(value: &JVal) -> String {
    match value {
        JVal::Null => "null".to_string(),
        JVal::Bool(true) => "true".to_string(),
        JVal::Bool(false) => "false".to_string(),
        JVal::Int(number) => number.to_string(),
        JVal::Float(number) => {
            if number.is_finite() {
                number.to_string()
            } else {
                "null".to_string()
            }
        }
        JVal::Str(text) => provider::esc(text),
        JVal::Arr(items) => {
            let mut out = String::from("[");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&encode_json(item));
            }
            out.push(']');
            out
        }
        JVal::Obj(pairs) => {
            let mut out = String::from("{");
            for (index, (key, item)) in pairs.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&provider::esc(key));
                out.push(':');
                out.push_str(&encode_json(item));
            }
            out.push('}');
            out
        }
    }
}

/// The JSON value one step output binds: parsed JSON when the output
/// parses whole, otherwise the output text as a string.
pub(crate) fn bind_output(output: &str) -> JVal {
    provider::parse_json(output.as_bytes()).unwrap_or_else(|_| JVal::Str(output.to_string()))
}

/// The durable call id for one step (`<outer>-s<N>`, bounded to the
/// 128-byte identifier limit).
pub(crate) fn step_call_id(call: &str, step: usize) -> String {
    let suffix = format!("-s{step}");
    let max_prefix = corelib::MAX_ID_LEN.saturating_sub(suffix.len());
    let mut prefix = call.to_string();
    if prefix.len() > max_prefix {
        let mut end = max_prefix;
        while end > 0 && !prefix.is_char_boundary(end) {
            end -= 1;
        }
        prefix.truncate(end);
    }
    format!("{prefix}{suffix}")
}

fn name_field(name: Option<&str>) -> String {
    match name {
        Some(name) => format!("\"name\":{},", provider::esc(name)),
        None => String::new(),
    }
}

fn vars_field(vars: &BTreeMap<String, JVal>) -> String {
    let mut out = String::from("{");
    for (index, (key, value)) in vars.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&provider::esc(key));
        out.push(':');
        out.push_str(&encode_json(value));
    }
    out.push('}');
    out
}

fn bound_result(result: String, steps: usize) -> String {
    if result.len() > MAX_RESULT_BYTES {
        format!(
            "{{\"status\":\"output_bound\",\"steps\":{steps},\"reason\":\"script result exceeds {MAX_RESULT_BYTES} bytes\"}}"
        )
    } else {
        result
    }
}

/// `{"status":"error","reason":"..."}` for a grammar or request error.
pub(crate) fn error_result(reason: &str) -> String {
    bound_result(
        format!(
            "{{\"status\":\"error\",\"reason\":{}}}",
            provider::esc(reason)
        ),
        0,
    )
}

/// `{"status":"ok",...}` for a script that finished every step.
pub(crate) fn ok_result(name: Option<&str>, steps: usize, vars: &BTreeMap<String, JVal>) -> String {
    bound_result(
        format!(
            "{{\"status\":\"ok\",{}\"steps\":{steps},\"vars\":{}}}",
            name_field(name),
            vars_field(vars)
        ),
        steps,
    )
}

/// `{"status":"step_failed",...}` for a step that failed.
pub(crate) fn step_failed_result(
    name: Option<&str>,
    step: usize,
    tool: &str,
    reason: &str,
    steps: usize,
    vars: &BTreeMap<String, JVal>,
) -> String {
    bound_result(
        format!(
            "{{\"status\":\"step_failed\",{}\"step\":{step},\"tool\":{},\"reason\":{},\"steps\":{steps},\"vars\":{}}}",
            name_field(name),
            provider::esc(tool),
            provider::esc(reason),
            vars_field(vars)
        ),
        steps,
    )
}

/// `{"status":"denied",...}` for a step the gate or a person denied.
pub(crate) fn denied_result(
    name: Option<&str>,
    step: usize,
    tool: &str,
    reason: &str,
    steps: usize,
    vars: &BTreeMap<String, JVal>,
) -> String {
    bound_result(
        format!(
            "{{\"status\":\"denied\",{}\"step\":{step},\"tool\":{},\"reason\":{},\"steps\":{steps},\"vars\":{}}}",
            name_field(name),
            provider::esc(tool),
            provider::esc(reason),
            vars_field(vars)
        ),
        steps,
    )
}

/// `{"status":"time_bound",...}` when the script ran past its budget.
pub(crate) fn time_bound_result(
    name: Option<&str>,
    step: usize,
    steps: usize,
    vars: &BTreeMap<String, JVal>,
) -> String {
    let reason = format!("script exceeded {MAX_SCRIPT_SECONDS}s before step {step}");
    bound_result(
        format!(
            "{{\"status\":\"time_bound\",{}\"step\":{step},\"reason\":{},\"steps\":{steps},\"vars\":{}}}",
            name_field(name),
            provider::esc(&reason),
            vars_field(vars)
        ),
        steps,
    )
}

/// `{"status":"unavailable"}` when no result was staged.
pub(crate) fn unavailable_result() -> String {
    "{\"status\":\"unavailable\"}".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_parses_and_bounds() {
        let parsed =
            parse_request(br#"{"script":"tool/shell {\"command\":\"true\"}","name":"demo-1"}"#)
                .expect("parses");
        assert_eq!(parsed.name.as_deref(), Some("demo-1"));
        for (args, needle) in [
            (b"[]".as_slice(), "JSON object"),
            (br#"{"name":"x"}"#.as_slice(), "script is required"),
            (br#"{"script":"  "}"#.as_slice(), "must not be empty"),
            (br#"{"script":"x","extra":1}"#.as_slice(), "unknown field"),
            (
                br#"{"script":"x","name":"bad name"}"#.as_slice(),
                "name may contain",
            ),
        ] {
            let error = parse_request(args).expect_err("refused");
            assert!(error.contains(needle), "{error} did not name {needle}");
        }
        let huge = format!("{{\"script\":\"{}\"}}", "x".repeat(MAX_SCRIPT_BYTES + 1));
        assert!(parse_request(huge.as_bytes())
            .expect_err("oversize script")
            .contains("exceeds"));
    }

    #[test]
    fn grammar_parses_two_steps_and_references() {
        let script = "\
# comment
let first = tool/shell {\"command\":\"printf hello\"}
tool/shell {\"command\":\"$first\"}
let second = tool/search {\"query\":\"$first.path\",\"n\":[1,2]}
";
        let steps = parse_script(script).expect("parses");
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].var.as_deref(), Some("first"));
        assert_eq!(steps[0].tool, "tool/shell");
        assert_eq!(steps[1].var, None);
        assert!(matches!(&steps[2].args, JVal::Obj(pairs) if pairs.len() == 2));
        for (script, needle) in [
            (
                "tool/shell {\"command\":\"x\"}\ntool/shell {\"command\":\"$missing\"}",
                "unknown variable",
            ),
            (
                "let a = tool/shell {}\nlet a = tool/shell {}",
                "already bound",
            ),
            ("tool/shell", "expected"),
            ("tool/shell []", "JSON object"),
            ("tool/code {}", "cannot be called inside a script"),
            (
                "tool/sleep {\"seconds\":1}",
                "cannot be called inside a script",
            ),
            ("# only a comment", "no steps"),
            ("let 1x = tool/shell {}", "invalid variable"),
            ("not/tool! {}", "invalid tool"),
        ] {
            let error = parse_script(script).expect_err("refused");
            assert!(error.contains(needle), "{error:?} did not name {needle:?}");
        }
        let many: String = (0..=MAX_STEPS)
            .map(|index| format!("let v{index} = tool/search {{\"query\":\"x\"}}\n"))
            .collect();
        assert!(parse_script(&many)
            .expect_err("too many steps")
            .contains("exceeds 16 steps"));
        let long = format!(
            "tool/search {{\"query\":\"{}\"}}",
            "x".repeat(MAX_STEP_ARGS_BYTES)
        );
        assert!(parse_script(&long)
            .expect_err("long args")
            .contains("arguments exceed"));
    }

    #[test]
    fn references_resolve_whole_values_and_paths() {
        let mut vars = BTreeMap::new();
        vars.insert(
            "r".to_string(),
            provider::parse_json(br#"{"stdout":"hello","items":[10,20]}"#).expect("json"),
        );
        let args = provider::parse_json(
            br#"{"command":"$r.stdout","all":"$r.items.1","literal":"prefix $r","keep":"$"}"#,
        )
        .expect("json");
        let resolved = resolve_args(&args, &vars).expect("resolves");
        assert_eq!(
            resolve_args(&resolved, &vars).expect("literal stays"),
            resolved
        );
        assert_eq!(
            resolved.get("command").and_then(JVal::as_str),
            Some("hello")
        );
        assert_eq!(resolved.get("all").and_then(JVal::as_u64), Some(20));
        assert_eq!(
            resolved.get("literal").and_then(JVal::as_str),
            Some("prefix $r")
        );
        assert_eq!(resolved.get("keep").and_then(JVal::as_str), Some("$"));
        let missing = provider::parse_json(br#"{"command":"$r.nope"}"#).expect("json");
        assert!(resolve_args(&missing, &vars)
            .expect_err("missing path")
            .contains("no value at"));
        assert_eq!(bind_output("{\"a\":1}").get("a"), Some(&JVal::Int(1)));
        assert_eq!(
            bind_output("plain text"),
            JVal::Str("plain text".to_string())
        );
        assert_eq!(
            encode_json(&resolve_args(&args, &vars).expect("resolves")),
            "{\"command\":\"hello\",\"all\":20,\"literal\":\"prefix $r\",\"keep\":\"$\"}"
        );
    }

    #[test]
    fn results_are_named_shapes_and_bounded() {
        let mut vars = BTreeMap::new();
        vars.insert("r".to_string(), JVal::Str("ok".to_string()));
        assert_eq!(
            ok_result(Some("demo"), 2, &vars),
            "{\"status\":\"ok\",\"name\":\"demo\",\"steps\":2,\"vars\":{\"r\":\"ok\"}}"
        );
        assert!(error_result("bad line").contains("\"status\":\"error\""));
        assert!(step_failed_result(None, 2, "tool/shell", "boom", 1, &vars)
            .contains("\"status\":\"step_failed\""));
        assert!(
            denied_result(None, 1, "tool/shell", "no", 0, &vars).contains("\"status\":\"denied\"")
        );
        assert!(time_bound_result(None, 1, 0, &vars).contains("\"status\":\"time_bound\""));
        let big = format!(
            "{{\"status\":\"ok\",\"steps\":0,\"vars\":{{\"x\":\"{}\"}}}}",
            "y".repeat(MAX_RESULT_BYTES)
        );
        assert!(bound_result(big, 0).contains("\"status\":\"output_bound\""));
        let name = "a".repeat(100);
        let id = step_call_id(&name, 12);
        assert!(id.len() <= corelib::MAX_ID_LEN);
        assert!(id.ends_with("-s12"));
        assert_eq!(
            CodeStart {
                call: "c".to_string(),
                name: None,
                steps: 2
            }
            .encode(),
            "{\"call\":\"c\",\"name\":null,\"steps\":2}"
        );
        assert_eq!(
            CodeTerminal {
                call: "c".to_string(),
                outcome: "ok".to_string(),
                steps_executed: 2
            }
            .encode(),
            "{\"call\":\"c\",\"outcome\":\"ok\",\"steps_executed\":2}"
        );
    }
}
