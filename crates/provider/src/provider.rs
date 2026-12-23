//! Provider contracts: chat requests, stream chunks, finish reasons,
//! usage, errors, cancellation, and redacted configuration.
//!
//! The vocabulary is transport-neutral; `crate::openai` binds it to one
//! OpenAI-compatible SSE endpoint. Chunk kinds map 1:1 onto the agent
//! loop's event vocabulary (`Text` → text chunk, assembled
//! `ToolCallDelta`s → tool call, `Finish` → turn end).

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::thinking::ThinkingLevel;

/// Default idle-read deadline: a stream silent longer than this fails
/// with [`ProviderError::Timeout`].
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long one socket read may block before it hands control back to
/// the caller.
///
/// The read used to wait out the whole idle deadline, so a provider
/// that was silent froze the caller for as long as the deadline
/// allowed: no repaint, no keyboard, no stop. The read now waits this
/// long and yields — the idle deadline and the cancel flag stay in
/// the loop, so a quiet provider costs the caller a repaint, never a
/// frozen surface. The interval is the cadence Pi's loader ticks at,
/// so a frame that is working looks the way it does there.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(80);
/// Default connect/send deadline.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard ceiling for the idle-read deadline (operator choice beyond
/// this is clamped, never honored silently).
pub const MAX_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Message role in a chat request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

impl ChatRole {
    /// Wire token sent to the provider.
    pub fn as_str(self) -> &'static str {
        match self {
            ChatRole::System => "system",
            ChatRole::User => "user",
            ChatRole::Assistant => "assistant",
            ChatRole::Tool => "tool",
        }
    }
}

/// Render-time bound for echoed tool-call ids and names
/// (follow-up history re-validates what assembly admitted).
pub const MAX_WIRE_TOOL_ID_BYTES: usize = 128;
/// Render-time bound for echoed tool-call names.
pub const MAX_WIRE_TOOL_NAME_BYTES: usize = 128;
/// Render-time bound for echoed tool-call arguments.
pub const MAX_WIRE_TOOL_ARGUMENT_BYTES: usize = 64 << 10;
/// Cap on listed model ids (catalogs beyond this are truncated).
/// Single source of truth: the OpenAI parser, the shape parsers,
/// and the pricing overlay all share this bound.
pub const MAX_MODELS_LISTED: usize = 1024;

/// One provider-issued tool call echoed back in follow-up
/// history (assistant `tool_calls` array).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireToolCall {
    /// Provider-issued call id, preserved verbatim.
    pub id: String,
    /// Function name the provider called.
    pub name: String,
    /// Raw `arguments` JSON the provider sent.
    pub arguments: String,
}

/// One image riding a chat message, ready for the wire.
///
/// The payload is base64 text, not bytes: the CLI encodes the
/// stored file (via `eve_core`'s encoder) and the shapes embed
/// the string verbatim. Base64's alphabet is JSON-safe, so no
/// escaping layer sits between here and the request body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatImage {
    /// Media type, one of the [`crate::images::IMAGE_MEDIA_TYPES`].
    pub media_type: String,
    /// The file's bytes as standard base64 (`=` padded).
    pub data_base64: String,
}

/// One message in a chat request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    /// Role token.
    pub role: ChatRole,
    /// UTF-8 text content.
    pub content: String,
    /// Tool-result correlation: set on `Tool` role only.
    pub tool_call_id: Option<String>,
    /// Assistant-originated calls echoed in follow-up history.
    pub tool_calls: Vec<WireToolCall>,
    /// Images attached to the turn. Empty everywhere except the
    /// user's current message: history never re-sends bytes, and
    /// a non-user role carrying images is a caller bug the wire
    /// builders refuse. Empty renders byte-identical bodies to a
    /// request without images.
    pub images: Vec<ChatImage>,
}

/// A callable tool advertised to the provider. `parameters_json` is
/// embedded verbatim and must be valid JSON (checked at send time).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDef {
    /// Function name.
    pub name: String,
    /// Human description.
    pub description: String,
    /// JSON Schema object, serialized.
    pub parameters_json: String,
}

/// A chat request bound for one model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatRequest {
    /// Provider-side model id (non-empty).
    pub model: String,
    /// Conversation prefix, oldest first.
    pub messages: Vec<ChatMessage>,
    /// Tools the model may call (empty = none advertised).
    pub tools: Vec<ToolDef>,
    /// Thinking level for the turn. [`ThinkingLevel::Off`] sends
    /// exactly the bytes a request without thinking sends; any other
    /// level renders the shape's thinking parameter, and is refused
    /// for a model that does not take one.
    pub thinking: ThinkingLevel,
}

