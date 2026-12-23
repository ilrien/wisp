//! Provider matrix: one auth shape, per-vendor request shaping.
//!
//! Every vendor rides the same TCP+TLS transport and the same
//! credential plumbing (one key per provider, touching only header
//! bytes at send time). What differs is the wire shape: auth
//! header, chat path/body, models path/document, and SSE
//! line/terminal semantics.
//!
//! Shapes: `OpenAi` (OpenAI, DeepSeek, xAI Grok, Groq, Mistral,
//! Cerebras, Fireworks, Together, OpenRouter, Moonshot/Kimi, MiniMax,
//! Qwen, ZAI, NVIDIA NIM, Ollama, LM Studio, llama.cpp, and any other
//! OpenAI-compatible endpoint), `Anthropic` (Messages API),
//! `Gemini` (`streamGenerateContent` with `alt=sse`).
//!
//! Tool scope: all three shapes advertise tools and render tool
//! history (OpenAI `tool_calls`, Anthropic `tool_use`/`tool_result`
//! blocks, Gemini `functionCall`/`functionResponse` parts), and the
//! parsers surface streamed calls as `Chunk::ToolCallDelta` —
//! Anthropic via `content_block_start`/`input_json_delta`, Gemini
//! via complete `functionCall` parts (Gemini does not fragment
//! arguments). Malformed or uncorrelated history is a loud
//! `Protocol` error at render time, never a silent text downgrade.

use crate::images::{image_supported, is_base64_text, IMAGE_MEDIA_TYPES};
use crate::json::{self, JVal};
use crate::provider::{
    CancelFlag, ChatMessage, ChatRequest, ChatRole, Chunk, FinishReason, ProviderError, Usage,
    WireToolCall, MAX_MODELS_LISTED, MAX_WIRE_TOOL_ARGUMENT_BYTES, MAX_WIRE_TOOL_ID_BYTES,
    MAX_WIRE_TOOL_NAME_BYTES,
};
use crate::thinking::{effort_name, thinking_supported, ThinkingLevel};

/// Default cap for Anthropic turns: the Messages API requires an
/// explicit `max_tokens`, so v0 sends this documented constant.
pub const ANTHROPIC_DEFAULT_MAX_TOKENS: u32 = 4096;
/// Wire shape for one vendor family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiShape {
    /// OpenAI-compatible: OpenAI, DeepSeek, xAI Grok, and custom
    /// endpoints. `Authorization: Bearer`, `POST
    /// {prefix}/chat/completions`, `data:` SSE with `[DONE]`.
    OpenAi,
    /// Anthropic Messages API: `x-api-key` plus version header,
    /// `POST {prefix}/v1/messages`, typed SSE events ending in
    /// `message_stop`.
    Anthropic,
    /// Gemini `streamGenerateContent` (`alt=sse`):
    /// `x-goog-api-key`, model in the path, stream ends by close
    /// after a `finishReason` (no `[DONE]` marker).
    Gemini,
}

/// Canonical provider name → wire shape. Names are lowercased with
/// `-`/`_` removed before matching; anything unrecognized is an
/// OpenAI-compatible endpoint (the documented custom-shape
/// fallback), never an error.
pub fn shape_for_provider(name: &str) -> ApiShape {
    let flat: String = name
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(|c| c.to_lowercase())
        .collect();
    match flat.as_str() {
        // `minimax-coding-plan` and `kimi-coding` speak the Anthropic Messages wire shape.
        "anthropic" | "minimaxcodingplan" | "kimicoding" => ApiShape::Anthropic,
        "gemini" | "google" => ApiShape::Gemini,
        _ => ApiShape::OpenAi,
    }
}

/// Default base URL per known provider (`None` = custom endpoint,
/// operator must supply the URL at login). Hosted defaults are
/// `https://` and need the vendored TLS stack, not a proxy; the two
/// local defaults are plain-`http` loopback. Non-loopback plain-`http`
/// is allowed as an operator choice (see `docs/design/provider-v0.md`):
/// a custom `http://` endpoint carries the key and the prompt in
/// cleartext, and the operator opts into exactly that at login.
pub fn default_base_url(provider: &str) -> Option<&'static str> {
    let flat: String = provider
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(|c| c.to_lowercase())
        .collect();
    match flat.as_str() {
        "openai" => Some("https://api.openai.com/v1"),
        "anthropic" => Some("https://api.anthropic.com"),
        "deepseek" => Some("https://api.deepseek.com/v1"),
        "xai" | "grok" => Some("https://api.x.ai/v1"),
        "gemini" | "google" => Some("https://generativelanguage.googleapis.com"),
        "groq" => Some("https://api.groq.com/openai/v1"),
        "mistral" => Some("https://api.mistral.ai/v1"),
        "cerebras" => Some("https://api.cerebras.ai/v1"),
        "fireworks" => Some("https://api.fireworks.ai/inference/v1"),
        "together" | "togetherai" => Some("https://api.together.xyz/v1"),
        "openrouter" => Some("https://openrouter.ai/api/v1"),
        "opencodego" => Some("https://opencode.ai/inference/go/openai/v1"),
        "moonshot" | "kimi" => Some("https://api.moonshot.ai/v1"),
        "minimax" => Some("https://api.minimax.io/v1"),
        // `minimax-coding-plan` base; the adapter appends `/v1/messages`.
        "minimaxcodingplan" => Some("https://api.minimax.io/anthropic"),
        "qwen" | "alibaba" | "dashscope" => {
            Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1")
        }
        "zai" | "zhipu" | "bigmodel" => Some("https://api.z.ai/api/paas/v4"),
        "nvidia" | "nim" => Some("https://integrate.api.nvidia.com/v1"),
        "subq" | "savant" | "subqsavant" => Some("https://api.subq.ai/v1"),
        "opencode" => Some("https://opencode.ai/inference/openai/v1"),
        "vercelaigateway" | "vercel" => Some("https://ai-gateway.vercel.sh/v1"),
        "kilocode" | "kilo" => Some("https://api.kilo.ai/api/gateway"),
        "cline" => Some("https://api.cline.bot/api/v1"),
        "agnes" => Some("https://apihub.agnes-ai.com/v1"),
        "agnescn" => Some("https://api.agnes-ai.cn/v1"),
        "qwentokenplan" => Some("https://token-plan.maas.qwencloudapi.com/compatible-mode/v1"),
        "kimicoding" => Some("https://api.kimi.com/coding"),
        "baseten" => Some("https://inference.baseten.co/v1"),
        "huggingface" => Some("https://router.huggingface.co/v1"),
        "ollama" => Some("http://localhost:11434/v1"),
        "lmstudio" => Some("http://localhost:1234/v1"),
        "llamacpp" | "llama" | "llamaserver" => Some("http://localhost:8080/v1"),
        _ => None,
    }
}

/// Whether a provider connects with no stored key: local
/// endpoints that need no credential (`ollama`, `lmstudio`,
/// `llamacpp`) and the offline smoke provider (`loopback`).
/// `/login` connects these directly instead of demanding a paste.
/// Names flatten the way the URL table's do, so every spelling of
/// a keyless server is keyless.
pub fn key_optional(provider: &str) -> bool {
    let flat: String = provider
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(|c| c.to_lowercase())
        .collect();
    matches!(
        flat.as_str(),
        "ollama" | "lmstudio" | "loopback" | "llamacpp" | "llama" | "llamaserver"
    )
}

/// Every provider the picker can offer, in display order: canonical
/// name plus default endpoint (`None` = custom endpoint, the operator
/// supplies the URL at login). Single source of truth — the match arms
/// above own the URLs; this table only names which arms the surface
/// advertises, so a new provider is one arm plus one row here.
/// `loopback` is the local smoke provider wisp itself documents for
/// offline use; it has no default because its port is the operator's.
pub fn known_providers() -> Vec<(&'static str, Option<&'static str>)> {
    vec![
        ("openai", Some("https://api.openai.com/v1")),
        ("anthropic", Some("https://api.anthropic.com")),
        ("gemini", Some("https://generativelanguage.googleapis.com")),
        ("deepseek", Some("https://api.deepseek.com/v1")),
        ("xai", Some("https://api.x.ai/v1")),
        ("groq", Some("https://api.groq.com/openai/v1")),
        ("mistral", Some("https://api.mistral.ai/v1")),
        ("openrouter", Some("https://openrouter.ai/api/v1")),
        (
            "opencode-go",
            Some("https://opencode.ai/inference/go/openai/v1"),
        ),
        ("together", Some("https://api.together.xyz/v1")),
        ("fireworks", Some("https://api.fireworks.ai/inference/v1")),
        ("cerebras", Some("https://api.cerebras.ai/v1")),
        ("moonshot", Some("https://api.moonshot.ai/v1")),
        ("minimax", Some("https://api.minimax.io/v1")),
        (
            "minimax-coding-plan",
            Some("https://api.minimax.io/anthropic"),
        ),
        (
            "qwen",
            Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
        ),
        ("zai", Some("https://api.z.ai/api/paas/v4")),
        ("nvidia", Some("https://integrate.api.nvidia.com/v1")),
        ("ollama", Some("http://localhost:11434/v1")),
        ("lmstudio", Some("http://localhost:1234/v1")),
        ("llamacpp", Some("http://localhost:8080/v1")),
        ("loopback", None),
    ]
}

