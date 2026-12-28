//! Static host-side ABI-v0 descriptor parsing for local plugin
//! manifests. This module is deliberately independent of any child
//! process: a manifest is inert data until the existing registry,
//! catalog, approval, and supervisor paths accept it.

use super::InstallError;
use corelib::ids::PluginId;
use pluginapi::approval::{ParamField, ParamKind, ParamSchema, ToolDescriptor};
use pluginapi::registry::{Contribution, ContributionKind, HookClass};
use provider::JVal;
use std::collections::BTreeSet;

const MAX_ABI_ITEMS: usize = 256;
const MAX_ABI_TEXT: usize = 1024;
const MAX_PARAM_FIELDS: usize = 32;

fn bad(name: &str, reason: impl Into<String>) -> InstallError {
    InstallError::Manifest {
        name: name.to_string(),
        reason: reason.into(),
    }
}

fn required<'a>(name: &str, object: &'a JVal, key: &str) -> Result<&'a JVal, InstallError> {
    object
        .get(key)
        .ok_or_else(|| bad(name, format!("abi missing {key:?}")))
}

fn string<'a>(name: &str, object: &'a JVal, key: &str) -> Result<&'a str, InstallError> {
    required(name, object, key)?
        .as_str()
        .ok_or_else(|| bad(name, format!("abi.{key} must be a string")))
}

fn strings(name: &str, object: &JVal, key: &str) -> Result<Vec<String>, InstallError> {
    let JVal::Arr(items) = required(name, object, key)? else {
        return Err(bad(name, format!("abi.{key} must be an array")));
    };
    if items.len() > MAX_ABI_ITEMS {
        return Err(bad(name, format!("abi.{key} has too many entries")));
    }
    items
        .iter()
        .map(|item| {
            let value = item
                .as_str()
                .ok_or_else(|| bad(name, format!("abi.{key} entries must be strings")))?;
            if value.is_empty() || value.len() > MAX_ABI_TEXT {
                return Err(bad(name, format!("abi.{key} entry has invalid length")));
            }
            if value
                .bytes()
                .any(|byte| byte == 0 || byte.is_ascii_control())
            {
                return Err(bad(
                    name,
                    format!("abi.{key} entry contains a control byte"),
                ));
            }
            Ok(value.to_string())
        })
        .collect()
}

fn contribution_kind(name: &str, value: &str) -> Result<ContributionKind, InstallError> {
    match value {
        "tool" => Ok(ContributionKind::Tool),
        "provider" => Ok(ContributionKind::Provider),
        "hook" => Ok(ContributionKind::Hook(HookClass::Advisory)),
        "hook:permission" => Ok(ContributionKind::Hook(HookClass::Permission)),
        "hook:observer" => Ok(ContributionKind::Hook(HookClass::Observer)),
        _ => Err(bad(
            name,
            format!("unknown ABI contribution kind {value:?}"),
        )),
    }
}

fn param_kind(name: &str, value: &str) -> Result<ParamKind, InstallError> {
    match value {
        "string" => Ok(ParamKind::String),
        "integer" => Ok(ParamKind::Integer),
        "number" => Ok(ParamKind::Number),
        "boolean" => Ok(ParamKind::Boolean),
        "json" => Ok(ParamKind::Json),
        _ => Err(bad(name, format!("unknown parameter kind {value:?}"))),
    }
}

fn fields(name: &str, value: Option<&JVal>, key: &str) -> Result<Vec<ParamField>, InstallError> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let JVal::Arr(items) = value else {
        return Err(bad(name, format!("abi.{key} must be an array")));
    };
    if items.len() > MAX_PARAM_FIELDS {
        return Err(bad(name, format!("abi.{key} has too many fields")));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let field_name = string(name, item, "name")?.to_string();
        if field_name.is_empty() || field_name.len() > 128 {
            return Err(bad(name, "ABI parameter name is too long"));
        }
        PluginId::new(&field_name).map_err(|error| {
            bad(
                name,
                format!("ABI parameter name {field_name:?} is invalid: {error}"),
            )
        })?;
        if !seen.insert(field_name.clone()) {
            return Err(bad(name, format!("duplicate ABI parameter {field_name:?}")));
        }
        out.push(ParamField {
            name: field_name,
            kind: param_kind(name, string(name, item, "kind")?)?,
        });
    }
    Ok(out)
}

