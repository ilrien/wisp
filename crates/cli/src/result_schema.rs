//! Bounded JSON Schema subset for caller-supplied `exec --output-schema`.
//!
//! The subset is deliberately small, dependency-free, and checked at
//! load time: a keyword the validator does not understand refuses the
//! schema (exit 2) instead of silently validating less than the caller
//! asked for. Annotations (`$schema`, `$id`, `title`, `description`,
//! `default`, `examples`, `$comment`) are accepted and ignored.

use provider::JVal;
use std::io::Read as _;
use std::path::Path;

const MAX_SCHEMA_BYTES: u64 = 1024 * 1024;
const MAX_ERRORS: usize = 16;

/// A schema loaded and structurally checked before any session work.
#[derive(Debug, Clone)]
pub(crate) struct ResultSchema {
    root: JVal,
}

impl ResultSchema {
    /// Reads and validates one schema file. Unreadable, oversized,
    /// malformed, or unsupported schemas refuse before a session root
    /// is created or a provider is called.
    pub(crate) fn load(path: &Path) -> Result<Self, String> {
        let file = std::fs::File::open(path)
            .map_err(|error| format!("output schema {}: {error}", path.display()))?;
        let mut bytes = Vec::new();
        file.take(MAX_SCHEMA_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("output schema {}: {error}", path.display()))?;
        if bytes.len() as u64 > MAX_SCHEMA_BYTES {
            return Err(format!(
                "output schema {} exceeds {} bytes",
                path.display(),
                MAX_SCHEMA_BYTES
            ));
        }
        let root = provider::parse_json_floats(&bytes)
            .map_err(|error| format!("output schema {}: invalid JSON: {error}", path.display()))?;
        check_schema(&root, "$")
            .map_err(|error| format!("output schema {}: {error}", path.display()))?;
        Ok(Self { root })
    }