/// Per-event state for typed SSE streams (Anthropic and Gemini).
/// The Anthropic `last_event` field is the most recent `event:`
/// value; the `tool_blocks` map is the content-block index →
/// tool-call index translation the Anthropic path needs. The
/// Gemini `gemini_tool_index` field
/// is the symmetric counterpart: Gemini has no `event:` lines and no
/// server-assigned per-call index, so each functionCall part is its
/// own turn-level tool index (Gemini does not fragment arguments
/// across SSE lines).
#[derive(Debug, Default)]
pub struct SseStreamState {
    /// Last `event:` value (`""` = bare `data:` stream).
    pub last_event: String,
    /// Anthropic content-block index → tool-call index. Content
    /// blocks interleave text and `tool_use`, so block indexes are
    /// not contiguous among tool calls; the assembler downstream
    /// requires tool indexes contiguous from 0, so tool blocks are
    /// renumbered here in arrival order.
    tool_blocks: Vec<(u32, u32)>,
    /// Gemini turn-level tool-call counter. The current call's
    /// tool index is `gemini_tool_index` *after* the increment
    /// that allocated it, so the next call gets a fresh index
    /// even when the previous call's arguments are still being
    /// streamed.
    gemini_tool_index: u32,
    /// Cumulative Anthropic usage reported so far. Prompt/cache tokens
    /// arrive on `message_start`; completion tokens arrive as a running
    /// total on `message_delta`. Keeping the snapshot here lets a refusal
    /// carry all usage already seen, even though the event parser returns
    /// an error before its accumulated chunks reach the turn assembler.
    anthropic_usage: Option<Usage>,
    /// Last `output_tokens` reported by an Anthropic `message_delta`.
    ///
    /// Anthropic sends a RUNNING total on every delta, while
    /// `run_turn` accumulates each `Chunk::Usage` with
    /// `saturating_add`. Emitting the running total made a multi-delta
    /// stream count the same completion tokens once per delta, so the
    /// journaled `completion_tokens` and `cost_estimate_usd_micro`
    /// inflated with stream length rather than with output. Emitting the
    /// INCREMENT keeps the accumulator correct for both a single delta
    /// and a stream of them.
    anthropic_output_seen: u64,
    /// Whether the OpenAI-shape content stream is inside an
    /// inline `<think>` reasoning span (MiniMax M-series streams
    /// reasoning that way, inside `delta.content`), after which
    /// think spans are dropped before they reach the transcript.
    openai_in_think: bool,
    /// Trailing bytes held back because they might be the start
    /// of a `<think>`/`</think>` tag split across two chunks.
    openai_think_tail: String,
}