fn descriptor(name: &str, value: &JVal) -> Result<ToolDescriptor, InstallError> {
    let params_value = required(name, value, "params")?;
    let required_params = fields(name, params_value.get("required"), "required")?;
    let optional_params = fields(name, params_value.get("optional"), "optional")?;
    if required_params.len() + optional_params.len() > MAX_PARAM_FIELDS {
        return Err(bad(
            name,
            "ABI descriptor has more than 32 parameter fields",
        ));
    }
    let mut all_names = BTreeSet::new();
    for field in required_params.iter().chain(optional_params.iter()) {
        if !all_names.insert(field.name.clone()) {
            return Err(bad(
                name,
                format!("duplicate ABI parameter {:?}", field.name),
            ));
        }
    }
    let tool_name = string(name, value, "name")?.to_string();
    if tool_name.is_empty() || tool_name.len() > 128 {
        return Err(bad(name, "ABI tool name has invalid length"));
    }
    PluginId::new(&tool_name).map_err(|error| {
        bad(
            name,
            format!("ABI tool name {tool_name:?} is invalid: {error}"),
        )
    })?;
    let description = string(name, value, "description")?.to_string();
    if description.is_empty() || description.len() > MAX_ABI_TEXT {
        return Err(bad(name, "ABI tool description must be 1-1024 bytes"));
    }
    let shaping = shaping(name, &tool_name, value)?;
    Ok(ToolDescriptor {
        name: tool_name,
        description,
        params: ParamSchema {
            required: required_params,
            optional: optional_params,
        },
        shaping,
    })
}

/// Optional tool result shaping fields on one `abi.tools[]` entry:
/// `toModelOutput`, `offloadContent`, `endsTurn`, `deferred`. Absent
/// means default (existing behavior); the installed manifest re-emits
/// them only when non-default, so an unshaped manifest round-trips
/// byte-identically.
fn shaping(
    name: &str,
    tool: &str,
    value: &JVal,
) -> Result<pluginapi::approval::ToolShaping, InstallError> {
    use pluginapi::approval::{ModelOutputShape, OffloadContent, OffloadFallback, ToolShaping};
    let model_output = match value.get("toModelOutput") {
        None => ModelOutputShape::Full,
        Some(JVal::Arr(items)) => {
            let mut fields = Vec::with_capacity(items.len());
            for item in items {
                let field = item
                    .as_str()
                    .ok_or_else(|| bad(name, "abi.tools toModelOutput entries must be strings"))?
                    .to_string();
                fields.push(field);
            }
            ModelOutputShape::JsonFields(fields)
        }
        Some(other) => {
            return Err(bad(
                name,
                format!("abi.tools toModelOutput must be an array of field names, got {other:?}"),
            ))
        }
    };
    let offload = match value.get("offloadContent") {
        None => None,
        Some(JVal::Obj(pairs)) => {
            let max_bytes = match pairs.iter().find(|(key, _)| key == "maxBytes") {
                None => pluginapi::approval::DEFAULT_OFFLOAD_MAX_BYTES,
                Some((_, JVal::Int(n))) if *n > 0 => *n as usize,
                Some((_, other)) => {
                    return Err(bad(
                        name,
                        format!("abi.tools offloadContent maxBytes must be a positive integer, got {other:?}"),
                    ))
                }
            };
            let fallback = match pairs.iter().find(|(key, _)| key == "fallback") {
                None => OffloadFallback::Inline,
                Some((_, JVal::Str(word))) => match word.as_str() {
                    "inline" => OffloadFallback::Inline,
                    "summary" => OffloadFallback::Summary,
                    other => {
                        return Err(bad(
                            name,
                            format!("abi.tools offloadContent fallback must be inline or summary, got {other:?}"),
                        ))
                    }
                },
                Some((_, other)) => {
                    return Err(bad(
                        name,
                        format!("abi.tools offloadContent fallback must be a string, got {other:?}"),
                    ))
                }
            };
            Some(OffloadContent {
                max_bytes,
                fallback,
            })
        }
        Some(other) => {
            return Err(bad(
                name,
                format!("abi.tools offloadContent must be an object, got {other:?}"),
            ))
        }
    };
    let ends_turn = match value.get("endsTurn") {
        None => false,
        Some(JVal::Bool(flag)) => *flag,
        Some(other) => {
            return Err(bad(
                name,
                format!("abi.tools endsTurn must be a boolean, got {other:?}"),
            ))
        }
    };
    let deferred = match value.get("deferred") {
        None => false,
        Some(JVal::Bool(flag)) => *flag,
        Some(other) => {
            return Err(bad(
                name,
                format!("abi.tools deferred must be a boolean, got {other:?}"),
            ))
        }
    };
    let shaping = ToolShaping {
        model_output,
        offload,
        ends_turn,
        deferred,
    };
    pluginapi::approval::validate_shaping(&shaping)
        .map_err(|reason| bad(name, format!("ABI tool {tool:?} shaping invalid: {reason}")))?;
    Ok(shaping)
}

