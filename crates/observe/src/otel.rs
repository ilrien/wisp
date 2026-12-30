//! Opt-in OpenTelemetry trace export (`docs/design/otel-instrumentation-v0.md`).
//!
//! Records spans from the closed hooks-v1 fact vocabulary (plus the
//! memory receipts' own operation kinds) and encodes them as OTLP/HTTP
//! JSON. Disabled unless an OTLP endpoint environment variable is set;
//! a disabled recorder opens no socket and holds no spans. Export is
//! bounded and fail-open: an unreachable endpoint never changes a turn
//! or session outcome — the failure is counted and the batch dropped.

use std::collections::BTreeMap;

use provider::esc;

/// Spans per OTLP POST.
pub const MAX_BATCH_SPANS: usize = 128;
/// Pending spans held before the oldest is dropped.
pub const MAX_PENDING_SPANS: usize = 1024;
/// Attributes one span may carry.
pub const MAX_ATTRIBUTES: usize = 64;
/// Attribute key byte bound.
pub const MAX_KEY_BYTES: usize = 64;
/// Attribute string value byte bound.
pub const MAX_VALUE_BYTES: usize = 256;
/// Headers one export request may carry.
pub const MAX_HEADERS: usize = 32;
/// Service name reported in the OTLP resource.
pub const SERVICE_NAME: &str = "wisp";

/// Head sampling decision, applied when a session's trace is minted.
#[derive(Debug, Clone, PartialEq)]
pub enum Sampler {
    AlwaysOn,
    AlwaysOff,
    TraceIdRatio(f64),
}

impl Sampler {
    /// Whether a trace with `trace_id` is kept.
    pub fn keeps(&self, trace_id: &TraceId) -> bool {
        match self {
            Sampler::AlwaysOn => true,
            Sampler::AlwaysOff => false,
            Sampler::TraceIdRatio(ratio) => {
                if *ratio <= 0.0 {
                    return false;
                }
                if *ratio >= 1.0 {
                    return true;
                }
                let low = u64::from_be_bytes(trace_id.0[8..16].try_into().unwrap_or([0; 8]));
                (low as f64) / (u64::MAX as f64) < *ratio
            }
        }
    }
}

/// Resolved OTLP/HTTP JSON configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct OtelConfig {
    pub endpoint: String,
    pub headers: Vec<(String, String)>,
    pub sampler: Sampler,
}

impl OtelConfig {
    /// Reads the documented `OTEL_*` environment variables. Returns
    /// `None` when no endpoint is configured (the default: off).
    pub fn from_env() -> Option<Self> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Lookup-seam form for offline tests.
    pub fn from_lookup(mut lookup: impl FnMut(&str) -> Option<String>) -> Option<Self> {
        let mut read = |name: &str| -> Option<String> {
            lookup(name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let traces_protocol = read("OTEL_EXPORTER_OTLP_TRACES_PROTOCOL");
        let base_protocol = read("OTEL_EXPORTER_OTLP_PROTOCOL");
        let protocol = traces_protocol.or(base_protocol);
        if let Some(protocol) = protocol {
            let protocol = protocol.to_ascii_lowercase();
            if protocol == "grpc" || protocol == "http/protobuf" {
                return None;
            }
        }
        let traces = read("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT");
        let base = read("OTEL_EXPORTER_OTLP_ENDPOINT");
        let endpoint = match (traces, base) {
            (Some(endpoint), _) => endpoint,
            (None, Some(base)) => format!("{}/v1/traces", base.trim_end_matches('/')),
            (None, None) => return None,
        };
        let base_headers = read("OTEL_EXPORTER_OTLP_HEADERS");
        let traces_headers = read("OTEL_EXPORTER_OTLP_TRACES_HEADERS");
        let mut headers = parse_headers(base_headers.as_deref());
        for (key, value) in parse_headers(traces_headers.as_deref()) {
            headers.retain(|(name, _)| !name.eq_ignore_ascii_case(&key));
            headers.push((key, value));
        }
        let sampler_name = read("OTEL_TRACES_SAMPLER");
        let sampler_arg = read("OTEL_TRACES_SAMPLER_ARG");
        let sampler = parse_sampler(sampler_name.as_deref(), sampler_arg.as_deref());
        Some(Self {
            endpoint,
            headers,
            sampler,
        })
    }
}

fn parse_headers(raw: Option<&str>) -> Vec<(String, String)> {
    let Some(raw) = raw else {
        return Vec::new();
    };
    let mut headers = Vec::new();
    for entry in raw.split(',') {
        if headers.len() >= MAX_HEADERS {
            break;
        }
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if key.is_empty()
            || key.len() > MAX_KEY_BYTES
            || value.len() > MAX_VALUE_BYTES
            || key.contains(['\r', '\n'])
            || value.contains(['\r', '\n'])
        {
            continue;
        }
        headers.push((key.to_string(), value.to_string()));
    }
    headers
}

fn parse_sampler(name: Option<&str>, arg: Option<&str>) -> Sampler {
    match name.map(|value| value.to_ascii_lowercase()).as_deref() {
        Some("always_off") => Sampler::AlwaysOff,
        Some("traceidratio") => {
            let ratio = arg
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|value| value.is_finite())
                .unwrap_or(1.0)
                .clamp(0.0, 1.0);
            if ratio <= 0.0 {
                Sampler::AlwaysOff
            } else if ratio >= 1.0 {
                Sampler::AlwaysOn
            } else {
                Sampler::TraceIdRatio(ratio)
            }
        }
        _ => Sampler::AlwaysOn,
    }
}

/// 128-bit trace id, emitted as 32 lowercase hex characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TraceId(pub [u8; 16]);

impl TraceId {
    pub fn hex(self) -> String {
        let mut out = String::with_capacity(32);
        for byte in self.0 {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }
}

/// 64-bit span id, emitted as 16 lowercase hex characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanId(pub [u8; 8]);

impl SpanId {
    pub fn hex(self) -> String {
        let mut out = String::with_capacity(16);
        for byte in self.0 {
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }
}

fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[derive(Debug)]
struct IdMint {
    counter: u64,
}

impl IdMint {
    fn new() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos() as u64)
            .unwrap_or(0);
        Self {
            counter: nanos ^ (u64::from(std::process::id()) << 32) ^ 0xA5A5_5A5A_1234_5678,
        }
    }