impl ApiShape {
    /// Auth header lines for one request (the key is embedded here
    /// and nowhere else; no logging path may print the result).
    /// Empty without a key: keyless local endpoints send no auth
    /// header at all, and callers omit the line rather than
    /// leaving a blank one that would truncate the head.
    ///
    /// A key is an opaque printable token, so any whitespace or
    /// control byte is refused: a CR or LF in the key would turn
    /// the credential into an arbitrary-header injection.
    pub fn auth_headers(&self, api_key: &str, host: &str) -> Result<String, ProviderError> {
        let _ = host;
        if api_key.is_empty() {
            return Ok(String::new());
        }
        if !api_key.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
            return Err(ProviderError::Transport(
                "API key must be printable ASCII without whitespace".to_string(),
            ));
        }
        Ok(match self {
            ApiShape::OpenAi => {
                if host == "opencode.ai" || host.ends_with(".opencode.ai") {
                    format!("Authorization: Bearer {api_key}\r\nx-opencode-session: wisp-session")
                } else {
                    format!("Authorization: Bearer {api_key}")
                }
            }
            ApiShape::Anthropic => {
                format!("x-api-key: {api_key}\r\nanthropic-version: 2023-06-01")
            }
            ApiShape::Gemini => format!("x-goog-api-key: {api_key}"),
        })
    }

    /// Chat request path (prefix + endpoint; Gemini embeds the
    /// model, validated to alphanumerics plus `.-_` so it can never
    /// escape the path).
    pub fn chat_path(&self, prefix: &str, model: &str) -> Result<String, ProviderError> {
        match self {
            ApiShape::OpenAi => Ok(format!("{prefix}/chat/completions")),
            ApiShape::Anthropic => Ok(format!("{prefix}/v1/messages")),
            ApiShape::Gemini => {
                if model.is_empty() || model.len() > 128 {
                    return Err(ProviderError::Protocol(
                        "gemini model id out of range".to_string(),
                    ));
                }
                if !model
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
                {
                    return Err(ProviderError::Protocol(format!(
                        "gemini model id rejected: {:?}",
                        sanitize(model, "")
                    )));
                }
                Ok(format!(
                    "{prefix}/v1beta/models/{model}:streamGenerateContent?alt=sse"
                ))
            }
        }
    }

    /// Chat request body for one shape. Tool schemas are validated
    /// as JSON before embedding on every shape; tool history is
    /// rendered per-vendor (see the module doc) with the same
    /// placement/correlation rules the OpenAI shape enforces.
    pub fn chat_body(&self, model: &str, request: &ChatRequest) -> Result<String, ProviderError> {
        // Fail closed at the wire: a thinking level for a model that
        // does not take one is refused here, not sent to 400. The
        // session refuses earlier with a better message; this is the
        // backstop for direct callers.
        if request.thinking != ThinkingLevel::Off && !thinking_supported(*self, model) {
            return Err(ProviderError::Protocol(format!(
                "thinking level {} is not supported by {model:?} on this shape",
                request.thinking
            )));
        }
        // Fail closed at the wire, like thinking: the session
        // refuses earlier with a better message; this is the
        // backstop for direct callers.
        if request.messages.iter().any(|m| !m.images.is_empty()) && !image_supported(*self, model) {
            return Err(ProviderError::Protocol(format!(
                "{model:?} does not take image parts on this shape"
            )));
        }
        match self {
            ApiShape::OpenAi => openai_body(model, request),
            ApiShape::Anthropic => anthropic_body(model, request),
            ApiShape::Gemini => gemini_body(request),
        }
    }

    /// Models-list path per shape.
    pub fn models_path(&self, prefix: &str) -> String {
        match self {
            ApiShape::OpenAi => format!("{prefix}/models"),
            ApiShape::Anthropic => format!("{prefix}/v1/models"),
            ApiShape::Gemini => format!("{prefix}/v1beta/models"),
        }
    }

    /// Models document → ids. OpenAI and Anthropic share the
    /// `{"data": [{"id": …}]}` envelope; Gemini uses
    /// `{"models": [{"name": "models/…"}]}` with the `models/`
    /// prefix stripped. Empty or over-long ids are skipped; the
    /// list is truncated at `MAX_MODELS_LISTED` (one shared bound).
    pub fn parse_models(&self, body: &[u8]) -> Result<Vec<crate::ModelInfo>, ProviderError> {
        let doc = json::parse_floats(body).map_err(|e| ProviderError::Protocol(e.to_string()))?;
        let (key, strip_prefix) = match self {
            ApiShape::OpenAi | ApiShape::Anthropic => ("data", ""),
            ApiShape::Gemini => ("models", "models/"),
        };
        let Some(list) = doc.get(key) else {
            return Err(ProviderError::Protocol(format!(
                "models document lacks {key:?}"
            )));
        };
        let id_key = match self {
            ApiShape::Gemini => "name",
            _ => "id",
        };
        let mut out = Vec::new();
        let mut index = 0;
        while let Some(entry) = list.nth(index) {
            index += 1;
            let Some(mut id) = entry.get(id_key).and_then(|id| id.as_str()) else {
                continue;
            };
            if !strip_prefix.is_empty() {
                id = id.strip_prefix(strip_prefix).unwrap_or(id);
            }
            if id.is_empty() || id.len() > 256 {
                continue;
            }
            out.push(crate::ModelInfo { id: id.to_string() });
            if out.len() >= MAX_MODELS_LISTED {
                break;
            }
        }
        Ok(out)
    }

    /// True when the line terminates the stream (cancel wins ties,
    /// matching the OpenAI `[DONE]` path). OpenAI: `data: [DONE]`.
    /// Anthropic: `event: message_stop`. Gemini: never marker-ended
    /// (close after `finishReason` ends the turn).
    pub fn is_terminal_line(
        &self,
        state: &mut SseStreamState,
        line: &[u8],
        cancel: &CancelFlag,
    ) -> Result<bool, ProviderError> {
        match self {
            ApiShape::OpenAi => {
                if !is_data(line, "[DONE]") {
                    return Ok(false);
                }
                if cancel.is_cancelled() {
                    return Err(ProviderError::Cancelled);
                }
                Ok(true)
            }
            ApiShape::Anthropic => {
                if let Some(field) = sse_field(line, "event") {
                    state.last_event = field.to_string();
                    if field == "message_stop" {
                        if cancel.is_cancelled() {
                            return Err(ProviderError::Cancelled);
                        }
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            ApiShape::Gemini => Ok(false),
        }
    }

    /// The think-tag tail to deliver at a terminal close: bytes
    /// held back behind a possible think tag, which are answer
    /// text once the stream ends without a finish-reason line
    /// (`[DONE]` with none, or a marker-less close). Only the
    /// OpenAI shape thinks in tags.
    pub fn flush_tail(&self, state: &mut SseStreamState) -> Option<String> {
        match self {
            ApiShape::OpenAi => flush_openai_think(state),
            _ => None,
        }
    }

    /// True when EOF may end the turn cleanly once a finish reason
    /// arrived (Gemini only: the server closes after
    /// `finishReason`, with no terminal marker).
    pub fn finish_then_close(&self) -> bool {
        matches!(self, ApiShape::Gemini)
    }

    /// One SSE line → chunks. Blank/comment/unknown-field lines map
    /// to none. Each `data:` line must hold exactly one JSON document:
    /// an event fragmented across several `data:` lines is refused as
    /// malformed instead of concatenated. That is stricter than the SSE
    /// spec (which joins multi-line data with newlines), and it is the
    /// enforced contract: no known provider fragments payloads this way,
    /// and a `data:` line that is not one JSON document is a `Protocol`
    /// error, never a silent half-parse.
    /// Anthropic dispatches on the last `event:` value: text deltas
    /// surface as text, `tool_use` blocks surface as tool-call
    /// deltas (id/name on `content_block_start`, argument fragments
    /// on `input_json_delta`, indexed by content-block index).
    pub fn line_chunks(
        &self,
        state: &mut SseStreamState,
        line: &[u8],
        key: &str,
    ) -> Result<Vec<Chunk>, ProviderError> {
        match self {
            ApiShape::OpenAi => openai_chunks(state, line, key),
            ApiShape::Anthropic => {
                if state.last_event != "message_start"
                    && state.last_event != "content_block_start"
                    && state.last_event != "content_block_delta"
                    && state.last_event != "message_delta"
                    && state.last_event != "error"
                {
                    return Ok(Vec::new());
                }
                let Some(payload) = sse_data(line) else {
                    return Ok(Vec::new());
                };
                if payload.is_empty() {
                    return Ok(Vec::new());
                }
                let text = std::str::from_utf8(payload)
                    .map_err(|_| ProviderError::Protocol("non-UTF8 SSE payload".to_string()))?;
                let value = json::parse(text.as_bytes())
                    .map_err(|e| ProviderError::Protocol(format!("bad SSE JSON: {e}")))?;
                let mut chunks = Vec::new();
                // A mid-stream provider error is a turn failure,
                // not a quiet close: surface its type and message as
                // the turn's verdict instead of letting the turn end
                // as truncation.
                if state.last_event == "error" {
                    let detail = value
                        .get("error")
                        .map(|error| {
                            let error_type = error
                                .get("type")
                                .and_then(|t| t.as_str())
                                .unwrap_or("error");
                            let message =
                                error.get("message").and_then(|m| m.as_str()).unwrap_or("");
                            format!("{error_type}: {message}")
                        })
                        .unwrap_or_else(|| "stream error".to_string());
                    return Err(ProviderError::Protocol(format!(
                        "anthropic stream error {}",
                        sanitize(&detail, key)
                    )));
                }
                // A refusal is an error, so the `?` that reports it
                // discards this line's chunks. Keep cumulative usage in
                // the stream state and attach that snapshot to the error.
                if state.last_event == "message_start" {
                    // `message_start` carries the input-side usage
                    // (input_tokens plus cache_creation_input_tokens
                    // and cache_read_input_tokens when prompt caching
                    // is in play); the Messages API puts no total here
                    // and `output_tokens` is the eventual running
                    // count emitted on `message_delta`, not here.
                    // Reading `input_tokens` only from this event —
                    // never from `message_delta` — keeps the prompt
                    // total stable across multiple `message_delta`
                    // events and matches the real wire, which never
                    // sends `input_tokens` on `message_delta`.
                    if let Some(usage) = value.get("message").and_then(|m| m.get("usage")) {
                        if !matches!(usage, JVal::Null) {
                            // The cache fields stay apart from the
                            // prompt count: a cache read is not fresh
                            // input, and reporting it as prompt hid
                            // the split the footer and `/usage` show.
                            // Billing still charges for all three —
                            // `apply_rate` prices cache at the prompt
                            // rate — so the cost is unchanged.
                            let report = Usage {
                                prompt_tokens: usage
                                    .get("input_tokens")
                                    .and_then(|n| n.as_u64())
                                    .unwrap_or(0),
                                completion_tokens: 0,
                                total_tokens: 0,
                                cache_read_tokens: usage
                                    .get("cache_read_input_tokens")
                                    .and_then(|n| n.as_u64())
                                    .unwrap_or(0),
                                cache_write_tokens: usage
                                    .get("cache_creation_input_tokens")
                                    .and_then(|n| n.as_u64())
                                    .unwrap_or(0),
                            };
                            state.anthropic_usage = Some(report);
                            chunks.push(Chunk::Usage(report));
                        }
                    }
                } else if state.last_event == "content_block_start" {
                    if let Some(block) = value.get("content_block") {
                        if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                            let block_index =
                                value.get("index").and_then(|n| n.as_u64()).unwrap_or(0) as u32;
                            let index = state.tool_blocks.len() as u32;
                            state.tool_blocks.push((block_index, index));
                            chunks.push(Chunk::ToolCallDelta {
                                index,
                                id: block
                                    .get("id")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                name: block
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string(),
                                arguments: String::new(),
                            });
                        }
                    }
                } else if state.last_event == "content_block_delta" {
                    if let Some(delta) = value.get("delta") {
                        match delta.get("type").and_then(|t| t.as_str()) {
                            Some("text_delta") => {
                                if let Some(fragment) = delta.get("text").and_then(|t| t.as_str()) {
                                    if !fragment.is_empty() {
                                        chunks.push(Chunk::Text(fragment.to_string()));
                                    }
                                }
                            }
                            Some("input_json_delta") => {
                                if let Some(fragment) =
                                    delta.get("partial_json").and_then(|t| t.as_str())
                                {
                                    if !fragment.is_empty() {
                                        let block_index = value
                                            .get("index")
                                            .and_then(|n| n.as_u64())
                                            .unwrap_or(0)
                                            as u32;
                                        // A delta for a block no `content_block_start`
                                        // announced is a wire error, never a guess:
                                        // falling back to the content-block index
                                        // would attach arguments to the wrong
                                        // renumbered tool call (or a phantom
                                        // one), corrupting execution silently.
                                        let index = state
                                            .tool_blocks
                                            .iter()
                                            .find(|(block, _)| *block == block_index)
                                            .map(|(_, tool)| *tool)
                                            .ok_or_else(|| {
                                                ProviderError::Protocol(format!(
                                                    "unannounced Anthropic content block {block_index}: \
                                                     no content_block_start announced it"
                                                ))
                                            })?;
                                        chunks.push(Chunk::ToolCallDelta {
                                            index,
                                            id: String::new(),
                                            name: String::new(),
                                            arguments: fragment.to_string(),
                                        });
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                } else if let Some(delta) = value.get("delta") {
                    // Usage arrives on `message_delta` with only
                    // `output_tokens` (the running completion count
                    // up to this point in the stream); the input
                    // side is read from `message_start` above, never
                    // here. Update the cumulative snapshot before
                    // checking the finish reason: a refusal below is
                    // an error, so the newly parsed chunk would not
                    // otherwise reach the turn assembler.
                    if let Some(usage) = value.get("usage") {
                        if !matches!(usage, JVal::Null) {
                            // `output_tokens` is a RUNNING total. Report
                            // only what is new since the last delta:
                            // `run_turn` adds every `Chunk::Usage`, so
                            // echoing the total re-counted the same
                            // tokens once per delta.
                            let running = usage
                                .get("output_tokens")
                                .and_then(|n| n.as_u64())
                                .unwrap_or(0);
                            let increment = running.saturating_sub(state.anthropic_output_seen);
                            state.anthropic_output_seen = state.anthropic_output_seen.max(running);
                            let cumulative =
                                state.anthropic_usage.get_or_insert_with(Usage::default);
                            cumulative.completion_tokens =
                                cumulative.completion_tokens.max(running);
                            if increment > 0 {
                                chunks.push(Chunk::Usage(Usage {
                                    prompt_tokens: 0,
                                    completion_tokens: increment,
                                    total_tokens: 0,
                                    cache_read_tokens: 0,
                                    cache_write_tokens: 0,
                                }));
                            }
                        }
                    }
                    if let Some(reason) = delta.get("stop_reason") {
                        if !matches!(reason, JVal::Null) {
                            let reason = reason.as_str().ok_or_else(|| {
                                ProviderError::Protocol("bad stop_reason".to_string())
                            })?;
                            chunks.push(Chunk::Finish(match reason {
                                "end_turn" | "stop_sequence" => FinishReason::Stop,
                                "max_tokens" => FinishReason::Length,
                                "tool_use" => FinishReason::ToolCalls,
                                // Documented safety/content verdicts
                                // (`refusal`, `pause_turn`) become
                                // `Refused`, not `Protocol`; only an
                                // undocumented reason is wire error.
                                other => {
                                    return Err(anthropic_finish_reason_error(
                                        other,
                                        state.anthropic_usage,
                                        key,
                                    ))
                                }
                            }));
                        }
                    }
                }
                Ok(chunks)
            }
            ApiShape::Gemini => {
                let Some(payload) = sse_data(line) else {
                    return Ok(Vec::new());
                };
                if payload.is_empty() {
                    return Ok(Vec::new());
                }
                let text = std::str::from_utf8(payload)
                    .map_err(|_| ProviderError::Protocol("non-UTF8 SSE payload".to_string()))?;
                let value = json::parse(text.as_bytes())
                    .map_err(|e| ProviderError::Protocol(format!("bad SSE JSON: {e}")))?;
                let mut chunks = Vec::new();
                // Read the usage BEFORE the finishReason mapping
                // can `?`-return: a refused answer is still billed,
                // and an `Err` discards the chunk vector, so the
                // usage has to travel out with the error.
                let line_usage = value.get("usageMetadata").and_then(|usage| {
                    if matches!(usage, JVal::Null) {
                        return None;
                    }
                    Some(Usage {
                        prompt_tokens: usage
                            .get("promptTokenCount")
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0),
                        completion_tokens: usage
                            .get("candidatesTokenCount")
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0),
                        total_tokens: usage
                            .get("totalTokenCount")
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0),
                        // Gemini's cached count stays inside the
                        // prompt total until its inclusion semantics
                        // get conformance coverage (see `Usage`).
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    })
                });
                if let Some(candidate) = value.get("candidates").and_then(|c| c.nth(0)) {
                    if let Some(content) = candidate.get("content") {
                        if let Some(parts) = content.get("parts") {
                            let mut index = 0;
                            // Track whether this line carried any
                            // functionCall part, so the trailing
                            // `finishReason` line that follows can
                            // still map STOP to `Stop` (the ToolCalls
                            // finish is emitted here, not on the
                            // finishReason line, because Gemini's
                            // `STOP` after a function call is a
                            // normal end-of-turn, not a tool-call
                            // signal).
                            let mut local_tool_count = 0u32;
                            while let Some(part) = parts.nth(index) {
                                index += 1;
                                if let Some(fragment) = part.get("text").and_then(|t| t.as_str()) {
                                    if !fragment.is_empty() {
                                        chunks.push(Chunk::Text(fragment.to_string()));
                                    }
                                }
                                if let Some(call) = part.get("functionCall") {
                                    let name = call
                                        .get("name")
                                        .and_then(|n| n.as_str())
                                        .unwrap_or("")
                                        .to_string();
                                    // Every functionCall part carries a
                                    // complete call: Gemini does not
                                    // fragment arguments across SSE lines,
                                    // so a part (even one repeating the
                                    // last tool's name) is never a
                                    // continuation — concatenating two
                                    // distinct calls' argument strings
                                    // (e.g. `{"a":1}{"b":2}`) produces
                                    // invalid JSON and loses the call.
                                    let mut arguments = String::new();
                                    if let Some(args) = call.get("args") {
                                        write_json_value(&mut arguments, args);
                                    } else {
                                        arguments.push_str("{}");
                                    }
                                    let tool_index = state.gemini_tool_index;
                                    state.gemini_tool_index += 1;
                                    // Gemini issues no call id;
                                    // the synthesized id is
                                    // stable for the turn (name +
                                    // tool ordinal) and
                                    // round-trips through history,
                                    // where functionResponse
                                    // matches by name via the
                                    // announced map.
                                    chunks.push(Chunk::ToolCallDelta {
                                        index: tool_index,
                                        id: format!("gemini-{name}-{tool_index}"),
                                        name,
                                        arguments,
                                    });
                                    local_tool_count += 1;
                                }
                            }
                            if local_tool_count > 0 {
                                // A functionCall part is terminal for
                                // the Gemini turn: say so now, because
                                // the trailing finishReason line maps
                                // STOP to Stop. The adapter keeps the
                                // first ToolCalls finish, so the deltas
                                // above are never disowned by it.
                                chunks.push(Chunk::Finish(FinishReason::ToolCalls));
                            }
                        }
                    }
                    if let Some(reason) = candidate.get("finishReason") {
                        if !matches!(reason, JVal::Null) {
                            let reason = reason.as_str().ok_or_else(|| {
                                ProviderError::Protocol("bad finishReason".to_string())
                            })?;
                            chunks.push(Chunk::Finish(match reason {
                                "STOP" => FinishReason::Stop,
                                "MAX_TOKENS" => FinishReason::Length,
                                // Documented blocked/refused reasons
                                // (`SAFETY`, `RECITATION`,
                                // `MALFORMED_FUNCTION_CALL`,
                                // `TOO_MANY_TOOL_CALLS`,
                                // `IMAGE_SAFETY`) become `Refused`,
                                // not `Protocol`; only an undocumented
                                // reason is wire error.
                                other => {
                                    return Err(gemini_finish_reason_error(other, line_usage, key))
                                }
                            }));
                        }
                    }
                }
                if let Some(usage) = line_usage {
                    chunks.push(Chunk::Usage(usage));
                }
                Ok(chunks)
            }
        }
    }
}

/// Placement and correlation rules shared by the Anthropic and
/// Gemini renderers (the OpenAI renderer enforces the same rules
/// inline): correlation ids ride tool messages only, echoed calls
/// ride assistant messages only, and a tool message must answer a
/// call the immediately preceding assistant turn announced.
/// Returns the announced id → name map (Gemini's
/// `functionResponse` matches by name, not id).
fn validate_tool_history<'a>(
    request: &'a ChatRequest,
    shape: &str,
) -> Result<std::collections::BTreeMap<&'a str, &'a str>, ProviderError> {
    let mut announced: Vec<(&str, &str)> = Vec::new();
    let mut names = std::collections::BTreeMap::new();
    for message in &request.messages {
        match message.role {
            ChatRole::Tool => {
                let Some(call_id) = message.tool_call_id.as_deref() else {
                    return Err(ProviderError::Protocol(format!(
                        "{shape} tool message lacks tool_call_id"
                    )));
                };
                check_wire_id(call_id, shape)?;
                if !message.tool_calls.is_empty() {
                    return Err(ProviderError::Protocol(format!(
                        "{shape} tool message must not carry tool_calls"
                    )));
                }
                if !announced.iter().any(|(id, _)| *id == call_id) {
                    return Err(ProviderError::Protocol(format!(
                        "{shape} tool message answers call {call_id:?}, which no assistant turn announced"
                    )));
                }
            }
            ChatRole::Assistant => {
                if message.tool_call_id.is_some() {
                    return Err(ProviderError::Protocol(format!(
                        "{shape} assistant message must not carry tool_call_id"
                    )));
                }
                announced.clear();
                for call in &message.tool_calls {
                    check_wire_call(call, shape)?;
                    announced.push((call.id.as_str(), call.name.as_str()));
                    names.insert(call.id.as_str(), call.name.as_str());
                }
            }
            ChatRole::System | ChatRole::User => {
                if message.tool_call_id.is_some() || !message.tool_calls.is_empty() {
                    return Err(ProviderError::Protocol(format!(
                        "{shape} system/user message must not carry tool history"
                    )));
                }
            }
        }
    }
    Ok(names)
}

/// Re-validates one echoed id at render time: non-empty,
/// bounded, no control bytes.
fn check_wire_id(id: &str, shape: &str) -> Result<(), ProviderError> {
    if id.is_empty() || id.len() > MAX_WIRE_TOOL_ID_BYTES || id.chars().any(|c| c.is_control()) {
        return Err(ProviderError::Protocol(format!(
            "{shape} tool history carries an invalid call id"
        )));
    }
    Ok(())
}

/// Re-validates one echoed call at render time. Ids and names
/// are non-empty, bounded, control-free; arguments stay bounded
/// (they render as an escaped string, never verbatim JSON).
fn check_wire_call(call: &WireToolCall, shape: &str) -> Result<(), ProviderError> {
    check_wire_id(&call.id, shape)?;
    if call.name.is_empty()
        || call.name.len() > MAX_WIRE_TOOL_NAME_BYTES
        || call.name.chars().any(|c| c.is_control())
    {
        return Err(ProviderError::Protocol(format!(
            "{shape} tool history carries an invalid call name"
        )));
    }
    if call.arguments.len() > MAX_WIRE_TOOL_ARGUMENT_BYTES {
        return Err(ProviderError::Protocol(format!(
            "{shape} tool history carries over-long call arguments"
        )));
    }
    Ok(())
}

/// Validates echoed call arguments as a JSON object and returns
/// the text to embed verbatim as Anthropic `input` / Gemini
/// `args`. Empty arguments mean `{}` (a no-argument call).
fn tool_arguments_object(call: &WireToolCall, shape: &str) -> Result<String, ProviderError> {
    if call.arguments.trim().is_empty() {
        return Ok("{}".to_string());
    }
    let value = json::parse(call.arguments.as_bytes()).map_err(|e| {
        ProviderError::Protocol(format!("{shape} tool call {:?} arguments: {e}", call.name))
    })?;
    if !matches!(value, JVal::Obj(_)) {
        return Err(ProviderError::Protocol(format!(
            "{shape} tool call {:?} arguments are not a JSON object",
            call.name
        )));
    }
    Ok(call.arguments.clone())
}

/// Serializes a parsed response value back to JSON text (Gemini
/// `functionCall.args` arrives parsed; the loop assembler consumes
/// raw argument text). Bounded by the response cap upstream.
fn write_json_value(out: &mut String, value: &JVal) {
    match value {
        JVal::Null => out.push_str("null"),
        JVal::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        JVal::Int(number) => out.push_str(&number.to_string()),
        JVal::Float(number) => out.push_str(&number.to_string()),
        JVal::Str(text) => out.push_str(&json::esc(text)),
        JVal::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json_value(out, item);
            }
            out.push(']');
        }
        JVal::Obj(pairs) => {
            out.push('{');
            for (i, (key, item)) in pairs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&json::esc(key));
                out.push(':');
                write_json_value(out, item);
            }
            out.push('}');
        }
    }
}