/// Parse the optional static `abi` object carried by a plugin manifest.
///
/// The shape is intentionally small and strict:
///
/// ```json
/// "abi": {
///   "protocol": "v0",
///   "contributions": [{"kind":"tool", "name":"example/read"},
///     {"kind":"provider", "name":"example-ai", "models":["m1", "m2"]}],
///   "tools": [{"name":"example/read", "description":"...", "params": {
///     "required":[{"name":"path", "kind":"string"}], "optional":[]}}],
///   "args": []
/// }
/// ```
///
/// Every tool contribution must have exactly one descriptor, and no
/// descriptor may claim a non-tool contribution. This is checked here
/// before the manifest can be enabled, without starting its entrypoint.
pub fn parse(name: &str, value: &JVal) -> Result<super::AbiDescriptor, InstallError> {
    let protocol = string(name, value, "protocol")?;
    if protocol != "v0" {
        return Err(bad(name, format!("unsupported ABI protocol {protocol:?}")));
    }
    let JVal::Arr(contribution_values) = required(name, value, "contributions")? else {
        return Err(bad(name, "abi.contributions must be an array"));
    };
    if contribution_values.is_empty() || contribution_values.len() > MAX_ABI_ITEMS {
        return Err(bad(name, "abi.contributions length is out of range"));
    }
    let mut contributions = Vec::with_capacity(contribution_values.len());
    let mut contribution_names = BTreeSet::new();
    for item in contribution_values {
        let kind = contribution_kind(name, string(name, item, "kind")?)?;
        let contribution_name = string(name, item, "name")?.to_string();
        if contribution_name.is_empty() || contribution_name.len() > 128 {
            return Err(bad(name, "ABI contribution name has invalid length"));
        }
        PluginId::new(&contribution_name).map_err(|error| {
            bad(
                name,
                format!("ABI contribution name {contribution_name:?} is invalid: {error}"),
            )
        })?;
        if !contribution_names.insert(contribution_name.clone()) {
            return Err(bad(
                name,
                format!("duplicate ABI contribution {contribution_name:?}"),
            ));
        }
        // A provider contribution may declare its static model
        // catalog: the ids the plugin answers for. Absent means
        // undeclared — the model id stays operator-typed — while a
        // present-but-empty or duplicate-carrying list is an author
        // error, loud now rather than a confusing picker later.
        let models = match item.get("models") {
            None => Vec::new(),
            Some(JVal::Arr(entries)) => {
                if kind != ContributionKind::Provider {
                    return Err(bad(name, "abi.models is only for provider contributions"));
                }
                if entries.is_empty() || entries.len() > MAX_ABI_ITEMS {
                    return Err(bad(name, "abi.models length is out of range"));
                }
                let mut models = Vec::with_capacity(entries.len());
                let mut seen = BTreeSet::new();
                for entry in entries {
                    let id = entry
                        .as_str()
                        .ok_or_else(|| bad(name, "abi.models entries must be strings"))?;
                    if id.is_empty() || id.len() > 256 {
                        return Err(bad(name, "abi.models entry has invalid length"));
                    }
                    if id.bytes().any(|byte| byte == 0 || byte.is_ascii_control()) {
                        return Err(bad(name, "abi.models entry contains a control byte"));
                    }
                    if !seen.insert(id.to_string()) {
                        return Err(bad(name, format!("duplicate abi.models entry {id:?}")));
                    }
                    models.push(id.to_string());
                }
                models
            }
            Some(_) => return Err(bad(name, "abi.models must be an array")),
        };
        contributions.push(Contribution {
            kind,
            name: contribution_name,
            models,
        });
    }

    let JVal::Arr(tool_values) = required(name, value, "tools")? else {
        return Err(bad(name, "abi.tools must be an array"));
    };
    if tool_values.len() > MAX_ABI_ITEMS {
        return Err(bad(name, "abi.tools has too many entries"));
    }
    let mut tools = Vec::with_capacity(tool_values.len());
    let mut tool_names = BTreeSet::new();
    for item in tool_values {
        let tool = descriptor(name, item)?;
        if !tool_names.insert(tool.name.clone()) {
            return Err(bad(name, format!("duplicate ABI tool {:?}", tool.name)));
        }
        tools.push(tool);
    }
    let tool_contributions: BTreeSet<&str> = contributions
        .iter()
        .filter(|contribution| contribution.kind == ContributionKind::Tool)
        .map(|contribution| contribution.name.as_str())
        .collect();
    let descriptor_names: BTreeSet<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    if tool_contributions != descriptor_names {
        return Err(bad(
            name,
            "ABI tool contributions and descriptors must match exactly",
        ));
    }
    let args = strings(name, value, "args")?;
    if args
        .iter()
        .any(|arg| arg.starts_with('<') && arg.ends_with('>'))
    {
        return Err(bad(
            name,
            "ABI args must be literal values, not host placeholders",
        ));
    }
    Ok(super::AbiDescriptor {
        protocol: protocol.to_string(),
        contributions,
        tools,
        args,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abi(contributions: &str) -> JVal {
        let body = format!(
            r#"{{"protocol":"v0","contributions":[{contributions}],"tools":[],"args":[]}}"#
        );
        provider::parse_json(body.as_bytes()).expect("fixture parses")
    }

    #[test]
    fn provider_models_parse_from_the_manifest() {
        let descriptor = parse(
            "fixture",
            &abi(r#"{"kind":"provider","name":"fixture-ai","models":["m1","m2"]}"#),
        )
        .expect("models parse");
        assert_eq!(descriptor.contributions.len(), 1);
        let contribution = &descriptor.contributions[0];
        assert_eq!(contribution.kind, ContributionKind::Provider);
        assert_eq!(contribution.models, vec!["m1", "m2"]);
    }

    #[test]
    fn absent_models_leave_an_empty_catalog() {
        let descriptor = parse(
            "fixture",
            &abi(r#"{"kind":"provider","name":"fixture-ai"}"#),
        )
        .expect("absent models parse");
        assert!(
            descriptor.contributions[0].models.is_empty(),
            "undeclared means operator-typed, never an error"
        );
    }

    #[test]
    fn models_on_a_tool_contribution_fail_loudly() {
        let error = parse(
            "fixture",
            &abi(r#"{"kind":"tool","name":"fixture/read","models":["m1"]}"#),
        )
        .expect_err("models on a tool must fail");
        assert!(
            error.to_string().contains("only for provider"),
            "the refusal names the rule: {error}"
        );
    }

    #[test]
    fn models_reject_malformed_lists() {
        for (case, models) in [
            ("empty", "[]"),
            ("duplicates", r#"["m1","m1"]"#),
            ("non-array", r#""m1""#),
            ("non-string", "[42]"),
        ] {
            let contribution =
                format!(r#"{{"kind":"provider","name":"fixture-ai","models":{models}}}"#);
            parse("fixture", &abi(&contribution)).expect_err(&format!("{case} models must fail"));
        }
    }

    #[test]
    fn models_reject_bad_ids() {
        let long = "m".repeat(257);
        for (case, id) in [
            ("empty", String::new()),
            ("overlong", long),
            // A JSON unicode escape for BEL: the parser sees the
            // control byte, not the six characters.
            ("control-byte", "m\\u00071".to_string()),
        ] {
            let contribution = if case == "control-byte" {
                format!(r#"{{"kind":"provider","name":"fixture-ai","models":["{id}"]}}"#)
            } else {
                format!(r#"{{"kind":"provider","name":"fixture-ai","models":[{id:?}]}}"#)
            };
            parse("fixture", &abi(&contribution)).expect_err(&format!("{case} model id must fail"));
        }
    }
}
