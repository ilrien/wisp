//! The JSON-RPC 2.0 envelope and parameter helpers shared by the A2A
//! (`a2a.rs`) and MCP (`mcp_server.rs`) faces of `wisp serve`.

use crate::serve::{self, ApiError};
use crate::web_state::json_string;
use provider::JVal;
use std::collections::BTreeMap;
use std::net::TcpStream;

pub(crate) const ERR_PARSE: i64 = -32700;
pub(crate) const ERR_REQUEST: i64 = -32600;
pub(crate) const ERR_METHOD: i64 = -32601;
pub(crate) const ERR_PARAMS: i64 = -32602;
pub(crate) const ERR_INTERNAL: i64 = -32603;

pub(crate) struct RpcError {
    pub(crate) code: i64,
    pub(crate) message: String,
    pub(crate) data: Option<String>,
}

impl RpcError {
    pub(crate) fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub(crate) fn with_data(mut self, data: String) -> Self {
        self.data = Some(data);
        self
    }
}

pub(crate) fn json_value(value: &JVal) -> String {
    match value {
        JVal::Null => "null".to_string(),
        JVal::Bool(flag) => flag.to_string(),
        JVal::Int(number) => number.to_string(),
        JVal::Float(number) => {
            if number.is_finite() {
                number.to_string()
            } else {
                "null".to_string()
            }
        }
        JVal::Str(text) => json_string(text),
        JVal::Arr(items) => {
            let parts: Vec<String> = items.iter().map(json_value).collect();
            format!("[{}]", parts.join(","))
        }
        JVal::Obj(pairs) => {
            let parts: Vec<String> = pairs
                .iter()
                .map(|(key, value)| format!("{}:{}", json_string(key), json_value(value)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

pub(crate) fn result_message(id: &JVal, result: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{},"result":{result}}}"#,
        json_value(id)
    )
}

pub(crate) fn error_message(id: &JVal, error: &RpcError) -> String {
    let mut body = format!(
        r#"{{"jsonrpc":"2.0","id":{},"error":{{"code":{},"message":{}"#,
        json_value(id),
        error.code,
        json_string(&error.message)
    );
    if let Some(data) = &error.data {
        body.push_str(",\"data\":");
        body.push_str(data);
    }
    body.push_str("}}");
    body
}

pub(crate) fn notification_message(method: &str, params: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","method":{},"params":{params}}}"#,
        json_string(method)
    )
}

pub(crate) fn write_result(
    stream: &mut TcpStream,
    id: &JVal,
    result: &str,
) -> Result<(), ApiError> {
    serve::respond_json(stream, 200, &result_message(id, result));
    Ok(())
}

pub(crate) fn write_error(
    stream: &mut TcpStream,
    id: &JVal,
    error: &RpcError,
) -> Result<(), ApiError> {
    serve::respond_json(stream, 200, &error_message(id, error));
    Ok(())
}

pub(crate) fn json_content_type(headers: &BTreeMap<String, String>) -> bool {
    let Some(raw) = headers.get("content-type") else {
        return false;
    };
    raw.split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

pub(crate) fn params_object(params: &JVal) -> Result<&[(String, JVal)], RpcError> {
    match params {
        JVal::Obj(pairs) => Ok(pairs),
        _ => Err(RpcError::new(ERR_PARAMS, "params must be a JSON object")),
    }
}

pub(crate) fn field<'a>(pairs: &'a [(String, JVal)], key: &str) -> Option<&'a JVal> {
    pairs
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

pub(crate) fn object<'a>(value: &'a JVal, what: &str) -> Result<&'a [(String, JVal)], RpcError> {
    match value {
        JVal::Obj(pairs) => Ok(pairs),
        _ => Err(RpcError::new(
            ERR_PARAMS,
            format!("{what} must be a JSON object"),
        )),
    }
}

pub(crate) fn required_string(
    pairs: &[(String, JVal)],
    key: &str,
    what: &str,
) -> Result<String, RpcError> {
    match field(pairs, key) {
        Some(JVal::Str(text)) if !text.is_empty() => Ok(text.clone()),
        _ => Err(RpcError::new(
            ERR_PARAMS,
            format!("{what} must be a non-empty string"),
        )),
    }
}

pub(crate) fn optional_string(
    pairs: &[(String, JVal)],
    key: &str,
    what: &str,
) -> Result<Option<String>, RpcError> {
    match field(pairs, key) {
        None | Some(JVal::Null) => Ok(None),
        Some(JVal::Str(text)) if text.is_empty() => Ok(None),
        Some(JVal::Str(text)) => Ok(Some(text.clone())),
        Some(_) => Err(RpcError::new(
            ERR_PARAMS,
            format!("{what} must be a string"),
        )),
    }
}