/// Builds the Anthropic Messages body: system text is lifted out,
/// assistant calls render as `tool_use` content blocks, and each
/// run of consecutive tool results renders as one user turn of
/// `tool_result` blocks (Anthropic requires alternating roles, so
/// parallel results share the turn that answers them).
/// Validates one message's image parts: user role only, an
/// allowlisted media type, base64 text. Every shape calls this
/// before rendering, so a caller bug is loud in one wording
/// however the request was built — and never silently dropped,
/// which is what an unchecked arm would do to parts it does not
/// render.
fn check_message_images(message: &ChatMessage, shape: &str) -> Result<(), ProviderError> {
    if message.images.is_empty() {
        return Ok(());
    }
    if message.role != ChatRole::User {
        return Err(ProviderError::Protocol(format!(
            "{shape} {} message must not carry images",
            message.role.as_str()
        )));
    }
    for image in &message.images {
        if !IMAGE_MEDIA_TYPES.contains(&image.media_type.as_str()) {
            return Err(ProviderError::Protocol(format!(
                "{shape} image media type {:?} is not one of {}",
                image.media_type,
                IMAGE_MEDIA_TYPES.join(", ")
            )));
        }
        if !is_base64_text(&image.data_base64) {
            return Err(ProviderError::Protocol(format!(
                "{shape} image data is not base64 text"
            )));
        }
    }
    Ok(())
}