    fn next_u64(&mut self) -> u64 {
        self.counter = self.counter.wrapping_add(1);
        splitmix64(self.counter)
    }

    fn trace_id(&mut self) -> TraceId {
        let high = self.next_u64();
        let low = self.next_u64();
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&high.to_be_bytes());
        bytes[8..].copy_from_slice(&low.to_be_bytes());
        if bytes.iter().all(|byte| *byte == 0) {
            bytes[15] = 1;
        }
        TraceId(bytes)
    }

    fn span_id(&mut self) -> SpanId {
        let mut bytes = self.next_u64().to_be_bytes();
        if bytes.iter().all(|byte| *byte == 0) {
            bytes[7] = 1;
        }
        SpanId(bytes)
    }
}

/// One OTLP attribute value (the JSON encoder writes the matching
/// `stringValue` / `intValue` / `boolValue` member).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttrValue {
    Str(String),
    Int(i64),
    Bool(bool),
}

/// One finished span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    pub trace_id: TraceId,
    pub span_id: SpanId,
    pub parent_span_id: Option<SpanId>,
    pub name: String,
    pub start_ns: u64,
    pub end_ns: u64,
    pub attributes: Vec<(String, AttrValue)>,
    pub error: bool,
    pub status_message: Option<String>,
}

impl Span {
    fn push_attr(&mut self, key: &str, value: AttrValue) {
        if self.attributes.len() >= MAX_ATTRIBUTES {
            return;
        }
        let value = match value {
            AttrValue::Str(text) => AttrValue::Str(clamp(&text, MAX_VALUE_BYTES)),
            other => other,
        };
        self.attributes.push((clamp(key, MAX_KEY_BYTES), value));
    }

    fn add_string(&mut self, key: &str, value: impl AsRef<str>) {
        self.push_attr(key, AttrValue::Str(value.as_ref().to_string()));
    }
}

fn clamp(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// One lifecycle fact in the hooks-v1 vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact<'a> {
    pub name: &'a str,
    pub session: &'a str,
    pub channel: Option<&'a str>,
    pub fields: &'a [(String, String)],
}

impl<'a> Fact<'a> {
    pub fn field(&self, key: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }
}

/// One memory receipt operation (`eve/memory-receipt-v0` kinds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryOp<'a> {
    pub session: &'a str,
    pub phase: &'a str,
    pub slot: Option<&'a str>,
    pub outcome: &'a str,
}

/// Result of one export attempt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportStats {
    pub batches: usize,
    pub spans_sent: usize,
    pub spans_failed: usize,
    pub spans_dropped: u64,
}

/// The HTTP sender seam. An HTTP 2xx is success; any other status or an
/// error is a failed batch.
pub trait Poster {
    fn post(&self, endpoint: &str, headers: &[(String, String)], body: &str)
        -> Result<u16, String>;
}

#[derive(Debug)]
enum OpenKind {
    Session,
    Turn {
        turn: Option<String>,
    },
    Tool {
        tool: Option<String>,
        call: Option<String>,
    },
    Channel,
}

#[derive(Debug)]
struct OpenSpan {
    session: String,
    kind: OpenKind,
    span: Span,
}

/// The recorder: maps facts to spans, holds open spans, and buffers
/// finished spans for export.
#[derive(Debug)]
pub struct Recorder {
    config: Option<OtelConfig>,
    mint: IdMint,
    traces: BTreeMap<String, Option<TraceId>>,
    open: Vec<OpenSpan>,
    pending: Vec<Span>,
    dropped: u64,
}

impl Recorder {
    /// A recorder that records nothing (the default).
    pub fn disabled() -> Self {
        Self {
            config: None,
            mint: IdMint::new(),
            traces: BTreeMap::new(),
            open: Vec::new(),
            pending: Vec::new(),
            dropped: 0,
        }
    }

    /// A recorder driven by `OTEL_*` environment configuration.
    pub fn from_env() -> Self {
        match OtelConfig::from_env() {
            Some(config) => Self::with_config(config),
            None => Self::disabled(),
        }
    }