    /// Validates one JSON value, returning bounded field-path errors.
    pub(crate) fn validate(&self, value: &JVal) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();
        validate(&self.root, value, "$", &mut errors);
        if errors.len() > MAX_ERRORS {
            errors.truncate(MAX_ERRORS);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn is_annotation(key: &str) -> bool {
    matches!(
        key,
        "$schema" | "$id" | "title" | "description" | "default" | "examples" | "$comment"
    )
}

fn check_schema(schema: &JVal, path: &str) -> Result<(), String> {
    match schema {
        JVal::Bool(_) => Ok(()),
        JVal::Obj(fields) => {
            for (key, value) in fields {
                if is_annotation(key) {
                    continue;
                }
                match key.as_str() {
                    "type" => check_type(value, path)?,
                    "enum" => match value {
                        JVal::Arr(items) if !items.is_empty() => {}
                        _ => return Err(format!("{path}/enum must be a non-empty array")),
                    },
                    "const" => {}
                    "required" => match value {
                        JVal::Arr(items)
                            if items.iter().all(|item| matches!(item, JVal::Str(_))) => {}
                        _ => return Err(format!("{path}/required must be an array of strings")),
                    },
                    "properties" => match value {
                        JVal::Obj(properties) => {
                            for (name, property) in properties {
                                check_schema(property, &format!("{path}/properties/{name}"))?;
                            }
                        }
                        _ => return Err(format!("{path}/properties must be an object")),
                    },
                    "additionalProperties" | "items" | "not" => {
                        check_schema(value, &format!("{path}/{key}"))?;
                    }
                    "allOf" | "anyOf" | "oneOf" => match value {
                        JVal::Arr(items) if !items.is_empty() => {
                            for (index, item) in items.iter().enumerate() {
                                check_schema(item, &format!("{path}/{key}/{index}"))?;
                            }
                        }
                        _ => {
                            return Err(format!(
                                "{path}/{key} must be a non-empty array of schemas"
                            ));
                        }
                    },
                    "minItems" | "maxItems" | "minProperties" | "maxProperties" | "minLength"
                    | "maxLength" => match value {
                        JVal::Int(number) if *number >= 0 => {}
                        _ => {
                            return Err(format!("{path}/{key} must be a non-negative integer"));
                        }
                    },
                    "minimum" | "maximum" => match value {
                        JVal::Int(_) | JVal::Float(_) => {}
                        _ => return Err(format!("{path}/{key} must be a number")),
                    },
                    other => {
                        return Err(format!("{path}: unsupported schema keyword {other:?}"));
                    }
                }
            }
            Ok(())
        }
        _ => Err(format!("{path}: a schema must be an object or boolean")),
    }
}

fn check_type(value: &JVal, path: &str) -> Result<(), String> {
    let valid = |name: &str| {
        matches!(
            name,
            "object" | "array" | "string" | "number" | "integer" | "boolean" | "null"
        )
    };
    match value {
        JVal::Str(name) if valid(name) => Ok(()),
        JVal::Arr(names)
            if !names.is_empty() && names.iter().all(|name| name.as_str().is_some_and(valid)) =>
        {
            Ok(())
        }
        _ => Err(format!("{path}/type must name a JSON type or types")),
    }
}

fn type_matches(expected: &str, value: &JVal) -> bool {
    match expected {
        "object" => matches!(value, JVal::Obj(_)),
        "array" => matches!(value, JVal::Arr(_)),
        "string" => matches!(value, JVal::Str(_)),
        "boolean" => matches!(value, JVal::Bool(_)),
        "null" => matches!(value, JVal::Null),
        "number" => matches!(value, JVal::Int(_) | JVal::Float(_)),
        "integer" => match value {
            JVal::Int(_) => true,
            JVal::Float(number) => number.fract() == 0.0,
            _ => false,
        },
        _ => false,
    }
}

fn value_type_name(value: &JVal) -> &'static str {
    match value {
        JVal::Null => "null",
        JVal::Bool(_) => "boolean",
        JVal::Int(_) => "integer",
        JVal::Float(_) => "number",
        JVal::Str(_) => "string",
        JVal::Arr(_) => "array",
        JVal::Obj(_) => "object",
    }
}

fn numbers_equal(left: &JVal, right: &JVal) -> bool {
    match (left, right) {
        (JVal::Int(a), JVal::Int(b)) => a == b,
        (JVal::Float(a), JVal::Float(b)) => a == b,
        (JVal::Int(a), JVal::Float(b)) | (JVal::Float(b), JVal::Int(a)) => (*a as f64) == *b,
        _ => false,
    }
}

fn json_equal(left: &JVal, right: &JVal) -> bool {
    match (left, right) {
        (JVal::Arr(a), JVal::Arr(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| json_equal(x, y))
        }
        (JVal::Obj(a), JVal::Obj(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, value)| {
                    b.iter()
                        .any(|(other, other_value)| key == other && json_equal(value, other_value))
                })
        }
        (JVal::Int(_) | JVal::Float(_), JVal::Int(_) | JVal::Float(_)) => {
            numbers_equal(left, right)
        }
        _ => left == right,
    }
}

fn number_value(value: &JVal) -> Option<f64> {
    match value {
        JVal::Int(number) => Some(*number as f64),
        JVal::Float(number) if number.is_finite() => Some(*number),
        _ => None,
    }
}