fn anthropic_body(model: &str, request: &ChatRequest) -> Result<String, ProviderError> {
    validate_tool_history(request, "anthropic")?;
    let mut system = String::new();
    let mut messages = String::from("[");
    let mut first = true;
    let mut turns = 0usize;
    let mut i = 0usize;
    while i < request.messages.len() {
        let message = &request.messages[i];
        match message.role {
            ChatRole::System => {
                check_message_images(message, "anthropic")?;
                if !system.is_empty() {
                    system.push('\n');
                }
                system.push_str(&message.content);
                i += 1;
            }
            ChatRole::User => {
                check_message_images(message, "anthropic")?;
                if !first {
                    messages.push(',');
                }
                first = false;
                turns += 1;
                messages.push_str("{\"role\":\"user\",\"content\":");
                if message.images.is_empty() {
                    messages.push_str(&json::esc(&message.content));
                } else {
                    messages.push_str("[{\"type\":\"text\",\"text\":");
                    messages.push_str(&json::esc(&message.content));
                    messages.push('}');
                    for image in &message.images {
                        messages.push_str(
                            ",{\"type\":\"image\",\"source\":{\"type\":\"base64\",\"media_type\":",
                        );
                        messages.push_str(&json::esc(&image.media_type));
                        // Validated base64: the alphabet is
                        // JSON-safe, so no escaping layer sits
                        // between here and the body.
                        messages.push_str(",\"data\":\"");
                        messages.push_str(&image.data_base64);
                        messages.push_str("\"}}");
                    }
                    messages.push(']');
                }
                messages.push('}');
                i += 1;
            }
            ChatRole::Assistant => {
                check_message_images(message, "anthropic")?;
                if !first {
                    messages.push(',');
                }
                first = false;
                turns += 1;
                messages.push_str("{\"role\":\"assistant\",\"content\":");
                if message.tool_calls.is_empty() {
                    messages.push_str(&json::esc(&message.content));
                } else {
                    messages.push('[');
                    let mut block_first = true;
                    if !message.content.is_empty() {
                        messages.push_str("{\"type\":\"text\",\"text\":");
                        messages.push_str(&json::esc(&message.content));
                        messages.push('}');
                        block_first = false;
                    }
                    for call in &message.tool_calls {
                        if !block_first {
                            messages.push(',');
                        }
                        block_first = false;
                        messages.push_str("{\"type\":\"tool_use\",\"id\":");
                        messages.push_str(&json::esc(&call.id));
                        messages.push_str(",\"name\":");
                        messages.push_str(&json::esc(&call.name));
                        messages.push_str(",\"input\":");
                        messages.push_str(&tool_arguments_object(call, "anthropic")?);
                        messages.push('}');
                    }
                    messages.push(']');
                }
                messages.push('}');
                i += 1;
            }
            ChatRole::Tool => {
                if !first {
                    messages.push(',');
                }
                first = false;
                turns += 1;
                messages.push_str("{\"role\":\"user\",\"content\":[");
                let mut block_first = true;
                while i < request.messages.len() && request.messages[i].role == ChatRole::Tool {
                    let result = &request.messages[i];
                    check_message_images(result, "anthropic")?;
                    if !block_first {
                        messages.push(',');
                    }
                    block_first = false;
                    messages.push_str("{\"type\":\"tool_result\",\"tool_use_id\":");
                    messages.push_str(&json::esc(
                        result.tool_call_id.as_deref().unwrap_or_default(),
                    ));
                    messages.push_str(",\"content\":");
                    messages.push_str(&json::esc(&result.content));
                    messages.push('}');
                    i += 1;
                }
                messages.push_str("]}");
            }
        }
    }
    messages.push(']');
    if turns == 0 {
        return Err(ProviderError::Protocol(
            "anthropic needs at least one user/assistant message".to_string(),
        ));
    }
    let mut out = String::from("{\"model\":");
    out.push_str(&json::esc(model));
    out.push_str(",\"max_tokens\":");
    out.push_str(&ANTHROPIC_DEFAULT_MAX_TOKENS.to_string());
    out.push_str(",\"stream\":true,\"system\":");
    out.push_str(&json::esc(&system));
    out.push_str(",\"messages\":");
    out.push_str(&messages);
    if !request.tools.is_empty() {
        out.push_str(",\"tools\":[");
        for (i, tool) in request.tools.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json::parse(tool.parameters_json.as_bytes()).map_err(|e| {
                ProviderError::Protocol(format!("bad tool schema for {:?}: {e}", tool.name))
            })?;
            out.push_str("{\"name\":");
            out.push_str(&json::esc(&tool.name));
            out.push_str(",\"description\":");
            out.push_str(&json::esc(&tool.description));
            out.push_str(",\"input_schema\":");
            out.push_str(&tool.parameters_json);
            out.push('}');
        }
        out.push(']');
    }
    if let Some(budget) = request.thinking.budget_tokens() {
        // The budget must stay below max_tokens; the clamp leaves
        // 1024 tokens of headroom for the answer.
        let budget = budget.min(ANTHROPIC_DEFAULT_MAX_TOKENS.saturating_sub(1024));
        out.push_str(",\"thinking\":{\"type\":\"enabled\",\"budget_tokens\":");
        out.push_str(&budget.to_string());
        out.push('}');
    }
    out.push('}');
    Ok(out)
}