    /// A recorder with an explicit configuration.
    pub fn with_config(config: OtelConfig) -> Self {
        Self {
            config: Some(config),
            mint: IdMint::new(),
            traces: BTreeMap::new(),
            open: Vec::new(),
            pending: Vec::new(),
            dropped: 0,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.config.is_some()
    }

    pub fn config(&self) -> Option<&OtelConfig> {
        self.config.as_ref()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    fn ensure_trace(&mut self, session: &str) -> Option<TraceId> {
        if let Some(entry) = self.traces.get(session) {
            return *entry;
        }
        let trace = match &self.config {
            Some(config) => {
                let trace = self.mint.trace_id();
                if config.sampler.keeps(&trace) {
                    Some(trace)
                } else {
                    None
                }
            }
            None => None,
        };
        self.traces.insert(session.to_string(), trace);
        trace
    }

    fn current_parent(&self, session: &str) -> Option<SpanId> {
        self.open
            .iter()
            .rev()
            .find(|open| open.session == session && matches!(open.kind, OpenKind::Turn { .. }))
            .or_else(|| {
                self.open
                    .iter()
                    .rev()
                    .find(|open| open.session == session && matches!(open.kind, OpenKind::Session))
            })
            .map(|open| open.span.span_id)
    }

    fn open_span(
        &mut self,
        session: &str,
        name: &str,
        kind: OpenKind,
        parent: Option<SpanId>,
        now_ns: u64,
    ) -> Option<usize> {
        let trace_id = self.ensure_trace(session)?;
        let span_id = self.mint.span_id();
        let span = Span {
            trace_id,
            span_id,
            parent_span_id: parent,
            name: name.to_string(),
            start_ns: now_ns,
            end_ns: now_ns,
            attributes: Vec::new(),
            error: false,
            status_message: None,
        };
        self.open.push(OpenSpan {
            session: session.to_string(),
            kind,
            span,
        });
        Some(self.open.len() - 1)
    }

    fn push_finished(&mut self, span: Span) {
        if self.pending.len() >= MAX_PENDING_SPANS {
            self.pending.remove(0);
            self.dropped += 1;
        }
        self.pending.push(span);
    }

    fn close_index(&mut self, index: usize, now_ns: u64) -> Span {
        let mut open = self.open.remove(index);
        open.span.end_ns = now_ns.max(open.span.start_ns);
        open.span
    }

    fn close_matching(
        &mut self,
        session: &str,
        predicate: impl Fn(&OpenKind) -> bool,
        now_ns: u64,
        update: impl FnOnce(&mut Span),
    ) -> bool {
        let Some(index) = self
            .open
            .iter()
            .rposition(|open| open.session == session && predicate(&open.kind))
        else {
            return false;
        };
        let mut span = self.close_index(index, now_ns);
        update(&mut span);
        self.push_finished(span);
        true
    }

    fn emit_point(
        &mut self,
        session: &str,
        name: &str,
        now_ns: u64,
        update: impl FnOnce(&mut Span),
    ) {
        let parent = self.current_parent(session);
        let Some(index) = self.open_span(session, name, OpenKind::Channel, parent, now_ns) else {
            return;
        };
        let mut span = self.close_index(index, now_ns);
        update(&mut span);
        self.push_finished(span);
    }

    /// Records one hooks-v1 fact at `now_ns` (Unix epoch nanoseconds).
    pub fn on_fact(&mut self, fact: &Fact<'_>, now_ns: u64) {
        if !self.is_enabled() {
            return;
        }
        match fact.name {
            "session_started" => {
                let Some(index) = self.open_span(
                    fact.session,
                    "wisp.session",
                    OpenKind::Session,
                    None,
                    now_ns,
                ) else {
                    return;
                };
                self.open[index].span.add_string("session.id", fact.session);
            }
            "session_finished" => {
                let outcome = fact.field("outcome").unwrap_or("completed");
                let failed = outcome == "failed";
                self.close_matching(
                    fact.session,
                    |kind| matches!(kind, OpenKind::Session),
                    now_ns,
                    |span| {
                        span.add_string("outcome", outcome);
                        span.error = failed;
                        if failed {
                            span.status_message = Some(clamp(outcome, MAX_VALUE_BYTES));
                        }
                    },
                );
            }
            "turn_started" => {
                let turn = fact.field("turn").map(str::to_string);
                let parent = self.current_parent(fact.session);
                let Some(index) = self.open_span(
                    fact.session,
                    "wisp.turn",
                    OpenKind::Turn { turn: turn.clone() },
                    parent,
                    now_ns,
                ) else {
                    return;
                };
                let span = &mut self.open[index].span;
                span.add_string("session.id", fact.session);
                match turn.as_deref().and_then(|value| value.parse::<i64>().ok()) {
                    Some(number) => span.push_attr("turn.number", AttrValue::Int(number)),
                    None => span.add_string("turn.number", turn.unwrap_or_default()),
                }
            }
            "turn_completed" => {
                let turn = fact.field("turn").map(str::to_string);
                let outcome = fact.field("outcome").unwrap_or("completed");
                let failed = outcome == "failed";
                self.close_matching(
                    fact.session,
                    |kind| match kind {
                        OpenKind::Turn { turn: open } => match (&turn, open) {
                            (Some(want), Some(have)) => want == have,
                            _ => true,
                        },
                        _ => false,
                    },
                    now_ns,
                    |span| {
                        span.add_string("outcome", outcome);
                        span.error = failed;
                        if failed {
                            span.status_message = Some(clamp(outcome, MAX_VALUE_BYTES));
                        }
                    },
                );
            }
            "call_admitted" => {
                let tool = fact.field("tool").map(str::to_string);
                let call = fact.field("call").map(str::to_string);
                let parent = self.current_parent(fact.session);
                let Some(index) = self.open_span(
                    fact.session,
                    "wisp.tool_call",
                    OpenKind::Tool {
                        tool: tool.clone(),
                        call: call.clone(),
                    },
                    parent,
                    now_ns,
                ) else {
                    return;
                };
                let span = &mut self.open[index].span;
                span.add_string("session.id", fact.session);
                if let Some(tool) = tool {
                    span.add_string("tool.name", tool);
                }
                if let Some(call) = call {
                    span.add_string("tool.call_id", call);
                }
            }
            "call_settled" | "tool_completed" => {
                let call = fact.field("call").map(str::to_string);
                let tool = fact.field("tool").map(str::to_string);
                let (outcome, ok) = tool_outcome(fact);
                let supplied_duration = fact
                    .field("duration_ms")
                    .or_else(|| fact.field("took_ms"))
                    .and_then(|raw| raw.parse::<i64>().ok());
                self.close_matching(
                    fact.session,
                    |kind| match kind {
                        OpenKind::Tool {
                            tool: open_tool,
                            call: open_call,
                        } => {
                            if let Some(want) = &call {
                                open_call.as_deref() == Some(want.as_str())
                            } else if let Some(want) = &tool {
                                open_tool.as_deref() == Some(want.as_str())
                            } else {
                                true
                            }
                        }
                        _ => false,
                    },
                    now_ns,
                    |span| {
                        let duration = supplied_duration.unwrap_or_else(|| {
                            (span.end_ns.saturating_sub(span.start_ns) / 1_000_000) as i64
                        });
                        span.add_string("outcome", &outcome);
                        span.push_attr("duration_ms", AttrValue::Int(duration));
                        span.push_attr("ok", AttrValue::Bool(ok));
                        span.error = !ok;
                        if !ok {
                            span.status_message = Some(clamp(&outcome, MAX_VALUE_BYTES));
                        }
                    },
                );
            }
            "run_fact_approval" => {
                let kind =
                    approval_kind(fact.field("kind").or_else(|| fact.field("approval_kind")));
                let tool = fact.field("tool").unwrap_or_default().to_string();
                let decision = fact.field("decision").unwrap_or_default().to_string();
                let scope = fact.field("scope").unwrap_or_default().to_string();
                self.emit_point(fact.session, "wisp.approval", now_ns, |span| {
                    span.add_string("session.id", fact.session);
                    span.add_string("approval.kind", &kind);
                    if !tool.is_empty() {
                        span.add_string("tool.name", &tool);
                    }
                    if !decision.is_empty() {
                        span.add_string("approval.decision", &decision);
                    }
                    if !scope.is_empty() {
                        span.add_string("approval.scope", &scope);
                    }
                });
            }
            "channel_turn" => {
                let parent = self.current_parent(fact.session);
                let Some(index) = self.open_span(
                    fact.session,
                    "wisp.channel",
                    OpenKind::Channel,
                    parent,
                    now_ns,
                ) else {
                    return;
                };
                let conversation = fact.channel.unwrap_or_default().to_string();
                let receipt = fact.field("receipt").unwrap_or_default().to_string();
                let span = &mut self.open[index].span;
                span.add_string("session.id", fact.session);
                if !conversation.is_empty() {
                    span.add_string("channel.conversation", &conversation);
                }
                if !receipt.is_empty() {
                    span.add_string("channel.receipt", &receipt);
                }
            }
            "channel_reply" => {
                let route = fact.field("route").unwrap_or_default().to_string();
                self.close_matching(
                    fact.session,
                    |kind| matches!(kind, OpenKind::Channel),
                    now_ns,
                    |span| {
                        if !route.is_empty() {
                            span.add_string("channel.route", &route);
                        }
                    },
                );
            }
            "channel_decision" => {
                let conversation = fact.channel.unwrap_or_default().to_string();
                let qid = fact.field("qid").unwrap_or_default().to_string();
                let allow = fact.field("allow").is_some_and(|value| value == "1");
                let receipt = fact.field("receipt").unwrap_or_default().to_string();
                self.emit_point(fact.session, "wisp.channel_decision", now_ns, |span| {
                    span.add_string("session.id", fact.session);
                    if !conversation.is_empty() {
                        span.add_string("channel.conversation", &conversation);
                    }
                    if !qid.is_empty() {
                        span.add_string("channel.qid", &qid);
                    }
                    span.push_attr("channel.allow", AttrValue::Bool(allow));
                    if !receipt.is_empty() {
                        span.add_string("channel.receipt", &receipt);
                    }
                });
            }
            _ => {}
        }
    }

    /// Records one memory receipt operation as a point span.
    pub fn on_memory(&mut self, op: &MemoryOp<'_>, now_ns: u64) {
        if !self.is_enabled() {
            return;
        }
        let phase = match op.phase {
            "recall" | "capture" | "tool" => op.phase,
            _ => "other",
        };
        let slot = op.slot.map(str::to_string);
        self.emit_point(op.session, "wisp.memory", now_ns, |span| {
            span.add_string("session.id", op.session);
            span.add_string("memory.phase", phase);
            if let Some(slot) = slot {
                span.add_string("memory.slot", &slot);
            }
            span.add_string("outcome", op.outcome);
        });
    }

    /// Sends buffered spans through `poster` in bounded batches. Never
    /// fails the caller: transport errors and non-2xx statuses count as
    /// failed spans and the batch is dropped without retry.
    pub fn export(&mut self, poster: &dyn Poster) -> ExportStats {
        let mut stats = ExportStats {
            spans_dropped: self.dropped,
            ..ExportStats::default()
        };
        self.dropped = 0;
        let Some(config) = self.config.clone() else {
            self.pending.clear();
            return stats;
        };
        let spans: Vec<Span> = self.pending.drain(..).collect();
        for chunk in spans.chunks(MAX_BATCH_SPANS) {
            stats.batches += 1;
            let body = encode_request(chunk);
            match poster.post(&config.endpoint, &config.headers, &body) {
                Ok(status) if (200..300).contains(&status) => stats.spans_sent += chunk.len(),
                _ => stats.spans_failed += chunk.len(),
            }
        }
        stats
    }
}

fn tool_outcome(fact: &Fact<'_>) -> (String, bool) {
    if fact.field("denied").is_some_and(|value| value == "1") {
        return ("denied".to_string(), false);
    }
    if let Some(raw) = fact
        .field("outcome")
        .or_else(|| fact.field("status"))
        .or_else(|| fact.field("ok"))
    {
        let mapped = match raw {
            "done" | "settled" | "1" | "true" => "settled",
            "failed" | "0" | "false" => "failed",
            "denied" => "denied",
            other => other,
        };
        let bounded = clamp(mapped, 64);
        let ok = bounded == "settled";
        return (bounded, ok);
    }
    ("settled".to_string(), true)
}

fn approval_kind(raw: Option<&str>) -> String {
    match raw.map(|value| value.to_ascii_lowercase()).as_deref() {
        Some("question") => "question",
        Some("budget") => "budget",
        Some("sign-in") | Some("sign_in") => "sign-in",
        Some("tool-approval") | Some("tool_approval") | Some("approval") => "tool-approval",
        _ => "tool-approval",
    }
    .to_string()
}

fn encode_attr_value(value: &AttrValue) -> String {
    match value {
        AttrValue::Str(text) => format!("{{\"stringValue\":{}}}", esc(text)),
        AttrValue::Int(number) => format!("{{\"intValue\":\"{number}\"}}"),
        AttrValue::Bool(flag) => format!("{{\"boolValue\":{flag}}}"),
    }
}

fn encode_attributes(attributes: &[(String, AttrValue)]) -> String {
    let items: Vec<String> = attributes
        .iter()
        .map(|(key, value)| {
            format!(
                "{{\"key\":{},\"value\":{}}}",
                esc(key),
                encode_attr_value(value)
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

/// Encodes one export request body (OTLP JSON `ExportTraceServiceRequest`).
pub fn encode_request(spans: &[Span]) -> String {
    let version = env!("CARGO_PKG_VERSION");
    let mut spans_json = Vec::with_capacity(spans.len());
    for span in spans {
        let parent = span
            .parent_span_id
            .map(|id| format!("\"parentSpanId\":\"{}\",", id.hex()))
            .unwrap_or_default();
        let status_code = if span.error { 2 } else { 1 };
        let status = match &span.status_message {
            Some(message) if !message.is_empty() => {
                format!("{{\"code\":{status_code},\"message\":{}}}", esc(message))
            }
            _ => format!("{{\"code\":{status_code}}}"),
        };
        spans_json.push(format!(
            "{{\"traceId\":\"{}\",\"spanId\":\"{}\",{parent}\"name\":{},\"kind\":1,\"startTimeUnixNano\":\"{}\",\"endTimeUnixNano\":\"{}\",\"attributes\":{},\"status\":{}}}",
            span.trace_id.hex(),
            span.span_id.hex(),
            esc(&span.name),
            span.start_ns,
            span.end_ns,
            encode_attributes(&span.attributes),
            status,
        ));
    }
    let resource = encode_attributes(&[
        (
            "service.name".to_string(),
            AttrValue::Str(SERVICE_NAME.to_string()),
        ),
        (
            "service.version".to_string(),
            AttrValue::Str(version.to_string()),
        ),
        (
            "telemetry.sdk.name".to_string(),
            AttrValue::Str(SERVICE_NAME.to_string()),
        ),
        (
            "telemetry.sdk.language".to_string(),
            AttrValue::Str("rust".to_string()),
        ),
    ]);
    format!(
        "{{\"resourceSpans\":[{{\"resource\":{{\"attributes\":{resource}}},\"scopeSpans\":[{{\"scope\":{{\"name\":\"{}\",\"version\":\"{}\"}},\"spans\":[{}]}}]}}]}}",
        SERVICE_NAME,
        version,
        spans_json.join(","),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Debug)]
    struct FakePoster {
        posts: RefCell<Vec<(String, Vec<(String, String)>, String)>>,
        status: u16,
    }

    impl Default for FakePoster {
        fn default() -> Self {
            Self {
                posts: RefCell::new(Vec::new()),
                status: 200,
            }
        }
    }

    impl Poster for FakePoster {
        fn post(
            &self,
            endpoint: &str,
            headers: &[(String, String)],
            body: &str,
        ) -> Result<u16, String> {
            self.posts.borrow_mut().push((
                endpoint.to_string(),
                headers.to_vec(),
                body.to_string(),
            ));
            Ok(self.status)
        }
    }

    fn config(endpoint: &str) -> OtelConfig {
        OtelConfig {
            endpoint: endpoint.to_string(),
            headers: Vec::new(),
            sampler: Sampler::AlwaysOn,
        }
    }

    fn fact<'a>(name: &'a str, session: &'a str, fields: &'a [(String, String)]) -> Fact<'a> {
        Fact {
            name,
            session,
            channel: None,
            fields,
        }
    }

    #[test]
    fn env_config_is_off_without_an_endpoint_and_joins_the_base_endpoint() {
        assert_eq!(OtelConfig::from_lookup(|_| None), None);
        let config = OtelConfig::from_lookup(|name| match name {
            "OTEL_EXPORTER_OTLP_ENDPOINT" => Some("http://127.0.0.1:4318/".to_string()),
            _ => None,
        })
        .expect("configured");
        assert_eq!(config.endpoint, "http://127.0.0.1:4318/v1/traces");
        let config = OtelConfig::from_lookup(|name| match name {
            "OTEL_EXPORTER_OTLP_ENDPOINT" => Some("http://127.0.0.1:4318".to_string()),
            "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT" => {
                Some("http://127.0.0.1:9000/custom".to_string())
            }
            _ => None,
        })
        .expect("configured");
        assert_eq!(config.endpoint, "http://127.0.0.1:9000/custom");
    }

    #[test]
    fn env_config_parses_headers_protocol_and_sampler() {
        let config = OtelConfig::from_lookup(|name| match name {
            "OTEL_EXPORTER_OTLP_ENDPOINT" => Some("http://127.0.0.1:4318".to_string()),
            "OTEL_EXPORTER_OTLP_HEADERS" => Some("a=1, b=2".to_string()),
            "OTEL_EXPORTER_OTLP_TRACES_HEADERS" => Some("b=3,c=4".to_string()),
            "OTEL_TRACES_SAMPLER" => Some("traceidratio".to_string()),
            "OTEL_TRACES_SAMPLER_ARG" => Some("0.5".to_string()),
            _ => None,
        })
        .expect("configured");
        assert_eq!(
            config.headers,
            vec![
                ("a".to_string(), "1".to_string()),
                ("b".to_string(), "3".to_string()),
                ("c".to_string(), "4".to_string()),
            ]
        );
        assert_eq!(config.sampler, Sampler::TraceIdRatio(0.5));
        let off = OtelConfig::from_lookup(|name| match name {
            "OTEL_EXPORTER_OTLP_ENDPOINT" => Some("http://127.0.0.1:4318".to_string()),
            "OTEL_EXPORTER_OTLP_PROTOCOL" => Some("grpc".to_string()),
            _ => None,
        });
        assert_eq!(off, None);
    }

    #[test]
    fn disabled_recorder_records_and_exports_nothing() {
        let mut recorder = Recorder::disabled();
        let facts: Vec<(String, String)> = vec![
            ("call".to_string(), "c1".to_string()),
            ("tool".to_string(), "tool/read".to_string()),
        ];
        recorder.on_fact(&fact("session_started", "s-1", &[]), 1);
        recorder.on_fact(&fact("call_admitted", "s-1", &facts), 2);
        recorder.on_fact(&fact("call_settled", "s-1", &facts), 3);
        recorder.on_fact(&fact("session_finished", "s-1", &[]), 4);
        assert_eq!(recorder.pending_len(), 0);
        let poster = FakePoster::default();
        let stats = recorder.export(&poster);
        assert_eq!(stats.batches, 0);
        assert!(poster.posts.borrow().is_empty());
    }

    #[test]
    fn session_turn_and_tool_spans_nest_and_ids_differ_per_turn() {
        let mut recorder = Recorder::with_config(config("http://127.0.0.1:4318/v1/traces"));
        recorder.on_fact(&fact("session_started", "s-1", &[]), 1_000);
        let turn_fields = vec![("turn".to_string(), "1".to_string())];
        recorder.on_fact(&fact("turn_started", "s-1", &turn_fields), 2_000);
        let call_fields = vec![
            ("call".to_string(), "call-1".to_string()),
            ("tool".to_string(), "tool/read".to_string()),
        ];
        recorder.on_fact(&fact("call_admitted", "s-1", &call_fields), 3_000);
        let settled_fields = vec![
            ("call".to_string(), "call-1".to_string()),
            ("tool".to_string(), "tool/read".to_string()),
            ("status".to_string(), "done".to_string()),
            ("took_ms".to_string(), "12".to_string()),
        ];
        recorder.on_fact(&fact("call_settled", "s-1", &settled_fields), 3_012_000);
        let turn_done = vec![
            ("turn".to_string(), "1".to_string()),
            ("outcome".to_string(), "completed".to_string()),
        ];
        recorder.on_fact(&fact("turn_completed", "s-1", &turn_done), 4_000);
        let turn_two = vec![("turn".to_string(), "2".to_string())];
        let turn_done_two = vec![
            ("turn".to_string(), "2".to_string()),
            ("outcome".to_string(), "completed".to_string()),
        ];
        recorder.on_fact(&fact("turn_started", "s-1", &turn_two), 5_000);
        recorder.on_fact(&fact("turn_completed", "s-1", &turn_done_two), 6_000);
        recorder.on_fact(&fact("session_finished", "s-1", &[]), 7_000);

        let poster = FakePoster::default();
        let stats = recorder.export(&poster);
        assert_eq!(stats.batches, 1);
        assert_eq!(stats.spans_sent, 4);
        assert_eq!(stats.spans_failed, 0);

        let posts = poster.posts.borrow();
        let body = &posts[0].2;
        assert!(provider::parse_json(body.as_bytes()).is_ok());
        assert!(body.contains("\"service.name\""));
        assert!(body.contains("\"stringValue\":\"wisp\""));
        assert!(body.contains("\"name\":\"wisp.session\""));
        assert!(body.contains("\"name\":\"wisp.turn\""));
        assert!(body.contains("\"name\":\"wisp.tool_call\""));
        assert!(body.contains("\"key\":\"tool.name\",\"value\":{\"stringValue\":\"tool/read\"}"));
        assert!(body.contains("\"key\":\"outcome\",\"value\":{\"stringValue\":\"settled\"}"));
        assert!(body.contains("\"key\":\"duration_ms\",\"value\":{\"intValue\":\"12\"}"));
        assert!(body.contains("\"key\":\"session.id\",\"value\":{\"stringValue\":\"s-1\"}"));

        // Extract span ids by name: the turn spans have distinct ids
        // and the tool's parent is the first turn, not the session.
        let spans = parse_spans(body);
        let session = spans
            .iter()
            .find(|s| s.name == "wisp.session")
            .expect("session");
        assert_eq!(session.parent, None);
        let turns: Vec<&TestSpan> = spans.iter().filter(|s| s.name == "wisp.turn").collect();
        assert_eq!(turns.len(), 2);
        assert_ne!(turns[0].span_id, turns[1].span_id);
        assert_eq!(turns[0].parent.as_deref(), Some(session.span_id.as_str()));
        assert_eq!(turns[1].parent.as_deref(), Some(session.span_id.as_str()));
        let tool = spans
            .iter()
            .find(|s| s.name == "wisp.tool_call")
            .expect("tool");
        assert_eq!(tool.parent.as_deref(), Some(turns[0].span_id.as_str()));
        assert_eq!(session.trace_id.len(), 32);
        assert_eq!(session.span_id.len(), 16);
        assert!(spans.iter().all(|s| s.trace_id == session.trace_id));
    }

    #[test]
    fn approval_channel_and_memory_spans_carry_documented_attributes() {
        let mut recorder = Recorder::with_config(config("http://127.0.0.1:4318/v1/traces"));
        recorder.on_fact(&fact("session_started", "s-2", &[]), 1);
        let approval = vec![
            ("tool".to_string(), "tool/shell".to_string()),
            ("decision".to_string(), "AllowedByAsk".to_string()),
            ("scope".to_string(), "session".to_string()),
            ("kind".to_string(), "question".to_string()),
        ];
        recorder.on_fact(&fact("run_fact_approval", "s-2", &approval), 2);
        let channel_turn = Fact {
            name: "channel_turn",
            session: "s-2",
            channel: Some("slack:dm:U1"),
            fields: &[("receipt".to_string(), "r-1".to_string())],
        };
        recorder.on_fact(&channel_turn, 3);
        let reply = Fact {
            name: "channel_reply",
            session: "s-2",
            channel: Some("slack:dm:U1"),
            fields: &[("route".to_string(), "reply".to_string())],
        };
        recorder.on_fact(&reply, 4);
        let decision = Fact {
            name: "channel_decision",
            session: "s-2",
            channel: Some("slack:dm:U1"),
            fields: &[
                ("qid".to_string(), "q-1".to_string()),
                ("allow".to_string(), "1".to_string()),
                ("receipt".to_string(), "r-2".to_string()),
            ],
        };
        recorder.on_fact(&decision, 5);
        recorder.on_memory(
            &MemoryOp {
                session: "s-2",
                phase: "capture",
                slot: Some("notes"),
                outcome: "completed",
            },
            6,
        );
        recorder.on_fact(&fact("session_finished", "s-2", &[]), 7);

        let poster = FakePoster::default();
        recorder.export(&poster);
        let posts = poster.posts.borrow();
        let body = &posts[0].2;
        assert!(body.contains("\"name\":\"wisp.approval\""));
        assert!(body.contains("\"key\":\"approval.kind\",\"value\":{\"stringValue\":\"question\"}"));
        assert!(body.contains("\"name\":\"wisp.channel\""));
        assert!(body.contains(
            "\"key\":\"channel.conversation\",\"value\":{\"stringValue\":\"slack:dm:U1\"}"
        ));
        assert!(body.contains("\"key\":\"channel.route\",\"value\":{\"stringValue\":\"reply\"}"));
        assert!(body.contains("\"name\":\"wisp.channel_decision\""));
        assert!(body.contains("\"key\":\"channel.allow\",\"value\":{\"boolValue\":true}"));
        assert!(body.contains("\"name\":\"wisp.memory\""));
        assert!(body.contains("\"key\":\"memory.phase\",\"value\":{\"stringValue\":\"capture\"}"));
        assert!(body.contains("\"key\":\"memory.slot\",\"value\":{\"stringValue\":\"notes\"}"));
    }

    #[test]
    fn export_batches_at_the_documented_bound_and_counts_failures() {
        let mut recorder = Recorder::with_config(config("http://127.0.0.1:4318/v1/traces"));
        recorder.on_fact(&fact("session_started", "s-3", &[]), 1);
        for index in 0..(MAX_BATCH_SPANS + 3) {
            let fields = vec![
                ("call".to_string(), format!("c{index}")),
                ("tool".to_string(), "tool/read".to_string()),
            ];
            recorder.on_fact(&fact("call_admitted", "s-3", &fields), 2);
            recorder.on_fact(&fact("call_settled", "s-3", &fields), 3);
        }
        recorder.on_fact(&fact("session_finished", "s-3", &[]), 4);
        let poster = FakePoster::default();
        let stats = recorder.export(&poster);
        assert_eq!(stats.batches, 2);
        assert_eq!(stats.spans_sent, MAX_BATCH_SPANS + 4);
        assert_eq!(
            poster.posts.borrow()[0].2.matches("\"spanId\"").count(),
            MAX_BATCH_SPANS
        );
        assert_eq!(poster.posts.borrow()[1].2.matches("\"spanId\"").count(), 4);

        let mut recorder = Recorder::with_config(config("http://127.0.0.1:9/v1/traces"));
        recorder.on_fact(&fact("session_started", "s-4", &[]), 1);
        recorder.on_fact(&fact("session_finished", "s-4", &[]), 2);
        let failing = FakePoster {
            posts: RefCell::new(Vec::new()),
            status: 500,
        };
        let stats = recorder.export(&failing);
        assert_eq!(stats.spans_failed, 1);
        assert_eq!(stats.spans_sent, 0);
    }

    #[test]
    fn pending_queue_is_bounded_and_drops_the_oldest() {
        let mut recorder = Recorder::with_config(config("http://127.0.0.1:4318/v1/traces"));
        for index in 0..(MAX_PENDING_SPANS + 5) {
            recorder.on_memory(
                &MemoryOp {
                    session: &format!("s-{index}"),
                    phase: "recall",
                    slot: None,
                    outcome: "completed",
                },
                1,
            );
        }
        assert_eq!(recorder.pending_len(), MAX_PENDING_SPANS);
        let poster = FakePoster {
            posts: RefCell::new(Vec::new()),
            status: 200,
        };
        let stats = recorder.export(&poster);
        assert_eq!(stats.spans_dropped, 5);
    }

    #[test]
    fn sampler_always_off_records_no_spans() {
        let mut recorder = Recorder::with_config(OtelConfig {
            endpoint: "http://127.0.0.1:4318/v1/traces".to_string(),
            headers: Vec::new(),
            sampler: Sampler::AlwaysOff,
        });
        recorder.on_fact(&fact("session_started", "s-5", &[]), 1);
        recorder.on_fact(&fact("session_finished", "s-5", &[]), 2);
        assert_eq!(recorder.pending_len(), 0);
    }

    struct TestSpan {
        name: String,
        span_id: String,
        parent: Option<String>,
        trace_id: String,
    }

    fn parse_spans(body: &str) -> Vec<TestSpan> {
        // Minimal extractor for the flat span objects this encoder emits.
        let mut out = Vec::new();
        let mut rest = body;
        while let Some(index) = rest.find("\"traceId\":\"") {
            let after = &rest[index + "\"traceId\":\"".len()..];
            let trace_id = after[..after.find('"').expect("trace id end")].to_string();
            let span_start = &rest[index..];
            let span_id_at = span_start.find("\"spanId\":\"").expect("span id");
            let span_after = &span_start[span_id_at + "\"spanId\":\"".len()..];
            let span_id = span_after[..span_after.find('"').expect("span id end")].to_string();
            let parent = span_start.find("\"parentSpanId\":\"").and_then(|at| {
                let tail = &span_start[at + "\"parentSpanId\":\"".len()..];
                Some(tail[..tail.find('"').expect("parent end")].to_string())
            });
            let name_at = span_start.find("\"name\":\"").expect("name");
            let name_after = &span_start[name_at + "\"name\":\"".len()..];
            let name = name_after[..name_after.find('"').expect("name end")].to_string();
            out.push(TestSpan {
                name,
                span_id,
                parent,
                trace_id,
            });
            let next = span_start.find("\"status\":").expect("status");
            let consumed = index + next + 1;
            if consumed >= rest.len() {
                break;
            }
            rest = &rest[consumed..];
        }
        out
    }
}