/// One streamed chunk. Tool calls arrive as per-index deltas and are
/// assembled by the caller (the agent loop in M1); the adapter never
/// invents argument bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chunk {
    /// `delta.content` text fragment.
    Text(String),
    /// One `delta.tool_calls[]` fragment.
    ToolCallDelta {
        /// Stream index the fragments accumulate under.
        index: u32,
        /// Call id fragment (first fragment carries it).
        id: String,
        /// Function name fragment.
        name: String,
        /// Raw `arguments` JSON fragment.
        arguments: String,
    },
    /// Billing counters reported by the provider.
    Usage(Usage),
    /// `finish_reason` translated; also the stream's return value.
    Finish(FinishReason),
}

/// What the provider hands back while a turn is live.
///
/// One sink, not two closures: the caller has to act on a chunk and
/// on a yield with the same borrow, and two closures over one `&mut`
/// capture cannot both hold it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderEvent {
    /// One streamed chunk.
    Chunk(Chunk),
    /// The provider is quiet and the read yielded.
    ///
    /// The socket read waits a short poll interval and then hands
    /// control back, so a silent provider cannot freeze the caller:
    /// the surface repaints, the keyboard is read, and the cancel
    /// flag is still checked on every poll. The turn is still live —
    /// this is not a finish.
    Heartbeat,
}

/// Why the provider stopped generating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishReason {
    /// Natural end (`stop`).
    Stop,
    /// Token limit (`length`).
    Length,
    /// Tool calls emitted (`tool_calls`).
    ToolCalls,
}

/// Billing counters. Missing fields decode as zero, never an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    /// Fresh prompt tokens consumed, excluding cache below. Only the
    /// Anthropic path populates the cache split today: its wire
    /// reports `input_tokens` apart from the cache fields, so the
    /// split cannot double-count. OpenAI and Gemini report their
    /// cached tokens inside the prompt count, and Wisp carries that
    /// count whole until their inclusion semantics get conformance
    /// coverage of their own.
    pub prompt_tokens: u64,
    /// Completion tokens generated.
    pub completion_tokens: u64,
    /// Provider-reported total (not recomputed).
    pub total_tokens: u64,
    /// Prompt tokens served from the provider's cache (Anthropic
    /// `cache_read_input_tokens`).
    pub cache_read_tokens: u64,
    /// Prompt tokens written to the provider's cache (Anthropic
    /// `cache_creation_input_tokens`).
    pub cache_write_tokens: u64,
}

/// Cooperative cancellation flag. Cloneable across threads; the read
/// loop checks it after every chunk delivery and every read, and a
/// set flag reports [`ProviderError::Cancelled`] even when the
/// `[DONE]` tail is already buffered (cancel wins all ties).
#[derive(Debug, Clone)]
pub struct CancelFlag {
    flag: Arc<AtomicBool>,
    external: Option<Arc<AtomicBool>>,
}

impl CancelFlag {
    /// New unset flag.
    pub fn new() -> Self {
        CancelFlag {
            flag: Arc::new(AtomicBool::new(false)),
            external: None,
        }
    }

    /// Observe a process stop latch alongside ordinary per-turn cancellation.
    /// Resetting the turn does not clear the process latch.
    pub fn with_external_stop(stop: Arc<AtomicBool>) -> Self {
        Self {
            external: Some(stop),
            ..Self::new()
        }
    }

    /// Set the flag (idempotent).
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    /// Clears a flag that has already been accounted for.
    ///
    /// A cancel belongs to the round it stopped, not to the session: the
    /// flag is a latch, so a session cancelled once would fail every later
    /// turn at its first read. Only valid between turns -- clearing it
    /// while a round is in flight would resurrect a cancelled one.
    pub fn reset(&self) {
        self.flag.store(false, Ordering::SeqCst);
    }

    /// True once [`CancelFlag::cancel`] ran.
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
            || self
                .external
                .as_ref()
                .is_some_and(|stop| stop.load(Ordering::SeqCst))
    }
}

impl Default for CancelFlag {
    fn default() -> Self {
        CancelFlag::new()
    }
}