/// Builds the Gemini `streamGenerateContent` body: assistant
/// calls render as `functionCall` parts on a `model` turn, and
/// each run of consecutive tool results renders as one user turn
/// of `functionResponse` parts named via the announced map.
fn gemini_body(request: &ChatRequest) -> Result<String, ProviderError> {
    let names = validate_tool_history(request, "gemini")?;
    let mut system = String::new();
    let mut contents = String::from("[");
    let mut first = true;
    let mut turns = 0usize;
    let mut i = 0usize;
    while i < request.messages.len() {
        let message = &request.messages[i];
        match message.role {
            ChatRole::System => {
                check_message_images(message, "gemini")?;
                if !system.is_empty() {
                    system.push('\n');
                }
                system.push_str(&message.content);
                i += 1;
            }
            ChatRole::User => {
                check_message_images(message, "gemini")?;
                if !first {
                    contents.push(',');
                }
                first = false;
                turns += 1;
                contents.push_str("{\"role\":\"user\",\"parts\":[{\"text\":");
                contents.push_str(&json::esc(&message.content));
                contents.push('}');
                for image in &message.images {
                    contents.push_str(",{\"inline_data\":{\"mime_type\":");
                    contents.push_str(&json::esc(&image.media_type));
                    // Validated base64: the alphabet is
                    // JSON-safe, so no escaping layer sits
                    // between here and the body.
                    contents.push_str(",\"data\":\"");
                    contents.push_str(&image.data_base64);
                    contents.push_str("\"}}");
                }
                contents.push_str("]}");
                i += 1;
            }
            ChatRole::Assistant => {
                check_message_images(message, "gemini")?;
                if !first {
                    contents.push(',');
                }
                first = false;
                turns += 1;
                contents.push_str("{\"role\":\"model\",\"parts\":[");
                let mut part_first = true;
                if !message.content.is_empty() || message.tool_calls.is_empty() {
                    contents.push_str("{\"text\":");
                    contents.push_str(&json::esc(&message.content));
                    contents.push('}');
                    part_first = false;
                }
                for call in &message.tool_calls {
                    if !part_first {
                        contents.push(',');
                    }
                    part_first = false;
                    contents.push_str("{\"functionCall\":{\"name\":");
                    contents.push_str(&json::esc(&call.name));
                    contents.push_str(",\"args\":");
                    contents.push_str(&tool_arguments_object(call, "gemini")?);
                    contents.push_str("}}");
                }
                contents.push_str("]}");
                i += 1;
            }
            ChatRole::Tool => {
                if !first {
                    contents.push(',');
                }
                first = false;
                turns += 1;
                contents.push_str("{\"role\":\"user\",\"parts\":[");
                let mut part_first = true;
                while i < request.messages.len() && request.messages[i].role == ChatRole::Tool {
                    let result = &request.messages[i];
                    check_message_images(result, "gemini")?;
                    if !part_first {
                        contents.push(',');
                    }
                    part_first = false;
                    let call_id = result.tool_call_id.as_deref().unwrap_or_default();
                    let name = names.get(call_id).copied().unwrap_or_default();
                    contents.push_str("{\"functionResponse\":{\"name\":");
                    contents.push_str(&json::esc(name));
                    contents.push_str(",\"response\":{\"result\":");
                    contents.push_str(&json::esc(&result.content));
                    contents.push_str("}}}");
                    i += 1;
                }
                contents.push_str("]}");
            }
        }
    }
    contents.push(']');
    if turns == 0 {
        return Err(ProviderError::Protocol(
            "gemini needs at least one user/model content".to_string(),
        ));
    }
    let mut out = String::from("{\"contents\":");
    out.push_str(&contents);
    if !system.is_empty() {
        out.push_str(",\"system_instruction\":{\"parts\":[{\"text\":");
        out.push_str(&json::esc(&system));
        out.push_str("}]}");
    }
    if !request.tools.is_empty() {
        out.push_str(",\"tools\":[{\"functionDeclarations\":[");
        for (i, tool) in request.tools.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            json::parse(tool.parameters_json.as_bytes()).map_err(|e| {
                ProviderError::Protocol(format!("bad tool schema for {:?}: {e}", tool.name))
            })?;
            out.push_str("{\"name\":");
            out.push_str(&json::esc(&tool.name));
            out.push_str(",\"description\":");
            out.push_str(&json::esc(&tool.description));
            out.push_str(",\"parameters\":");
            out.push_str(&tool.parameters_json);
            out.push('}');
        }
        out.push_str("]}]");
    }
    if let Some(budget) = request.thinking.budget_tokens() {
        out.push_str(",\"generationConfig\":{\"thinkingConfig\":{\"thinkingBudget\":");
        out.push_str(&budget.to_string());
        out.push_str("}}}");
    }
    out.push('}');
    Ok(out)
}