fn validate(schema: &JVal, value: &JVal, path: &str, errors: &mut Vec<String>) {
    if errors.len() >= MAX_ERRORS {
        return;
    }
    match schema {
        JVal::Bool(true) => {}
        JVal::Bool(false) => errors.push(format!("{path}: no value is allowed here")),
        JVal::Obj(_) => {
            if let Some(types) = schema.get("type") {
                let expected: Vec<&str> = match types {
                    JVal::Str(name) => vec![name.as_str()],
                    JVal::Arr(names) => names.iter().filter_map(JVal::as_str).collect(),
                    _ => Vec::new(),
                };
                if !expected
                    .iter()
                    .any(|expected| type_matches(expected, value))
                {
                    errors.push(format!(
                        "{path}: expected {}, got {}",
                        expected.join(" or "),
                        value_type_name(value)
                    ));
                    return;
                }
            }
            if let Some(JVal::Arr(allowed)) = schema.get("enum") {
                if !allowed.iter().any(|allowed| json_equal(allowed, value)) {
                    errors.push(format!("{path}: value is not one of the allowed values"));
                }
            }
            if let Some(expected) = schema.get("const") {
                if !json_equal(expected, value) {
                    errors.push(format!("{path}: value does not match the required const"));
                }
            }
            if let Some(JVal::Arr(schemas)) = schema.get("allOf") {
                for subschema in schemas {
                    validate(subschema, value, path, errors);
                }
            }
            if let Some(JVal::Arr(schemas)) = schema.get("anyOf") {
                let matched = schemas.iter().any(|subschema| {
                    let mut probe = Vec::new();
                    validate(subschema, value, path, &mut probe);
                    probe.is_empty()
                });
                if !matched {
                    errors.push(format!("{path}: value matches none of the anyOf schemas"));
                }
            }
            if let Some(JVal::Arr(schemas)) = schema.get("oneOf") {
                let matched = schemas
                    .iter()
                    .filter(|subschema| {
                        let mut probe = Vec::new();
                        validate(subschema, value, path, &mut probe);
                        probe.is_empty()
                    })
                    .count();
                if matched != 1 {
                    errors.push(format!(
                        "{path}: value must match exactly one oneOf schema (matched {matched})"
                    ));
                }
            }
            if let Some(not) = schema.get("not") {
                let mut probe = Vec::new();
                validate(not, value, path, &mut probe);
                if probe.is_empty() {
                    errors.push(format!("{path}: value must not match the forbidden schema"));
                }
            }
            match value {
                JVal::Obj(pairs) => {
                    let properties = match schema.get("properties") {
                        Some(JVal::Obj(properties)) => properties.as_slice(),
                        _ => &[],
                    };
                    if let Some(JVal::Arr(required)) = schema.get("required") {
                        for name in required.iter().filter_map(JVal::as_str) {
                            if !pairs.iter().any(|(key, _)| key == name) {
                                errors.push(format!("{path}: missing required property {name:?}"));
                            }
                        }
                    }
                    if let Some(minimum) = schema
                        .get("minProperties")
                        .and_then(JVal::as_u64)
                        .filter(|minimum| (pairs.len() as u64) < *minimum)
                    {
                        errors.push(format!(
                            "{path}: object has {} properties, minimum is {minimum}",
                            pairs.len()
                        ));
                    }
                    if let Some(maximum) = schema
                        .get("maxProperties")
                        .and_then(JVal::as_u64)
                        .filter(|maximum| (pairs.len() as u64) > *maximum)
                    {
                        errors.push(format!(
                            "{path}: object has {} properties, maximum is {maximum}",
                            pairs.len()
                        ));
                    }
                    for (name, child) in pairs {
                        if let Some(property) = properties
                            .iter()
                            .find(|(key, _)| key == name)
                            .map(|(_, schema)| schema)
                        {
                            validate(property, child, &format!("{path}.{name}"), errors);
                        } else if let Some(additional) = schema.get("additionalProperties") {
                            validate(additional, child, &format!("{path}.{name}"), errors);
                        }
                    }
                }
                JVal::Arr(items) => {
                    if let Some(minimum) = schema
                        .get("minItems")
                        .and_then(JVal::as_u64)
                        .filter(|minimum| (items.len() as u64) < *minimum)
                    {
                        errors.push(format!(
                            "{path}: array has {} items, minimum is {minimum}",
                            items.len()
                        ));
                    }
                    if let Some(maximum) = schema
                        .get("maxItems")
                        .and_then(JVal::as_u64)
                        .filter(|maximum| (items.len() as u64) > *maximum)
                    {
                        errors.push(format!(
                            "{path}: array has {} items, maximum is {maximum}",
                            items.len()
                        ));
                    }
                    if let Some(item_schema) = schema.get("items") {
                        for (index, item) in items.iter().enumerate() {
                            validate(item_schema, item, &format!("{path}[{index}]"), errors);
                        }
                    }
                }
                JVal::Str(text) => {
                    let length = text.chars().count() as u64;
                    if let Some(minimum) = schema
                        .get("minLength")
                        .and_then(JVal::as_u64)
                        .filter(|minimum| length < *minimum)
                    {
                        errors.push(format!(
                            "{path}: string has {length} characters, minimum is {minimum}"
                        ));
                    }
                    if let Some(maximum) = schema
                        .get("maxLength")
                        .and_then(JVal::as_u64)
                        .filter(|maximum| length > *maximum)
                    {
                        errors.push(format!(
                            "{path}: string has {length} characters, maximum is {maximum}"
                        ));
                    }
                }
                JVal::Int(_) | JVal::Float(_) => {
                    if let Some(number) = number_value(value) {
                        if let Some(minimum) = schema.get("minimum").and_then(number_value) {
                            if number < minimum {
                                errors.push(format!(
                                    "{path}: value {number} is below minimum {minimum}"
                                ));
                            }
                        }
                        if let Some(maximum) = schema.get("maximum").and_then(number_value) {
                            if number > maximum {
                                errors.push(format!(
                                    "{path}: value {number} is above maximum {maximum}"
                                ));
                            }
                        }
                    }
                }
                JVal::Bool(_) | JVal::Null => {}
            }
        }
        _ => errors.push(format!("{path}: invalid schema node")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema_for(path: &Path, body: &str) -> ResultSchema {
        std::fs::write(path, body).expect("write schema");
        ResultSchema::load(path).expect("schema loads")
    }

    #[test]
    fn object_schema_accepts_conforming_and_rejects_mismatched_values() {
        let path = std::env::temp_dir().join(format!(
            "wisp-result-schema-unit-{}.json",
            std::process::id()
        ));
        let schema = schema_for(
            &path,
            r#"{"type":"object","required":["answer"],"properties":{"answer":{"type":"string","minLength":2},"score":{"type":"integer","minimum":0,"maximum":10}},"additionalProperties":false}"#,
        );
        let good = provider::parse_json(br#"{"answer":"ok","score":7}"#).expect("JSON");
        assert!(schema.validate(&good).is_ok());
        let missing = provider::parse_json(br#"{"score":7}"#).expect("JSON");
        assert!(schema
            .validate(&missing)
            .expect_err("missing required")
            .iter()
            .any(|error| error.contains("missing required property \"answer\"")));
        let extra = provider::parse_json(br#"{"answer":"ok","other":true}"#).expect("JSON");
        assert!(schema.validate(&extra).is_err());
        let wrong = provider::parse_json(br#"{"answer":"x","score":11}"#).expect("JSON");
        let errors = schema.validate(&wrong).expect_err("mismatch");
        assert!(
            errors.iter().any(|error| error.contains("minimum")),
            "{errors:?}"
        );
        assert!(
            errors.iter().any(|error| error.contains("minimum is 2")),
            "{errors:?}"
        );
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn arrays_enums_and_combinators_validate() {
        let path = std::env::temp_dir().join(format!(
            "wisp-result-schema-combo-{}.json",
            std::process::id()
        ));
        let schema = schema_for(
            &path,
            r#"{"type":"object","properties":{"kind":{"enum":["a","b"]},"items":{"type":"array","items":{"type":"number"},"minItems":1},"either":{"anyOf":[{"type":"string"},{"const":null}]}},"required":["kind"]}"#,
        );
        let good = provider::parse_json_floats(br#"{"kind":"a","items":[1,2.5],"either":null}"#)
            .expect("JSON floats");
        assert!(schema.validate(&good).is_ok());
        let bad = provider::parse_json(br#"{"kind":"c","items":[],"either":3}"#).expect("JSON");
        let errors = schema.validate(&bad).expect_err("mismatch");
        assert!(errors.len() >= 3, "{errors:?}");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn unsupported_and_malformed_schemas_are_refused() {
        let path = std::env::temp_dir().join(format!(
            "wisp-result-schema-bad-{}.json",
            std::process::id()
        ));
        std::fs::write(&path, "{not json").expect("write");
        assert!(ResultSchema::load(&path)
            .expect_err("malformed")
            .contains("invalid JSON"));
        std::fs::write(&path, r#"{"type":"string","pattern":"^a"}"#).expect("write");
        assert!(ResultSchema::load(&path)
            .expect_err("unsupported")
            .contains("unsupported schema keyword \"pattern\""));
        std::fs::write(&path, r#"{"type":"string"}"#).expect("write");
        assert!(ResultSchema::load(&path).is_ok());
        std::fs::remove_file(&path).ok();
    }
}