/// Provider failure taxonomy. Error strings carry token-safe heads
/// only — never request bodies, never credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderError {
    /// TCP/connect/IO failure with a sanitized head.
    Transport(String),
    /// Connect, send, or idle-read deadline exceeded.
    Timeout,
    /// Non-2xx status with a bounded, sanitized body head.
    Status {
        /// HTTP status code.
        code: u16,
        /// Bounded body head (token-safe).
        head: String,
    },
    /// Bad status line/headers/JSON/SSE framing, unknown finish
    /// reason, oversize line or body. A well-formed peer that
    /// misbehaves is a content verdict: never retried. (Truncation
    /// — EOF without `[DONE]` — is `Transport`, not this.) A stream
    /// that ends without declaring a finish reason is not a framing
    /// verdict either: it is a clean `Stop` when the turn delivered
    /// content, and truncation (`Transport`) when it did not. An
    /// *undocumented* finish reason lands here; a documented blocked,
    /// filtered, or refused one lands in [`ProviderError::Refused`].
    Protocol(String),
    /// The provider refused, filtered, or blocked the answer:
    /// a documented safety/content verdict, not corrupt wire.
    /// Carries the provider's own reason token
    /// (`SAFETY`, `content_filter`, `refusal`, …), sanitized.
    /// Distinct from `Protocol` so the caller can say "the
    /// provider blocked this answer" instead of "the stream
    /// was garbled"; still never retried (retrying the same
    /// blocked request cannot succeed — the operator has to
    /// change it).
    ///
    /// Carries `usage` because a refusal is still BILLED. Some
    /// providers report usage on the refusal event; Anthropic reports
    /// prompt/cache usage on `message_start` and completion usage on
    /// `message_delta`. The adapter preserves that cumulative usage,
    /// and the turn assembler merges usage chunks received before the
    /// error (which would otherwise be discarded). `None` means the
    /// provider reported no usage, distinct from reported zero tokens.
    Refused {
        /// The provider's own reason token (`SAFETY`, `refusal`, …),
        /// sanitized.
        reason: String,
        /// Tokens the provider billed for this refused answer.
        usage: Option<Usage>,
    },
    /// Cancel flag observed mid-stream. The caller decides whether
    /// to retry; the adapter never retries on its own.
    Cancelled,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProviderError::Transport(head) => write!(f, "provider transport: {head}"),
            ProviderError::Timeout => write!(f, "provider timeout"),
            ProviderError::Status { code, head } => {
                write!(f, "provider status {code}: {head}")
            }
            ProviderError::Protocol(detail) => write!(f, "provider protocol: {detail}"),
            ProviderError::Refused { reason, .. } => {
                write!(f, "provider refused or filtered the answer: {reason}")
            }
            ProviderError::Cancelled => write!(f, "provider cancelled"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// Adapter configuration. The key is redacted in `Debug` by
/// construction and touches only the `Authorization` header bytes
/// built at send time; `Display` is deliberately absent so no
/// logging path can print the config wholesale.
#[derive(Clone)]
pub struct ProviderConfig {
    /// `http://` loopback-or-operator URL, or `https://` upgraded
    /// with the vendored rustls stack (see `openai.rs`).
    pub base_url: String,
    /// Bearer credential (redacted everywhere but the header).
    pub api_key: String,
    /// Default model id when the request leaves it to config.
    pub model: String,
    /// Connect/send deadline.
    pub connect_timeout: Duration,
    /// Idle-read deadline (clamped to [`MAX_IDLE_TIMEOUT`]).
    pub idle_timeout: Duration,
}

/// The config model that means "the request names the model".
///
/// A [`ProviderConfig`] carries a fallback model for a request that
/// leaves the model to the config. Every WISP path names the model on
/// the request, so the fallback only ever reaches a provider if a
/// request forgets it — and a fallback that looks like a real model id
/// turns that mistake into a provider answering for the wrong model
/// (or for a model named after the provider). This marker says "no
/// fallback model" instead, and it is not a name any provider has.
pub const UNSET_MODEL: &str = "unset";

impl ProviderConfig {
    /// Config with default timeouts.
    pub fn new(base_url: &str, api_key: &str, model: &str) -> Self {
        ProviderConfig {
            base_url: base_url.to_string(),
            api_key: api_key.to_string(),
            model: model.to_string(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
        }
    }

    /// One-line summary safe for logs (no key material).
    pub fn redacted_summary(&self) -> String {
        format!(
            "base_url={} model={} api_key=<redacted>",
            self.base_url, self.model
        )
    }
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("base_url", &self.base_url)
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .field("connect_timeout", &self.connect_timeout)
            .field("idle_timeout", &self.idle_timeout)
            .finish()
    }
}