/// Builds the OpenAI `chat/completions` body. `stream: true` and
/// `stream_options.include_usage` are always on; caller-supplied
/// tool schemas are validated as JSON before embedding.
fn openai_body(model: &str, request: &ChatRequest) -> Result<String, ProviderError> {
    let mut out = String::from("{\"model\":");
    out.push_str(&json::esc(model));
    out.push_str(",\"stream\":true,\"stream_options\":{\"include_usage\":true},\"messages\":[");
    // Per-message placement checks cannot see a tool result whose id no
    // assistant turn announced, so the exact corruption that a second line
    // spliced into a paused chain produced (a `tool` message for a call the
    // model never saw) rendered successfully and was only rejected by the
    // remote provider. Correlation is checked here, before any byte is sent:
    // a tool message must answer a call in the assistant turn immediately
    // before it.
    let mut announced: Vec<&str> = Vec::new();
    for (i, message) in request.messages.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        // Follow-up history is placement-strict: correlation ids
        // ride tool messages only, echoed calls ride assistant
        // messages only. Anything else is a caller bug, loud
        // before any byte is sent.
        match message.role {
            ChatRole::Tool => {
                let Some(call_id) = message.tool_call_id.as_deref() else {
                    return Err(ProviderError::Protocol(
                        "openai tool message lacks tool_call_id".to_string(),
                    ));
                };
                check_wire_id(call_id, "openai")?;
                if !message.tool_calls.is_empty() {
                    return Err(ProviderError::Protocol(
                        "openai tool message must not carry tool_calls".to_string(),
                    ));
                }
                if !announced.contains(&call_id) {
                    return Err(ProviderError::Protocol(format!(
                        "openai tool message answers call {call_id:?}, which no assistant turn announced"
                    )));
                }
            }
            ChatRole::Assistant => {
                if message.tool_call_id.is_some() {
                    return Err(ProviderError::Protocol(
                        "openai assistant message must not carry tool_call_id".to_string(),
                    ));
                }
                announced.clear();
                for call in &message.tool_calls {
                    check_wire_call(call, "openai")?;
                    announced.push(call.id.as_str());
                }
            }
            ChatRole::System | ChatRole::User => {
                if message.tool_call_id.is_some() || !message.tool_calls.is_empty() {
                    return Err(ProviderError::Protocol(
                        "openai system/user message must not carry tool history".to_string(),
                    ));
                }
            }
        }
        out.push_str("{\"role\":");
        out.push_str(&json::esc(message.role.as_str()));
        out.push_str(",\"content\":");
        check_message_images(message, "openai")?;
        if message.images.is_empty() {
            out.push_str(&json::esc(&message.content));
        } else {
            out.push_str("[{\"type\":\"text\",\"text\":");
            out.push_str(&json::esc(&message.content));
            out.push('}');
            for image in &message.images {
                // Both halves are validated before this loop:
                // the allowlisted media type and base64 text
                // are JSON-safe alphabets, so no escaping
                // layer sits between here and the body.
                out.push_str(",{\"type\":\"image_url\",\"image_url\":{\"url\":\"data:");
                out.push_str(&image.media_type);
                out.push_str(";base64,");
                out.push_str(&image.data_base64);
                out.push_str("\"}}");
            }
            out.push(']');
        }
        if let Some(call_id) = message.tool_call_id.as_deref() {
            out.push_str(",\"tool_call_id\":");
            out.push_str(&json::esc(call_id));
        }
        if !message.tool_calls.is_empty() {
            out.push_str(",\"tool_calls\":[");
            for (j, call) in message.tool_calls.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push_str("{\"id\":");
                out.push_str(&json::esc(&call.id));
                out.push_str(",\"type\":\"function\",\"function\":{\"name\":");
                out.push_str(&json::esc(&call.name));
                out.push_str(",\"arguments\":");
                out.push_str(&json::esc(&call.arguments));
                out.push_str("}}");
            }
            out.push(']');
        }
        out.push('}');
    }
    out.push_str("],\"tools\":[");
    for (i, tool) in request.tools.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        // Validate before embedding verbatim: a broken schema is a
        // caller bug, reported before any byte is sent.
        json::parse(tool.parameters_json.as_bytes()).map_err(|e| {
            ProviderError::Protocol(format!("bad tool schema for {:?}: {e}", tool.name))
        })?;
        out.push_str("{\"type\":\"function\",\"function\":{\"name\":");
        out.push_str(&json::esc(&tool.name));
        out.push_str(",\"description\":");
        out.push_str(&json::esc(&tool.description));
        out.push_str(",\"parameters\":");
        out.push_str(&tool.parameters_json);
        out.push_str("}}");
    }
    if let Some(effort) = effort_name(model, request.thinking) {
        out.push_str(",\"reasoning_effort\":");
        out.push_str(&json::esc(effort));
    }
    out.push_str("]}");
    Ok(out)
}

/// OpenAI `data:` line → chunks (delta content, tool deltas,
/// finish reasons, usage). Shared with the adapter's old path.
///
/// Content deltas carry one hazard the other shapes do not: some
/// reasoning models (MiniMax M-series) stream their chain of
/// thought as inline `<think>...</think>` text inside
/// `delta.content` rather than as a separate reasoning channel.
/// That is reasoning, not answer text, and Wisp drops it —
/// statefully, since a tag can straddle two `data:` lines (see
/// [`SseStreamState::openai_in_think`]).
fn openai_chunks(
    state: &mut SseStreamState,
    line: &[u8],
    key: &str,
) -> Result<Vec<Chunk>, ProviderError> {
    if line.is_empty() || line[0] == b':' {
        return Ok(Vec::new());
    }
    let colon = match line.iter().position(|b| *b == b':') {
        Some(i) => i,
        None => return Ok(Vec::new()), // continuation/garbage: ignore
    };
    if &line[..colon] != b"data" {
        return Ok(Vec::new()); // event:/id:/retry:: forward-compat ignore
    }
    let payload = trim_sse(&line[colon + 1..]);
    if payload.is_empty() || payload == b"[DONE]" {
        return Ok(Vec::new()); // heartbeat / terminator handled upstream
    }
    let text = std::str::from_utf8(payload)
        .map_err(|_| ProviderError::Protocol("non-UTF8 SSE payload".to_string()))?;
    let value = json::parse(text.as_bytes())
        .map_err(|e| ProviderError::Protocol(format!("bad SSE JSON: {e}")))?;
    let mut chunks = Vec::new();
    if let Some(choice) = value.get("choices").and_then(|c| c.nth(0)) {
        if let Some(delta) = choice.get("delta") {
            if let Some(content) = delta.get("content").and_then(|c| c.as_str()) {
                let visible = strip_openai_think(state, content);
                if !visible.is_empty() {
                    chunks.push(Chunk::Text(visible));
                }
            }
            if let Some(raw_calls) = delta.get("tool_calls") {
                let calls = match raw_calls {
                    JVal::Null => &[][..],
                    JVal::Arr(calls) => calls.as_slice(),
                    _ => {
                        return Err(ProviderError::Protocol(
                            "openai tool_calls must be an array".to_string(),
                        ));
                    }
                };
                for call in calls {
                    if !matches!(call, JVal::Obj(_)) {
                        return Err(ProviderError::Protocol(
                            "openai tool-call delta must be an object".to_string(),
                        ));
                    }
                    let index = call.get("index").and_then(JVal::as_u64).ok_or_else(|| {
                        ProviderError::Protocol(
                            "openai tool-call delta requires a non-negative integer index"
                                .to_string(),
                        )
                    })?;
                    let index = u32::try_from(index).map_err(|_| {
                        ProviderError::Protocol("openai tool-call index exceeds u32".to_string())
                    })?;
                    let id = match call.get("id") {
                        None | Some(JVal::Null) => "",
                        Some(JVal::Str(value)) => value.as_str(),
                        Some(_) => {
                            return Err(ProviderError::Protocol(
                                "openai tool-call id must be a string".to_string(),
                            ));
                        }
                    };
                    let function = match call.get("function") {
                        None | Some(JVal::Null) => None,
                        Some(value @ JVal::Obj(_)) => Some(value),
                        Some(_) => {
                            return Err(ProviderError::Protocol(
                                "openai tool-call function must be an object".to_string(),
                            ));
                        }
                    };
                    let name = match function.and_then(|value| value.get("name")) {
                        None | Some(JVal::Null) => "",
                        Some(JVal::Str(value)) => value.as_str(),
                        Some(_) => {
                            return Err(ProviderError::Protocol(
                                "openai tool-call function name must be a string".to_string(),
                            ));
                        }
                    };
                    let arguments = match function.and_then(|value| value.get("arguments")) {
                        None | Some(JVal::Null) => "",
                        Some(JVal::Str(value)) => value.as_str(),
                        Some(_) => {
                            return Err(ProviderError::Protocol(
                                "openai tool-call function arguments must be a string".to_string(),
                            ));
                        }
                    };
                    chunks.push(Chunk::ToolCallDelta {
                        index,
                        id: id.to_string(),
                        name: name.to_string(),
                        arguments: arguments.to_string(),
                    });
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason") {
            if !matches!(reason, JVal::Null) {
                let reason = reason
                    .as_str()
                    .ok_or_else(|| ProviderError::Protocol("bad finish_reason".to_string()))?;
                // `content_filter` is billed too, and this `?`
                // discards `chunks`, so read the usage first.
                let line_usage = value.get("usage").and_then(|usage| {
                    if matches!(usage, JVal::Null) {
                        return None;
                    }
                    Some(Usage {
                        prompt_tokens: usage
                            .get("prompt_tokens")
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0),
                        completion_tokens: usage
                            .get("completion_tokens")
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0),
                        total_tokens: usage
                            .get("total_tokens")
                            .and_then(|n| n.as_u64())
                            .unwrap_or(0),
                        // OpenAI's cached count stays inside the
                        // prompt total until its inclusion semantics
                        // get conformance coverage (see `Usage`).
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    })
                });
                // A finish can end the stream with held-back
                // bytes that only looked like a split tag; the
                // text tail flushes before the finish (a held
                // partial think span does not — it is reasoning
                // that never closed).
                if let Some(tail) = flush_openai_think(state) {
                    chunks.push(Chunk::Text(tail));
                }
                chunks.push(Chunk::Finish(match reason {
                    "stop" => FinishReason::Stop,
                    "length" => FinishReason::Length,
                    "tool_calls" => FinishReason::ToolCalls,
                    // Documented safety verdict
                    // (`content_filter`) becomes `Refused`, not
                    // `Protocol`; only an undocumented
                    // reason is wire error.
                    other => return Err(openai_finish_reason_error(other, line_usage, key)),
                }));
            }
        }
    }
    if let Some(usage) = value.get("usage") {
        if !matches!(usage, JVal::Null) {
            chunks.push(Chunk::Usage(Usage {
                prompt_tokens: usage
                    .get("prompt_tokens")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0),
                completion_tokens: usage
                    .get("completion_tokens")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0),
                total_tokens: usage
                    .get("total_tokens")
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0),
                // OpenAI's cached count stays inside the prompt
                // total until its inclusion semantics get
                // conformance coverage (see `Usage`).
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            }));
        }
    }
    Ok(chunks)
}

/// The longest suffix of `text` that is a proper prefix of
/// `tag` — so a tag split across two chunks is held back and
/// never emitted as half a tag. `tag` is ASCII, so every hold
/// boundary is a char boundary.
fn partial_tag_suffix_len(text: &str, tag: &str) -> usize {
    let mut best = 0;
    for len in 1..tag.len() {
        if text.ends_with(&tag[..len]) && len > best {
            best = len;
        }
    }
    best
}

/// Pulls the visible answer text out of one OpenAI-shape content
/// fragment, dropping `<think>...</think>` spans. The state
/// carries the span across fragment boundaries, so a `<think>`
/// or `</think>` split at any byte is filtered rather than
/// mangled, and a split closer emits exactly the tail text that
/// follows it.
fn strip_openai_think(state: &mut SseStreamState, content: &str) -> String {
    let mut buf = std::mem::take(&mut state.openai_think_tail);
    buf.push_str(content);
    let mut out = String::new();
    let mut rest = buf.as_str();
    loop {
        if state.openai_in_think {
            match rest.find("</think>") {
                Some(pos) => {
                    rest = &rest[pos + "</think>".len()..];
                    state.openai_in_think = false;
                }
                None => {
                    let keep = partial_tag_suffix_len(rest, "</think>");
                    state.openai_think_tail = rest[rest.len() - keep..].to_string();
                    return out;
                }
            }
        } else {
            match rest.find("<think>") {
                Some(pos) => {
                    out.push_str(&rest[..pos]);
                    rest = &rest[pos + "<think>".len()..];
                    state.openai_in_think = true;
                }
                None => {
                    let keep = partial_tag_suffix_len(rest, "<think>");
                    out.push_str(&rest[..rest.len() - keep]);
                    state.openai_think_tail = rest[rest.len() - keep..].to_string();
                    return out;
                }
            }
        }
    }
}

/// The held-back tail for a `Finish`: literal text that only
/// resembled a split tag. Bytes held while inside a think span
/// are reasoning and are dropped, never flushed as answer text.
fn flush_openai_think(state: &mut SseStreamState) -> Option<String> {
    let tail = std::mem::take(&mut state.openai_think_tail);
    if state.openai_in_think || tail.is_empty() {
        None
    } else {
        Some(tail)
    }
}

/// SSE field value for `name:` lines (`event: message_stop` →
/// `"message_stop"`), trimmed; `None` for other lines.
fn sse_field<'a>(line: &'a [u8], name: &str) -> Option<&'a str> {
    let colon = line.iter().position(|b| *b == b':')?;
    if &line[..colon] != name.as_bytes() {
        return None;
    }
    std::str::from_utf8(trim_sse(&line[colon + 1..])).ok()
}

/// Raw payload of `data:` lines; `None` for other fields.
fn sse_data(line: &[u8]) -> Option<&[u8]> {
    let colon = line.iter().position(|b| *b == b':')?;
    if &line[..colon] != b"data" {
        return None;
    }
    Some(trim_sse(&line[colon + 1..]))
}

fn is_data(line: &[u8], payload: &str) -> bool {
    matches!(sse_data(line), Some(data) if data == payload.as_bytes())
}

/// Trims SSE field whitespace (space/tab) from both ends.
fn trim_sse(mut bytes: &[u8]) -> &[u8] {
    while matches!(bytes.first(), Some(b' ' | b'\t')) {
        bytes = &bytes[1..];
    }
    while matches!(bytes.last(), Some(b' ' | b'\t')) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

/// Token-safe diagnostic fragment for error strings: printable
/// ASCII kept, `"`/`\` neutralized, everything else a space, and any
/// credential the peer echoed redacted.
///
/// The credential funnel runs on the WHOLE text, before the cap
/// truncates it: a key longer than the cap would otherwise be cut
/// down to a shape the funnel no longer recognises. The shape half
/// catches the well-known vendor prefixes and the exact half compares
/// the configured key, which is the only comparison that sees an
/// opaque key — a self-hosted endpoint's token has no prefix to
/// recognise.
///
/// Before this filter, a peer string that reached a `Display` here
/// carried the credential the endpoint had been sent: an Anthropic
/// error frame's message, a refusal reason, and an unknown finish
/// reason all landed in the operator's terminal and in the session
/// journal. The HTTP body path already compared against the
/// configured key; the stream path did not.
fn sanitize(head: &str, key: &str) -> String {
    let redacted = crate::redact::redact_peer_text(head, key);
    let mut out = String::new();
    for ch in redacted.chars().take(64) {
        match ch {
            '"' => out.push('\''),
            '\\' => out.push('/'),
            c if c.is_ascii_graphic() || c == ' ' => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

/// Finish-reason classification for one shape.
///
/// Three age-old whitelists mapped every documented
/// blocked/filtered/refused finish reason to
/// `ProviderError::Protocol`, whose Display text ("provider
/// protocol: …") reads as a corrupted stream, and whose
/// `retryable` verdict is "deterministic, never retried".
/// A safety-filtered answer and a garbled SSE frame therefore
/// produced the same diagnostic and the same journal entry.
///
/// This helper splits the two outcomes apart: the documented
/// safety/content verdicts become
/// [`ProviderError::Refused`] (the provider's own token,
/// sanitized), and only a genuinely *undocumented* reason
/// stays `Protocol`. `retryable` still declines to retry a
/// `Refused` — the operator has to change the request, not
/// repeat it — but the caller can now tell "the provider
/// blocked this answer" from "the stream was garbled".
///
/// `refused` is the per-shape set of documented
/// blocked/filtered/refusal tokens; `other` is the raw reason
/// string. The returned `Display` text is the
/// operator-facing message.
fn finish_reason_error(
    refused: &[&str],
    other: &str,
    usage: Option<Usage>,
    key: &str,
) -> ProviderError {
    if refused.contains(&other) {
        // Carry the usage. A refusal is billed, and the `?` that
        // reports this error discards the chunk vector that held the
        // `Chunk::Usage` read from the same line — so without the field
        // the tokens were lost and cost reporting under-counted every
        // blocked answer.
        ProviderError::Refused {
            reason: sanitize(other, key),
            usage,
        }
    } else {
        ProviderError::Protocol(format!(
            "unknown reason {sanitized}",
            sanitized = sanitize(other, key)
        ))
    }
}

/// Anthropic documents `refusal` and `pause_turn` beyond the
/// three mapped reasons; both are safety/content verdicts, not
/// wire corruption, and land in `Refused`.
fn anthropic_finish_reason_error(reason: &str, usage: Option<Usage>, key: &str) -> ProviderError {
    finish_reason_error(&["refusal", "pause_turn"], reason, usage, key)
}

/// Gemini documents `SAFETY`, `RECITATION`,
/// `MALFORMED_FUNCTION_CALL`, `TOO_MANY_TOOL_CALLS`, and
/// `IMAGE_SAFETY` beyond the two mapped reasons; all are
/// blocked/refused outcomes, not wire corruption.
fn gemini_finish_reason_error(reason: &str, usage: Option<Usage>, key: &str) -> ProviderError {
    finish_reason_error(
        &[
            "SAFETY",
            "RECITATION",
            "MALFORMED_FUNCTION_CALL",
            "TOO_MANY_TOOL_CALLS",
            "IMAGE_SAFETY",
        ],
        reason,
        usage,
        key,
    )
}

/// OpenAI documents `content_filter` beyond the three mapped
/// reasons; it is a blocked answer, not wire corruption.
fn openai_finish_reason_error(reason: &str, usage: Option<Usage>, key: &str) -> ProviderError {
    finish_reason_error(&["content_filter"], reason, usage, key)
}
