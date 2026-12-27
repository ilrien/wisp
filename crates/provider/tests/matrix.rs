//! Provider matrix fixtures: every vendor shape streams a chat
//! turn and lists models against a loopback mock that asserts the
//! exact wire shape (path, auth header, body fields, SSE dialect).
//! Plus the TLS story: an `https://` loopback fixture with a
//! checked-in test root proves the vendored handshake end to end.
//! No paid APIs, no user credentials, no wall-clock sleeps.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use provider::{
    cost_estimate_usd_micro, default_base_url, key_optional, known_providers, shape_for_provider,
    thinking_supported, ApiShape, CancelFlag, ChatImage, ChatMessage, ChatRequest, ChatRole, Chunk,
    FinishReason, ImageGenRequest, OpenAiAdapter, ProviderConfig, ProviderError, SseStreamState,
    ThinkingLevel, Usage,
};

const API_KEY: &str = "test-key-that-must-never-leak";
const RECV_BOUND: Duration = Duration::from_secs(10);

fn cert_path() -> String {
    format!(
        "{}/tests/data/loopback-cert.pem",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn key_path() -> String {
    format!("{}/tests/data/loopback-key.pem", env!("CARGO_MANIFEST_DIR"))
}

fn mismatch_cert_path() -> String {
    format!(
        "{}/tests/data/mismatch-cert.pem",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn mismatch_key_path() -> String {
    format!("{}/tests/data/mismatch-key.pem", env!("CARGO_MANIFEST_DIR"))
}

fn roots_path() -> String {
    format!(
        "{}/tests/data/loopback-roots.pem",
        env!("CARGO_MANIFEST_DIR")
    )
}

struct Mock {
    base_url: String,
    request: mpsc::Receiver<String>,
}

/// Serves one connection: captures the full raw request (head +
/// body), then runs `respond` with the head and the live stream.
fn serve(respond: impl FnOnce(String, &mut TcpStream) + Send + 'static) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds loopback");
    let port = listener.local_addr().expect("mock has addr").port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("mock accepts");
        stream
            .set_read_timeout(Some(RECV_BOUND))
            .expect("mock timeout");
        let mut head = Vec::new();
        let mut piece = [0u8; 1024];
        loop {
            let n = stream.read(&mut piece).expect("mock reads head");
            assert!(n > 0, "client closed before sending head");
            head.extend_from_slice(&piece[..n]);
            if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                let mut body = head.split_off(i + 4);
                let head_text = String::from_utf8(head).expect("head is ASCII");
                let length = content_length(&head_text);
                while body.len() < length {
                    let n = stream.read(&mut piece).expect("mock reads body");
                    assert!(n > 0, "client closed mid-body");
                    body.extend_from_slice(&piece[..n]);
                }
                let raw = head_text.clone() + &String::from_utf8(body).expect("body is UTF-8");
                tx.send(raw).expect("harness receives");
                respond(head_text, &mut stream);
                return;
            }
        }
    });
    Mock {
        base_url: format!("http://127.0.0.1:{port}"),
        request: rx,
    }
}

fn content_length(head: &str) -> usize {
    head.lines()
        .filter_map(|line| {
            line.to_lowercase()
                .strip_prefix("content-length:")
                .and_then(|v| v.trim().parse().ok())
        })
        .next()
        .unwrap_or(0)
}

fn request() -> ChatRequest {
    ChatRequest {
        thinking: ThinkingLevel::Off,
        model: String::new(), // config model applies
        messages: vec![
            ChatMessage {
                role: ChatRole::System,
                content: "be brief".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::User,
                content: "hi".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
        ],
        tools: Vec::new(),
    }
}

fn collect(
    adapter: &OpenAiAdapter,
    request: &ChatRequest,
) -> (Vec<Chunk>, Result<FinishReason, ProviderError>) {
    let mut chunks = Vec::new();
    let outcome = adapter.stream(request, &CancelFlag::new(), &mut |chunk| chunks.push(chunk));
    (chunks, outcome)
}

fn text_of(chunks: &[Chunk]) -> String {
    chunks
        .iter()
        .filter_map(|chunk| match chunk {
            Chunk::Text(fragment) => Some(fragment.as_str()),
            _ => None,
        })
        .collect()
}

/// Sum every `Chunk::Usage` the turn produced. Mirrors the
/// accumulator in `crates/cli/src/turn.rs:365-368`, which
/// `saturating_add`s prompt/completion/total across all Usage
/// chunks in the stream. Anthropic emits one Usage on
/// `message_start` (prompt total) and one on `message_delta`
/// (completion total); reading only the first Usage would
/// discard the completion side.
fn total_usage(chunks: &[Chunk]) -> Usage {
    let mut total = Usage::default();
    for chunk in chunks {
        if let Chunk::Usage(usage) = chunk {
            total.prompt_tokens = total.prompt_tokens.saturating_add(usage.prompt_tokens);
            total.completion_tokens = total
                .completion_tokens
                .saturating_add(usage.completion_tokens);
            total.total_tokens = total.total_tokens.saturating_add(usage.total_tokens);
            total.cache_read_tokens = total
                .cache_read_tokens
                .saturating_add(usage.cache_read_tokens);
            total.cache_write_tokens = total
                .cache_write_tokens
                .saturating_add(usage.cache_write_tokens);
        }
    }
    total
}

fn shaped(base: &Mock, provider: &str, prefix: &str) -> OpenAiAdapter {
    let url = format!("{}{}", base.base_url, prefix);
    OpenAiAdapter::with_shape(
        &ProviderConfig::new(&url, API_KEY, "mock-model"),
        shape_for_provider(provider),
    )
    .expect("mock config binds")
}

fn sse_response(chunks: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{chunks}",
        chunks.len()
    )
    .into_bytes()
}

fn json_response(doc: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{doc}",
        doc.len()
    )
    .into_bytes()
}

#[test]
fn provider_names_map_to_shapes() {
    assert_eq!(shape_for_provider("openai"), ApiShape::OpenAi);
    assert_eq!(shape_for_provider("deepseek"), ApiShape::OpenAi);
    assert_eq!(shape_for_provider("xai"), ApiShape::OpenAi);
    assert_eq!(shape_for_provider("grok"), ApiShape::OpenAi);
    assert_eq!(shape_for_provider("X-AI"), ApiShape::OpenAi);
    assert_eq!(shape_for_provider("anthropic"), ApiShape::Anthropic);
    assert_eq!(shape_for_provider("gemini"), ApiShape::Gemini);
    assert_eq!(shape_for_provider("google"), ApiShape::Gemini);
    // Unknown names are OpenAI-compatible custom endpoints, never
    // an error: the matrix degrades to the common shape loudly
    // only when the wire itself disagrees.
    assert_eq!(shape_for_provider("my-proxy"), ApiShape::OpenAi);
}

#[test]
fn default_base_urls_are_documented_https() {
    // The full known-provider table, pinned: hosted vendors are
    // `https`, the three local servers are loopback `http`, and an
    // unknown name (or a vendor with no single default, like Azure
    // OpenAI or GitHub Copilot) is `None` so login asks for a URL.
    let table: &[(&str, Option<&str>)] = &[
        ("openai", Some("https://api.openai.com/v1")),
        ("anthropic", Some("https://api.anthropic.com")),
        ("deepseek", Some("https://api.deepseek.com/v1")),
        ("xai", Some("https://api.x.ai/v1")),
        ("grok", Some("https://api.x.ai/v1")),
        ("gemini", Some("https://generativelanguage.googleapis.com")),
        ("google", Some("https://generativelanguage.googleapis.com")),
        ("groq", Some("https://api.groq.com/openai/v1")),
        ("mistral", Some("https://api.mistral.ai/v1")),
        ("cerebras", Some("https://api.cerebras.ai/v1")),
        ("fireworks", Some("https://api.fireworks.ai/inference/v1")),
        ("together", Some("https://api.together.xyz/v1")),
        ("togetherai", Some("https://api.together.xyz/v1")),
        ("openrouter", Some("https://openrouter.ai/api/v1")),
        ("moonshot", Some("https://api.moonshot.ai/v1")),
        ("kimi", Some("https://api.moonshot.ai/v1")),
        ("minimax", Some("https://api.minimax.io/v1")),
        (
            "qwen",
            Some("https://dashscope-intl.aliyuncs.com/compatible-mode/v1"),
        ),
        ("zai", Some("https://api.z.ai/api/paas/v4")),
        ("nvidia", Some("https://integrate.api.nvidia.com/v1")),
        ("nim", Some("https://integrate.api.nvidia.com/v1")),
        ("subq", Some("https://api.subq.ai/v1")),
        ("subq-savant", Some("https://api.subq.ai/v1")),
        ("opencode", Some("https://opencode.ai/inference/openai/v1")),
        (
            "opencode-go",
            Some("https://opencode.ai/inference/go/openai/v1"),
        ),
        ("vercel-ai-gateway", Some("https://ai-gateway.vercel.sh/v1")),
        ("kilocode", Some("https://api.kilo.ai/api/gateway")),
        ("cline", Some("https://api.cline.bot/api/v1")),
        ("agnes", Some("https://apihub.agnes-ai.com/v1")),
        (
            "qwen-token-plan",
            Some("https://token-plan.maas.qwencloudapi.com/compatible-mode/v1"),
        ),
        ("ollama", Some("http://localhost:11434/v1")),
        ("lmstudio", Some("http://localhost:1234/v1")),
        ("LM-Studio", Some("http://localhost:1234/v1")),
        ("llamacpp", Some("http://localhost:8080/v1")),
        ("llama", Some("http://localhost:8080/v1")),
        ("llama-server", Some("http://localhost:8080/v1")),
        ("azure", None),
        ("copilot", None),
        ("my-proxy", None),
    ];
    assert!(
        table.len() >= 20,
        "the matrix covers a ton of vendors, not a handful: {}",
        table.len()
    );
    for (provider, url) in table {
        assert_eq!(default_base_url(provider), *url, "{provider}");
    }
}

#[test]
fn key_optional_covers_only_local_providers() {
    // The picker and adapter rely on this to connect to local servers
    // with no stored key; hosted vendors must still demand a login.
    for provider in ["ollama", "lmstudio", "loopback", "llamacpp", "llama"] {
        assert!(key_optional(provider), "{provider} needs no key");
    }
    for provider in ["openai", "anthropic", "gemini", "azure", "my-proxy"] {
        assert!(!key_optional(provider), "{provider} needs a key");
    }
}

#[test]
fn known_providers_advertises_the_local_llama_server() {
    // Pi bundles a llama.cpp extension; Wisp's answer is the server's
    // own OpenAI-compatible endpoint, keyless like the other local
    // servers. The picker reads this table, so a row here is what
    // makes `llamacpp` offerable.
    let table = known_providers();
    assert!(
        table.contains(&("llamacpp", Some("http://localhost:8080/v1"))),
        "the picker offers llamacpp at the server's default: {table:?}"
    );
    // One row per arm: the canonical name advertises, aliases resolve.
    assert_eq!(
        table
            .iter()
            .filter(|(name, _)| name.starts_with("llama"))
            .count(),
        1,
        "aliases resolve without their own rows: {table:?}"
    );
}

#[test]
fn openai_shape_chat_and_models() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"Hello, \"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "openai", "/v1");
    assert_eq!(adapter.shape(), ApiShape::OpenAi);
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    assert_eq!(text_of(&chunks), "Hello, ");
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
        "got {raw:?}"
    );
    assert!(
        raw.contains("Authorization: Bearer test-key-that-must-never-leak\r\n"),
        "got {raw:?}"
    );
    assert!(raw.contains("\"stream\":true"), "got {raw:?}");

    let doc = r#"{"data":[{"id":"gpt-4o-mini"},{"id":"o3"}]}"#;
    let mock = serve(move |_, stream| {
        stream.write_all(&json_response(doc)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "openai", "/v1");
    let ids: Vec<String> = adapter
        .list_models()
        .expect("lists")
        .into_iter()
        .map(|model| model.id)
        .collect();
    assert_eq!(ids, vec!["gpt-4o-mini".to_string(), "o3".to_string()]);
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with("GET /v1/models HTTP/1.1\r\n"),
        "got {raw:?}"
    );
}

/// A keyless local endpoint sends no auth header at all: an empty
/// `Authorization: Bearer ` line is a garbage credential some
/// servers reject, and a blank line where the header was would
/// truncate the head. Both requests stay well-formed.
#[test]
fn empty_key_sends_no_auth_header() {
    for shape in [ApiShape::OpenAi, ApiShape::Anthropic, ApiShape::Gemini] {
        assert!(
            shape
                .auth_headers("", "127.0.0.1")
                .expect("empty key is a valid header absence")
                .is_empty(),
            "{shape:?} omits auth without a key"
        );
    }
    let sse = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(sse)).unwrap();
        stream.flush().unwrap();
    });
    let url = format!("{}{}", mock.base_url, "/v1");
    let adapter = OpenAiAdapter::with_shape(
        &ProviderConfig::new(&url, "", "mock-model"),
        ApiShape::OpenAi,
    )
    .expect("keyless config binds");
    let (_, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(!raw.contains("Authorization"), "got {raw:?}");
    assert!(
        raw.contains("Content-Type: application/json\r\n"),
        "head stays whole without auth: {raw:?}"
    );

    let doc = r#"{"data":[]}"#;
    let mock = serve(move |_, stream| {
        stream.write_all(&json_response(doc)).unwrap();
        stream.flush().unwrap();
    });
    let url = format!("{}{}", mock.base_url, "/v1");
    let adapter =
        OpenAiAdapter::with_shape(&ProviderConfig::new(&url, "", "models"), ApiShape::OpenAi)
            .expect("keyless config binds");
    adapter.list_models().expect("lists");
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(!raw.contains("Authorization"), "got {raw:?}");
    assert!(
        raw.contains("Accept: application/json\r\n"),
        "head stays whole without auth: {raw:?}"
    );
}

#[test]
fn deepseek_and_xai_ride_the_openai_shape() {
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    for (provider, prefix) in [("deepseek", "/v1"), ("xai", "/v1")] {
        let mock = serve(move |_, stream| {
            stream.write_all(&sse_response(sse)).unwrap();
            stream.flush().unwrap();
        });
        let adapter = shaped(&mock, provider, prefix);
        let (chunks, outcome) = collect(&adapter, &request());
        assert_eq!(outcome, Ok(FinishReason::Stop), "{provider}");
        assert_eq!(text_of(&chunks), "hi", "{provider}");
        let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
        assert!(
            raw.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"),
            "{provider}: got {raw:?}"
        );
        assert!(
            raw.contains("Authorization: Bearer "),
            "{provider}: got {raw:?}"
        );
    }
}

#[test]
fn anthropic_shape_chat_and_models() {
    let sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":3}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello, \"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"world\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    assert_eq!(text_of(&chunks), "Hello, world");
    let usage = total_usage(&chunks);
    assert_eq!(
        usage.prompt_tokens, 3,
        "input_tokens on message_start must surface (the pre-fix parser read 0 here)"
    );
    assert_eq!(
        usage.completion_tokens, 5,
        "output_tokens on message_delta surfaces as completion_tokens"
    );
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with("POST /v1/messages HTTP/1.1\r\n"),
        "got {raw:?}"
    );
    assert!(
        raw.contains("x-api-key: test-key-that-must-never-leak\r\n"),
        "got {raw:?}"
    );
    assert!(
        raw.contains("anthropic-version: 2023-06-01\r\n"),
        "got {raw:?}"
    );
    assert!(
        !raw.contains("Authorization: Bearer"),
        "bearer leaks: {raw:?}"
    );
    assert!(raw.contains("\"max_tokens\":4096"), "got {raw:?}");
    assert!(raw.contains("\"system\":\"be brief\""), "got {raw:?}");

    let doc = r#"{"data":[{"id":"claude-sonnet-4-6"},{"type":"model","id":"claude-haiku-4-5"}]}"#;
    let mock = serve(move |_, stream| {
        stream.write_all(&json_response(doc)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let ids: Vec<String> = adapter
        .list_models()
        .expect("lists")
        .into_iter()
        .map(|model| model.id)
        .collect();
    assert_eq!(
        ids,
        vec![
            "claude-sonnet-4-6".to_string(),
            "claude-haiku-4-5".to_string()
        ]
    );
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with("GET /v1/models HTTP/1.1\r\n"),
        "got {raw:?}"
    );
    assert!(
        raw.contains("x-api-key: test-key-that-must-never-leak\r\n"),
        "got {raw:?}"
    );
}

/// `docs/design/provider-matrix-v0.md` specifies that an Anthropic
/// stream's `usage` maps to a `Usage` "with total 0, never
/// recomputed", because Anthropic reports no total.
///
/// The fixture mirrors the real Anthropic Messages API wire shape:
/// `input_tokens` arrives on `message_start.message.usage` (the
/// input side, fixed for the turn), and `output_tokens` arrives
/// on the `message_delta.usage` (the running completion count).
/// A previous version of this test put `input_tokens` on the
/// `message_delta` payload instead, which is not what Anthropic
/// sends; the parser was matching the test, not the wire, and
/// every real Anthropic turn was journaling `prompt_tokens = 0`.
///
/// `anthropic_usage_total_stays_zero_and_is_never_recomputed`
/// guards the mapped pair with
/// `prompt_tokens == 3 && completion_tokens == 5` and never looks
/// at `total_tokens`, so its guard is satisfied by 8 just as well
/// as by 0. A well-meaning `total_tokens: prompt + completion`
/// would have passed it - and `cli`'s turn accounting sums
/// `total_tokens` into every session total, so the regression
/// would surface as inflated usage rather than as a failure.
///
/// The contrast matters more than the constant: the same 3/5
/// numbers on the OpenAI wire, where a total *is* reported, must
/// come through as 8. Pinning one without the other would let "0"
/// pass as a global plumbing failure instead of a per-dialect
/// decision.
#[test]
fn anthropic_usage_total_stays_zero_and_is_never_recomputed() {
    let anthropic_sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":3}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(anthropic_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    let usage = total_usage(&chunks);
    assert_eq!(
        usage.prompt_tokens, 3,
        "input_tokens on message_start maps to prompt"
    );
    assert_eq!(
        usage.completion_tokens, 5,
        "output_tokens on message_delta maps to completion"
    );
    assert_eq!(
        usage.total_tokens, 0,
        "Anthropic reports no total, so it stays 0 rather than being summed to 8"
    );

    // Same numbers, a dialect that does report a total: the real
    // total has to survive, so the zero above is a decision about
    // Anthropic and not a field that is always dropped.
    let openai_sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5,\"total_tokens\":8}}\n\n",
        "data: [DONE]\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(openai_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "openai", "");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    let usage = total_usage(&chunks);
    assert_eq!(usage.prompt_tokens, 3);
    assert_eq!(usage.completion_tokens, 5);
    assert_eq!(
        usage.total_tokens, 8,
        "a provider-reported total is carried through, not discarded"
    );
}

/// Regression: the Anthropic `prompt_tokens` counter must surface
/// from the wire, not silently decode as zero on a real stream. The
/// real Messages API puts `input_tokens` on `message_start.message.usage`
/// and only `output_tokens` on `message_delta.usage`. A previous
/// parser read `input_tokens` from the `message_delta` arm only,
/// so every real Anthropic turn was journaling
/// `prompt_tokens = 0` and pricing the prompt side of the call at
/// zero.
///
/// This test exercises the exact wire shape — `message_start`
/// carries the prompt total, `message_delta` carries the
/// completion total — and asserts both fields are populated, so
/// any future regression that drops `message_start` from the
/// Anthropic dispatch gate, or that moves the `input_tokens`
/// read back to the `message_delta` arm, fails here.
///
/// The contrast with `usage_without_message_start_stays_zero_on_anthropic`
/// is the point: a stream that omits `message_start` entirely
/// (or that arrives before the client has set `state.last_event`)
/// must still surface `prompt_tokens = 0` rather than
/// synthesizing a number, so the zero is a decision about the
/// stream shape, not a parser bug.
#[test]
fn anthropic_prompt_tokens_come_from_message_start_not_message_delta() {
    let anthropic_sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":47}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":12}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(anthropic_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    let usage = total_usage(&chunks);
    assert_eq!(
        usage.prompt_tokens, 47,
        "input_tokens on message_start must surface as prompt_tokens (was 0 before the audit's fix)"
    );
    assert_eq!(
        usage.completion_tokens, 12,
        "output_tokens on message_delta must surface as completion_tokens"
    );
    assert_eq!(
        usage.total_tokens, 0,
        "Anthropic reports no total, so it stays 0"
    );
}

/// Counterpart of `anthropic_prompt_tokens_come_from_message_start_not_message_delta`:
/// a stream that omits `message_start` (e.g. a peer that begins
/// directly with `content_block_delta`) must surface
/// `prompt_tokens = 0` rather than synthesizing a number from
/// the absence. The `output_tokens` from `message_delta` still
/// surfaces as `completion_tokens`. This pins the "missing field
/// decodes as 0" semantic and prevents a future over-correction
/// from inventing a prompt total out of thin air.
#[test]
fn usage_without_message_start_stays_zero_on_anthropic() {
    let anthropic_sse = concat!(
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(anthropic_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    let usage = total_usage(&chunks);
    assert_eq!(
        usage.prompt_tokens, 0,
        "no message_start means no prompt total — zero is the honest read, not a synthesized number"
    );
    assert_eq!(
        usage.completion_tokens, 7,
        "output_tokens on message_delta still surfaces as completion_tokens"
    );
}

/// Counterpart of `anthropic_prompt_tokens_come_from_message_start_not_message_delta`:
/// a stream whose `message_delta.usage` carries `input_tokens`
/// (i.e. a peer that mimics the pre-fix fixture shape) must NOT
/// count that `input_tokens` toward `prompt_tokens`; the prompt
/// total still comes from `message_start`. The pre-fix parser
/// summed both events' `input_tokens`, which would have
/// double-counted and inflated the prompt total. The
/// `message_delta` arm now reads only `output_tokens`, so
/// `input_tokens` on a `message_delta` is dropped silently
/// (Anthropic never sends it; a peer that does is a wire-error
/// that the parser cannot correct).
#[test]
fn anthropic_drops_input_tokens_on_message_delta_to_avoid_double_counting() {
    let anthropic_sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":47}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":999,\"output_tokens\":12}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(anthropic_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    let usage = total_usage(&chunks);
    assert_eq!(
        usage.prompt_tokens, 47,
        "input_tokens on message_delta is not counted; the prompt total comes from message_start only"
    );
    assert_eq!(
        usage.completion_tokens, 12,
        "output_tokens on message_delta still surfaces as completion_tokens"
    );
}

/// Image parts render in each shape's own vocabulary, and a model
/// that does not take them is refused before any byte is sent.
/// Unknown models refuse too: support is a static family table,
/// and a false positive here is a provider 400, not a wrong
/// number. A request without images renders byte-identical bodies
/// to before — the content-array form appears only when a part
/// rides along.
#[test]
fn image_parts_render_per_shape_and_incapable_models_refuse() {
    let image = ChatImage {
        media_type: "image/png".to_string(),
        data_base64: "iVBORw0KGgo=".to_string(),
    };
    let req = |role: ChatRole, images: Vec<ChatImage>| ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: vec![ChatMessage {
            role,
            content: "look".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images,
        }],
        tools: Vec::new(),
    };
    let why = |result: Result<String, ProviderError>| match result {
        Ok(body) => panic!("expected a refusal, got a body: {body}"),
        Err(ProviderError::Protocol(why)) => why,
        Err(other) => panic!("expected a Protocol refusal, got {other:?}"),
    };

    let body = shape_for_provider("openai")
        .chat_body("gpt-4o", &req(ChatRole::User, vec![image.clone()]))
        .expect("a capable OpenAI model renders");
    assert!(
        body.contains(r#""type":"image_url""#)
            && body.contains(r#""url":"data:image/png;base64,iVBORw0KGgo=""#),
        "OpenAI carries a data-URL part: {body}"
    );
    let body = shape_for_provider("anthropic")
        .chat_body(
            "claude-sonnet-4-5",
            &req(ChatRole::User, vec![image.clone()]),
        )
        .expect("a capable Anthropic model renders");
    assert!(
        body.contains(r#""type":"image""#)
            && body.contains(r#""media_type":"image/png""#)
            && body.contains(r#""data":"iVBORw0KGgo=""#),
        "Anthropic carries a base64 source part: {body}"
    );
    let body = shape_for_provider("gemini")
        .chat_body(
            "gemini-2.5-flash",
            &req(ChatRole::User, vec![image.clone()]),
        )
        .expect("a capable Gemini model renders");
    assert!(
        body.contains(r#""inline_data":{"mime_type":"image/png","data":"iVBORw0KGgo=""#),
        "Gemini carries an inline_data part: {body}"
    );

    let openai = shape_for_provider("openai");
    let imaged = req(ChatRole::User, vec![image.clone()]);
    assert!(
        why(openai.chat_body("gpt-4", &imaged)).contains("does not take image parts"),
        "a text-only model refuses its own name"
    );
    assert!(
        why(openai.chat_body("mystery-model", &imaged)).contains("does not take image parts"),
        "an unknown model refuses rather than 400s"
    );
    assert!(
        why(openai.chat_body("gpt-4o", &req(ChatRole::Assistant, vec![image.clone()])))
            .contains("must not carry images"),
        "images ride user turns only"
    );
    let plain = openai
        .chat_body("gpt-4o", &req(ChatRole::User, Vec::new()))
        .expect("imageless renders");
    assert!(
        !plain.contains("image_url") && plain.contains(r#""content":"look""#),
        "no images keeps the string content form: {plain}"
    );
}

/// The MiniMax plan tier is a built-in Anthropic-shape model: image
/// parts render, reasoning becomes a budget, and its published zero
/// price is never overwritten by a fuzzy family rate.
#[test]
fn minimax_m31_flash_renders_capabilities_and_costs_zero() {
    let image = ChatImage {
        media_type: "image/png".to_string(),
        data_base64: "iVBORw0KGgo=".to_string(),
    };
    let mut req = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "MiniMax-M3.1-Flash".to_string(),
        messages: vec![ChatMessage {
            role: ChatRole::User,
            content: "look".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images: vec![image],
        }],
        tools: Vec::new(),
    };
    let plan = shape_for_provider("minimax-coding-plan");
    assert_eq!(plan, ApiShape::Anthropic, "the plan speaks Messages");
    let body = plan.chat_body(&req.model, &req).expect("image renders");
    assert!(body.contains(r#""type":"image""#), "{body}");

    req.thinking = ThinkingLevel::High;
    let body = plan.chat_body(&req.model, &req).expect("reasoning renders");
    assert!(
        body.contains(r#""thinking":{"type":"enabled","budget_tokens":2600}"#),
        "{body}"
    );

    let usage = Usage {
        prompt_tokens: 1_000_000,
        completion_tokens: 1_000_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        total_tokens: 2_000_000,
    };
    assert_eq!(cost_estimate_usd_micro(&req.model, &usage), Some(0));
}

/// Anthropic prompt-caching fields arrive alongside `input_tokens`
/// on `message_start.message.usage` and stay apart from
/// `prompt_tokens`: a cache read is not fresh input, and the
/// footer and `/usage` report the two separately. Billing still
/// charges for all three — `cost_estimate_usd_micro` prices cache
/// at the prompt rate — so the billed total is unchanged. The
/// `message_delta` arm never reports cache fields on the real
/// wire, so the cache read lives entirely on `message_start`.
#[test]
fn anthropic_prompt_caching_fields_stay_apart_from_prompt_tokens() {
    let anthropic_sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":10,\"cache_creation_input_tokens\":20,\"cache_read_input_tokens\":30}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":4}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(anthropic_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    let usage = total_usage(&chunks);
    assert_eq!(
        usage.prompt_tokens, 10,
        "input_tokens alone is the prompt count; cache stays apart"
    );
    assert_eq!(
        usage.cache_read_tokens, 30,
        "cache_read_input_tokens lands in the read counter"
    );
    assert_eq!(
        usage.cache_write_tokens, 20,
        "cache_creation_input_tokens lands in the write counter"
    );
    assert_eq!(
        usage.completion_tokens, 4,
        "output_tokens on message_delta is the completion total"
    );
}

/// A Content-Length-declared SSE stream that the peer closes before
/// the declared byte count is delivered is a truncated stream, not
/// a marker-less finish. The framing signal is the complete
/// declared payload; an EOF inside that payload means the peer
/// vanished mid-stream and the partial text must not be journaled
/// as the complete answer. The chunked branch has its own framing
/// signal (the terminating 0-size chunk) and is not affected.
#[test]
fn a_content_length_truncation_is_refused_not_misclassified_as_stop() {
    // One delta, no `finish_reason`, no `[DONE]`: the only finish
    // signal the client could ever see is the close, so without
    // the guard the call returns `Ok(Stop)` for a peer that
    // vanished mid-stream. The server declares a Content-Length
    // larger than the body and closes after writing the body.
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n";
    let declared = sse.len() + 64;
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
        declared
    )
    .into_bytes();
    let mock = serve(move |_, stream| {
        stream.write_all(&response).unwrap();
        stream.flush().unwrap();
        // Dropping the stream on closure return closes the TCP
        // connection: the client reads the body bytes, then EOFs
        // before the declared Content-Length is satisfied.
    });
    let adapter = shaped(&mock, "openai", "");
    let (chunks, outcome) = collect(&adapter, &request());
    let text: String = chunks
        .iter()
        .filter_map(|chunk| match chunk {
            Chunk::Text(fragment) => Some(fragment.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        text, "hi",
        "the delivered bytes still surface as text chunks, the refusal is on the outcome"
    );
    let reason = outcome.expect_err("a Content-Length truncation is a transport failure");
    assert!(
        matches!(reason, ProviderError::Transport(_)),
        "truncation is a transport error, not a finish reason: {reason:?}"
    );
}

/// The defect this pins: `read_sse`'s chunked branch used to
/// propagate read failures raw instead of through `cancel_wins`, so
/// a cancel that raced a quiet provider over a chunked stream was
/// reported as the transport error it raced with, and `turn.rs`
/// classified the result as retryable `Transport` and paid a
/// 100 ms backoff plus two more socket opens for a turn the
/// operator stopped. The content-length branch already wrapped
/// every read through `cancel_wins`; the chunked branch had three
/// reads that bypassed it (the chunk-size line, the CRLF after
/// the `0` terminator, and the CRLF after each chunk's data).
///
/// The mock declares `Transfer-Encoding: chunked`, writes the
/// terminating `0` chunk's size line, and then closes the
/// connection without sending the final CRLF. The client reads
/// the size line, sees size 0, calls `take_exact(2)` for the
/// trailing CRLF, and gets EOF. Without the fix, the error is
/// `Transport("connection closed mid-body")` and the cancel is
/// invisible. With the fix, the cancel flag wins and the error
/// is `Cancelled`.
#[test]
fn a_chunked_stream_cancel_wins_over_a_quiet_provider() {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n"
    )
    .into_bytes();
    let mock = serve(move |_, stream| {
        stream.write_all(&response).unwrap();
        stream.flush().unwrap();
        // Dropping the stream on closure return closes the TCP
        // connection: the client has the terminating chunk's
        // size line but no trailing CRLF, so the next
        // `take_exact(2)` gets EOF on the CRLF read.
    });
    let adapter = shaped(&mock, "openai", "");
    let cancel = CancelFlag::new();
    // The cancel is set before the read, so when the transport
    // error fires on the trailing-CRLF read, `cancel_wins` must
    // convert it to `Cancelled`. Without the fix, the error is
    // `Transport("connection closed mid-body")` and `turn.rs`
    // treats it as a retryable provider failure.
    cancel.cancel();
    let mut chunks = Vec::new();
    let outcome = adapter.stream(&request(), &cancel, &mut |chunk| chunks.push(chunk));
    let reason = outcome.expect_err("a cancel on a quiet chunked stream is a cancel");
    assert!(
        matches!(reason, ProviderError::Cancelled),
        "a cancel that races a quiet provider over a chunked stream \
         is reported as `Cancelled`, not as the transport error it \
         raced with: {reason:?}"
    );
}

/// `docs/design/provider-matrix-v0.md` said that for Anthropic
/// "`tool` maps to `user`". It does not. `reject_tool_history` runs
/// before the message loop and refuses any message carrying a `Tool`
/// role, a correlation id, or an echoed call, so the `Tool` arm inside
/// that loop is unreachable and a tool result is never mapped to
/// anything. A caller reading the old sentence would expect a tool
/// result to ride along as a user turn; the code refuses it loudly
/// instead.
///
/// `openai_misplaced_tool_history_errors_loudly` only ever asks the
/// OpenAI shape, so nothing pinned this for Anthropic or Gemini. A
/// `reject_tool_history` that quietly stopped rejecting would render a
/// tool result as a user message - putting tool output into the model
/// as if the user had typed it - and every fixture would still pass.
///
/// The same paragraph's "at least one non-system message is required"
/// was only exercised with zero messages, which is the degenerate case:
/// a system-only request is what actually distinguishes it.
#[test]
fn anthropic_tool_history_is_correlated_not_mapped_to_user() {
    let msg = |role: ChatRole, content: &str, tool_call_id: Option<&str>| ChatMessage {
        role,
        content: content.to_string(),
        tool_call_id: tool_call_id.map(str::to_string),
        tool_calls: Vec::new(),
        images: Vec::new(),
    };
    let req = |messages: Vec<ChatMessage>| ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages,
        tools: Vec::new(),
    };
    let why = |result: Result<String, ProviderError>| match result {
        Ok(body) => panic!("expected a refusal, got a body: {body}"),
        Err(ProviderError::Protocol(why)) => why,
        Err(other) => panic!("expected a Protocol refusal, got {other:?}"),
    };

    let anthropic = shape_for_provider("anthropic");
    let tool_result = req(vec![msg(ChatRole::Tool, "42", Some("call_1"))]);
    let reason = why(anthropic.chat_body("m", &tool_result));
    assert!(
        reason.contains("no assistant turn announced"),
        "an orphan tool result is refused, not mapped to user: {reason:?}"
    );

    // The refusal holds even when the tool turn would by itself have
    // satisfied the non-system requirement, so a tool result can never
    // quietly stand in for a user turn.
    let mixed = req(vec![
        msg(ChatRole::System, "be brief", None),
        msg(ChatRole::Tool, "42", Some("call_1")),
    ]);
    assert!(
        why(anthropic.chat_body("m", &mixed)).contains("no assistant turn announced"),
        "the correlation guard runs before the non-system check"
    );

    // A bare `Tool` role is refused with no correlation id too, so the
    // guard is not merely riding on announced calls.
    let uncorrelated = req(vec![msg(ChatRole::Tool, "42", None)]);
    assert!(why(anthropic.chat_body("m", &uncorrelated)).contains("lacks tool_call_id"));

    // Gemini shares the correlation guard and names itself in the refusal.
    let reason = why(shape_for_provider("gemini").chat_body("m", &tool_result));
    assert!(
        reason.contains("gemini") && reason.contains("announced"),
        "got {reason:?}"
    );

    // A plain user turn still maps to "user", so what is refused above
    // is tool history and not conversation.
    let body = anthropic
        .chat_body("m", &req(vec![msg(ChatRole::User, "hi", None)]))
        .expect("a plain user turn is renderable");
    assert!(body.contains("\"role\":\"user\""), "got {body}");

    // "At least one non-system message": a request carrying only
    // system messages is refused, which is the case zero messages
    // cannot distinguish.
    let system_only = req(vec![msg(ChatRole::System, "be brief", None)]);
    let reason = why(anthropic.chat_body("m", &system_only));
    assert!(
        reason.contains("at least one"),
        "a system-only request has no user/assistant turn: {reason:?}"
    );
}

#[test]
fn gemini_shape_chat_and_models() {
    let sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello, \"}],\"role\":\"model\"}}]}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"world\"}],\"role\":\"model\"},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":3,\"candidatesTokenCount\":5,\"totalTokenCount\":8}}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "gemini", "");
    let (chunks, outcome) = collect(&adapter, &request());
    // No `[DONE]`: close after `finishReason` ends the turn.
    assert_eq!(outcome, Ok(FinishReason::Stop));
    assert_eq!(text_of(&chunks), "Hello, world");
    assert!(
        chunks.iter().any(|chunk| matches!(
            chunk,
            Chunk::Usage(usage)
                if usage.prompt_tokens == 3
                    && usage.completion_tokens == 5
                    && usage.total_tokens == 8
        )),
        "usage mapped, got {chunks:?}"
    );
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with(
            "POST /v1beta/models/mock-model:streamGenerateContent?alt=sse HTTP/1.1\r\n"
        ),
        "got {raw:?}"
    );
    assert!(
        raw.contains("x-goog-api-key: test-key-that-must-never-leak\r\n"),
        "got {raw:?}"
    );
    assert!(
        raw.contains("\"system_instruction\":{\"parts\":[{\"text\":\"be brief\"}]}"),
        "got {raw:?}"
    );

    let doc = r#"{"models":[{"name":"models/gemini-2.0-flash"},{"name":"models/gemini-1.5-pro"}]}"#;
    let mock = serve(move |_, stream| {
        stream.write_all(&json_response(doc)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "gemini", "");
    let ids: Vec<String> = adapter
        .list_models()
        .expect("lists")
        .into_iter()
        .map(|model| model.id)
        .collect();
    assert_eq!(
        ids,
        vec!["gemini-2.0-flash".to_string(), "gemini-1.5-pro".to_string()]
    );
    let raw = mock.request.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with("GET /v1beta/models HTTP/1.1\r\n"),
        "got {raw:?}"
    );
}

/// Two function calls to the same tool on consecutive SSE lines
/// are two distinct calls, never a continuation of one: Gemini
/// delivers complete `functionCall` parts and does not fragment
/// arguments (the module doc's contract), so each part gets a
/// fresh tool index and its own complete argument string.
///
/// The earlier design merged them by name (`is_continuation`),
/// concatenating `{"x":1}{"y":2}` into invalid JSON and losing
/// both calls — the assembler could never execute a call whose
/// arguments are not one JSON document. The turn-level counter
/// in `SseStreamState` gives each part a fresh index and its
/// synthesized id (`gemini-<name>-<index>`), so two same-name
/// calls stay two calls.
#[test]
fn gemini_same_tool_calls_on_consecutive_lines_are_two_calls() {
    use provider::SseStreamState;

    let shape = shape_for_provider("gemini");
    let mut state = SseStreamState::default();

    // First line: one complete call.
    let line_one = b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"echo\",\"args\":{\"x\":1}}}],\"role\":\"model\"}}]}";
    let chunks_one = shape
        .line_chunks(&mut state, line_one, "")
        .expect("first line parses");
    let delta_one = chunks_one
        .iter()
        .find_map(|chunk| match chunk {
            Chunk::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => Some((*index, id.clone(), name.clone(), arguments.clone())),
            _ => None,
        })
        .expect("first line emits one ToolCallDelta");
    assert_eq!(delta_one.0, 0, "first call gets tool index 0");
    assert_eq!(delta_one.1, "gemini-echo-0", "first call id is set");
    assert_eq!(delta_one.2, "echo", "first call name is set");
    assert_eq!(delta_one.3, r#"{"x":1}"#, "first call args are complete");

    // Second line: another complete call to the SAME tool. It is a
    // second call, not a continuation: Gemini does not fragment
    // arguments, so merging them would concatenate two JSON
    // documents into invalid JSON and lose both calls.
    let line_two = b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"echo\",\"args\":{\"y\":2}}}],\"role\":\"model\"}}]}";
    let chunks_two = shape
        .line_chunks(&mut state, line_two, "")
        .expect("second line parses");
    let delta_two = chunks_two
        .iter()
        .find_map(|chunk| match chunk {
            Chunk::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => Some((*index, id.clone(), name.clone(), arguments.clone())),
            _ => None,
        })
        .expect("second line emits one ToolCallDelta (a second call)");
    assert_eq!(
        delta_two.0, 1,
        "the second same-name call gets a fresh tool index"
    );
    assert_eq!(
        delta_two.1, "gemini-echo-1",
        "and a fresh id, not an implicit continuation"
    );
    assert_eq!(delta_two.2, "echo", "its name is set, not merged");
    assert_eq!(
        delta_two.3, r#"{"y":2}"#,
        "its arguments are its own complete JSON"
    );

    // A new call with a different name on the third line
    // allocates a fresh tool index (the typical "one call per
    // SSE line" case the comment in the parser describes).
    let line_three = b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"ls\",\"args\":{}}}],\"role\":\"model\"}}]}";
    let chunks_three = shape
        .line_chunks(&mut state, line_three, "")
        .expect("third line parses");
    let delta_three = chunks_three
        .iter()
        .find_map(|chunk| match chunk {
            Chunk::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => Some((*index, id.clone(), name.clone(), arguments.clone())),
            _ => None,
        })
        .expect("third line emits one ToolCallDelta (new call)");
    assert_eq!(delta_three.0, 2, "a third call gets a fresh tool index");
    assert_eq!(
        delta_three.1, "gemini-ls-2",
        "a third call's id uses its own tool ordinal"
    );
    assert_eq!(delta_three.2, "ls", "a third call's name is set");
    assert_eq!(delta_three.3, "{}", "a third call's arguments are full");

    // A second same-name call after that is likewise its own
    // call: every part keeps its own index, id, name, and
    // complete arguments.
    let line_four = b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"ls\",\"args\":{\"path\":\"/\"}}}],\"role\":\"model\"}}]}";
    let chunks_four = shape
        .line_chunks(&mut state, line_four, "")
        .expect("fourth line parses");
    let delta_four = chunks_four
        .iter()
        .find_map(|chunk| match chunk {
            Chunk::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => Some((*index, id.clone(), name.clone(), arguments.clone())),
            _ => None,
        })
        .expect("fourth line emits one ToolCallDelta (a second `ls` call)");
    assert_eq!(delta_four.0, 3, "the second `ls` gets a fresh tool index");
    assert_eq!(delta_four.1, "gemini-ls-3", "and its own id");
    assert_eq!(delta_four.2, "ls", "and its own name");
    assert_eq!(
        delta_four.3, r#"{"path":"/"}"#,
        "and its own complete arguments"
    );
}

/// Two function calls in the same SSE line allocate two
/// distinct tool indices, because the per-call allocator keys on
/// the most recent call's name. This is the "one call per line"
/// baseline the fix preserves: parallel calls in a single line
/// (the model can emit several `functionCall` parts in one
/// response) get fresh indices and full deltas, exactly as
/// before.
#[test]
fn gemini_two_calls_in_one_sse_line_get_distinct_indices() {
    use provider::SseStreamState;

    let shape = shape_for_provider("gemini");
    let mut state = SseStreamState::default();
    let line = b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"a\",\"args\":{}}},{\"functionCall\":{\"name\":\"b\",\"args\":{}}}],\"role\":\"model\"}}]}";
    let chunks = shape
        .line_chunks(&mut state, line, "")
        .expect("parallel calls parse");
    let deltas: Vec<(u32, String, String)> = chunks
        .iter()
        .filter_map(|chunk| match chunk {
            Chunk::ToolCallDelta {
                index, id, name, ..
            } => Some((*index, id.clone(), name.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(deltas.len(), 2, "two calls emit two deltas, got {deltas:?}");
    assert_eq!(deltas[0].0, 0, "first call index 0");
    assert_eq!(deltas[0].1, "gemini-a-0", "first call id");
    assert_eq!(deltas[0].2, "a", "first call name");
    assert_eq!(deltas[1].0, 1, "second call index 1");
    assert_eq!(deltas[1].1, "gemini-b-1", "second call id");
    assert_eq!(deltas[1].2, "b", "second call name");
}

#[test]
fn matrix_shapes_render_tools_and_reject_bad_ids_loudly() {
    use provider::{ChatRequest, ChatRole, ToolDef};
    let with_tools = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: vec![provider::ChatMessage {
            role: ChatRole::User,
            content: "hi".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images: Vec::new(),
        }],
        tools: vec![ToolDef {
            name: "t".to_string(),
            description: "d".to_string(),
            parameters_json: "{}".to_string(),
        }],
    };
    // Both non-OpenAI shapes render tool definitions; a bad tool
    // schema is still refused loudly at render time.
    for provider in ["anthropic", "gemini"] {
        let shape = shape_for_provider(provider);
        assert!(
            shape.chat_body("m", &with_tools).is_ok(),
            "{provider} renders tool definitions"
        );
        let mut bad_schema = with_tools.clone();
        bad_schema.tools[0].parameters_json = "not json".to_string();
        assert!(
            shape.chat_body("m", &bad_schema).is_err(),
            "{provider} refuses a bad tool schema"
        );
    }
    let shape = shape_for_provider("gemini");
    assert!(shape.chat_path("", "../escape").is_err());
    assert!(shape.chat_path("", "ok-model_1.2").is_ok());
    // Empty turns are refused before any socket opens.
    let empty = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: Vec::new(),
        tools: Vec::new(),
    };
    assert!(shape_for_provider("anthropic")
        .chat_body("m", &empty)
        .is_err());
    assert!(shape_for_provider("gemini").chat_body("m", &empty).is_err());
}

/// The Gemini model id is the only caller-supplied text interpolated
/// into a request path, and
/// `docs/design/provider-matrix-v0.md` states it is "validated to
/// `[A-Za-z0-9._-]` (≤128 chars) so it can never escape the path".
///
/// The only fixture was `chat_path("", "../escape")` next to one
/// accepted id, so neither end of the 128 cap was measured, an empty
/// id was never offered, and the charset was probed with exactly one
/// character. A cap of 64 or 256, an accepted empty id, or a class
/// widened to admit a space, a percent or a non-ASCII letter would all
/// have passed that fixture while changing the path the request goes
/// to.
#[test]
fn gemini_model_id_is_validated_to_the_documented_charset_and_cap() {
    let shape = shape_for_provider("gemini");

    // Both ends of the cap are inclusive. The cap counts bytes, and an
    // accepted id is pure ASCII, so bytes and characters coincide here
    // rather than by accident.
    let at_cap = "m".repeat(128);
    let over_cap = "m".repeat(129);
    assert_eq!(
        shape.chat_path("", &at_cap),
        Ok(format!(
            "/v1beta/models/{at_cap}:streamGenerateContent?alt=sse"
        )),
        "128 bytes is inside the documented cap"
    );
    assert!(
        matches!(
            shape.chat_path("", &over_cap),
            Err(ProviderError::Protocol(_))
        ),
        "129 bytes is one over the documented cap"
    );

    // An empty id is refused; otherwise it would interpolate as
    // `models/:streamGenerateContent` and address a nameless model.
    assert!(
        matches!(shape.chat_path("", ""), Err(ProviderError::Protocol(_))),
        "an empty model id is refused"
    );

    // Every character outside the documented class is refused, not just
    // `/` and `.`. Each of these would change the path, the query or
    // the authority if it reached the format string. (`..` is absent
    // on purpose: `.` is in the class, and the next assertion covers
    // it.)
    for bad in [
        "/",
        "\\",
        "?",
        "#",
        "%",
        "&",
        "+",
        " ",
        "@",
        ":",
        "=",
        "~",
        "|",
        "*",
        "^",
        "\t",
        "\n",
        "é",
        "模型",
        "a/b",
        "a\\b",
        "a?b",
        "a#b",
        "a%2Fb",
        "a%00b",
        "a b",
        "a+b",
        "a@b",
        "a:b",
        "../..",
        "m/../other",
        "a/..",
    ] {
        assert!(
            matches!(shape.chat_path("", bad), Err(ProviderError::Protocol(_))),
            "{bad:?} is outside [A-Za-z0-9._-] and must be refused"
        );
    }

    // The whole documented class is accepted, every character of it,
    // and it lands in the path verbatim - which is only safe because
    // nothing outside the class reaches this point.
    let good = "Az09.-_az09.-_";
    assert_eq!(
        shape.chat_path("", good),
        Ok(format!(
            "/v1beta/models/{good}:streamGenerateContent?alt=sse"
        ))
    );

    // `.` is in the class, so `..` is a legal id - the class is not a
    // traversal filter. What makes it harmless is the suffix: the
    // interpolated segment is `..:streamGenerateContent`, never a bare
    // `..`, so it cannot name the parent directory. A reader who takes
    // "validated so it can never escape the path" to mean "dots are
    // rejected" is wrong about the first half of it, so both halves
    // are pinned here.
    for dots in [".", "..", "..."] {
        let path = shape
            .chat_path("", dots)
            .expect("dots are inside the documented class");
        // The real path segment is the last `/`-delimited piece, with
        // the `:streamGenerateContent?alt=sse` suffix still attached.
        let segment = path
            .split('/')
            .next_back()
            .expect("the path has a last segment");
        assert_eq!(segment, format!("{dots}:streamGenerateContent?alt=sse"));
        assert_ne!(
            segment, "..",
            "a segment that is exactly `..` would traverse to the parent"
        );
        assert_ne!(
            segment, ".",
            "a segment that is exactly `.` would be the same dir"
        );
    }

    // The caller's prefix is still honoured, so a validated id lands
    // under the configured base and nowhere else.
    assert_eq!(
        shape.chat_path("/proxy", "m"),
        Ok("/proxy/v1beta/models/m:streamGenerateContent?alt=sse".to_string())
    );
}

/// `docs/design/provider-matrix-v0.md` describes the checked-in test
/// root as carrying "SAN `IP:127.0.0.1` + `DNS:localhost`", and the TLS
/// bullet claims "hostname/IP verification enforced".
///
/// Both halves were unasserted. Every TLS fixture ran against
/// `127.0.0.1`, which is the one name in that list the IP path already
/// needed, so `DNS:localhost` was never presented to the verifier once -
/// a fixture regenerated without it would still pass every test. And
/// nothing ever asked whether a *wrong* name is refused, so a build
/// that stopped verifying would look identical: the success cases do
/// not distinguish "verified the right name" from "accepted any name".
///
/// One trusted roots file, three peers: the two names the loopback cert
/// claims, and a trusted certificate whose SAN covers only the IP name.
/// `127.0.0.2` is not bindable on macOS, so the wrong-name refusal uses
/// a second self-signed fixture from the same roots file instead; the
/// root demonstrably loaded for the success cases first, so the refusal
/// cannot be an unknown-authority failure: only the name is left to
/// reject.
#[test]
fn the_test_root_verifies_localhost_and_127_0_0_1_and_nothing_else() {
    std::env::set_var("WISP_TLS_EXTRA_ROOTS", roots_path());
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"secure\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

    // The documented IP SAN.
    let (base_url, _rx) = serve_tls_on("127.0.0.1", sse_response(sse).to_vec());
    let adapter = OpenAiAdapter::new(&ProviderConfig::new(&base_url, API_KEY, "mock-model"))
        .expect("https binds");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    assert_eq!(text_of(&chunks), "secure", "the IP SAN covers 127.0.0.1");

    // The documented DNS SAN - the half no fixture ever exercised.
    let (base_url, _rx) = serve_tls_on("localhost", sse_response(sse).to_vec());
    let adapter = OpenAiAdapter::new(&ProviderConfig::new(&base_url, API_KEY, "mock-model"))
        .expect("https binds");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(
        outcome,
        Ok(FinishReason::Stop),
        "the cert carries DNS:localhost, so the resolver name verifies"
    );
    assert_eq!(text_of(&chunks), "secure");

    // A trusted certificate whose SAN does not cover the requested name
    // is outside the certificate and must be refused closed as
    // `Transport` rather than served.
    let (base_url, _rx) = serve_tls_with(
        "localhost",
        &mismatch_cert_path(),
        &mismatch_key_path(),
        sse_response(sse).to_vec(),
    );
    let adapter =
        OpenAiAdapter::new(&ProviderConfig::new(&base_url, API_KEY, API_KEY)).expect("https binds");
    let (_, outcome) = collect(&adapter, &request());
    assert!(
        matches!(outcome, Err(ProviderError::Transport(_))),
        "a trusted certificate without the requested name is refused, got {outcome:?}"
    );
}

/// `https://` loopback with the checked-in test root: the vendored
/// TLS stack handshakes, verifies the IP SAN, and streams SSE over
/// the encrypted socket. The key/cert are test-only fixtures.
#[test]
fn https_loopback_streams_with_test_root() {
    std::env::set_var("WISP_TLS_EXTRA_ROOTS", roots_path());
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"secure\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let (base_url, request_rx) = serve_tls(sse_response(sse).to_vec());
    let adapter = OpenAiAdapter::new(&ProviderConfig::new(&base_url, API_KEY, "mock-model"))
        .expect("https binds");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(outcome, Ok(FinishReason::Stop));
    assert_eq!(text_of(&chunks), "secure");
    let raw = request_rx.recv_timeout(RECV_BOUND).expect("request sent");
    assert!(
        raw.starts_with("POST /chat/completions HTTP/1.1\r\n"),
        "got {raw:?}"
    );
}

/// `https://` against a plain-`http` mock fails the handshake as
/// `Transport` (retryable upstream), never as a framing verdict and
/// never by sending plaintext secrets past the ClientHello.
#[test]
fn https_against_plain_mock_fails_transport() {
    let mock = serve(move |_, stream| {
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        stream.flush().unwrap();
    });
    let url = mock.base_url.replacen("http://", "https://", 1);
    let adapter =
        OpenAiAdapter::new(&ProviderConfig::new(&url, API_KEY, "mock-model")).expect("https binds");
    let (_, outcome) = collect(&adapter, &request());
    assert!(
        matches!(outcome, Err(ProviderError::Transport(_))),
        "got {outcome:?}"
    );
}

/// TLS fixture: `TcpListener` upgraded with a rustls server using
/// the checked-in loopback cert. Reads one HTTP request head, then
/// serves canned bytes over the encrypted socket.
fn serve_tls(response: Vec<u8>) -> (String, mpsc::Receiver<String>) {
    serve_tls_on("127.0.0.1", response)
}

/// As `serve_tls`, but bound to (and advertised as) `host`, so a test
/// can drive the peer under a name the checked-in cert does or does
/// not cover.
fn serve_tls_on(host: &str, response: Vec<u8>) -> (String, mpsc::Receiver<String>) {
    serve_tls_with(host, &cert_path(), &key_path(), response)
}

/// As `serve_tls_on`, with explicit certificate and key fixtures so a
/// test can present a trusted certificate for another SAN.
fn serve_tls_with(
    host: &str,
    cert: &str,
    key: &str,
    response: Vec<u8>,
) -> (String, mpsc::Receiver<String>) {
    let cert_pem = std::fs::read(cert).expect("test cert");
    let key_pem = std::fs::read(key).expect("test key");
    let certs: Vec<rustls::pki_types::CertificateDer> =
        rustls_pemfile::certs(&mut cert_pem.as_slice())
            .collect::<Result<_, _>>()
            .expect("cert parses");
    let key = rustls_pemfile::private_key(&mut key_pem.as_slice())
        .expect("key parses")
        .expect("key present");
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("server config");
    let listener = TcpListener::bind((host, 0)).expect("mock binds loopback");
    let port = listener.local_addr().expect("mock has addr").port();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (stream, _) = listener.accept().expect("mock accepts");
        stream
            .set_read_timeout(Some(RECV_BOUND))
            .expect("mock timeout");
        let connection =
            rustls::ServerConnection::new(std::sync::Arc::new(config)).expect("server connection");
        let mut tls = rustls::StreamOwned::new(connection, stream);
        let mut head = Vec::new();
        let mut piece = [0u8; 1024];
        loop {
            let n = tls.read(&mut piece).expect("mock reads head");
            assert!(n > 0, "client closed before sending head");
            head.extend_from_slice(&piece[..n]);
            if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                let head_text = String::from_utf8(head[..i].to_vec()).expect("head is ASCII");
                tx.send(head_text).expect("harness receives");
                tls.write_all(&response).expect("mock writes");
                tls.flush().expect("mock flushes");
                return;
            }
        }
    });
    (format!("https://{host}:{port}"), rx)
}

/// Follow-up history renders byte-for-byte: the assistant turn
/// echoes its wire `tool_calls`, then one tool message per
/// result carries the correlation id. This is the R1 contract
/// the mock-turn tests assert against live request bodies.
#[test]
fn openai_followup_history_renders_byte_for_byte() {
    use provider::WireToolCall;
    let request = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: vec![
            ChatMessage {
                role: ChatRole::User,
                content: "run pwd".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::Assistant,
                content: "on it".to_string(),
                tool_call_id: None,
                tool_calls: vec![WireToolCall {
                    id: "call_1".to_string(),
                    name: "tool/shell".to_string(),
                    arguments: "{\"command\":\"pwd\"}".to_string(),
                }],
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::Tool,
                content: "/home/u".to_string(),
                tool_call_id: Some("call_1".to_string()),
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
        ],
        tools: Vec::new(),
    };
    let body = shape_for_provider("openai")
        .chat_body("m", &request)
        .expect("follow-up history renders");
    assert_eq!(
        body,
        "{\"model\":\"m\",\"stream\":true,\
         \"stream_options\":{\"include_usage\":true},\"messages\":[\
         {\"role\":\"user\",\"content\":\"run pwd\"},\
         {\"role\":\"assistant\",\"content\":\"on it\",\
         \"tool_calls\":[{\"id\":\"call_1\",\"type\":\"function\",\
         \"function\":{\"name\":\"tool/shell\",\
         \"arguments\":\"{\\\"command\\\":\\\"pwd\\\"}\"}}]},\
         {\"role\":\"tool\",\"content\":\"/home/u\",\"tool_call_id\":\"call_1\"}\
         ],\"tools\":[]}",
        "got {body}"
    );
}

/// A tool result must answer a call an assistant turn announced. This is
/// the exact corruption a second line spliced into a paused chain produced,
/// and per-message placement checks cannot see it: the id is well-formed and
/// the message sits in a legal position, so it rendered successfully and was
/// only refused by the remote provider.
#[test]
fn openai_orphan_tool_result_is_refused_at_render_time() {
    use provider::WireToolCall;
    let orphan = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: vec![
            ChatMessage {
                role: ChatRole::User,
                content: "do two things".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::Assistant,
                content: "on it".to_string(),
                tool_call_id: None,
                tool_calls: vec![WireToolCall {
                    id: "call_1".to_string(),
                    name: "tool/shell".to_string(),
                    arguments: "{}".to_string(),
                }],
                images: Vec::new(),
            },
            // A result for a call nobody announced.
            ChatMessage {
                role: ChatRole::Tool,
                content: "done".to_string(),
                tool_call_id: Some("call_2".to_string()),
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
        ],
        tools: Vec::new(),
    };
    let error = shape_for_provider("openai")
        .chat_body("m", &orphan)
        .expect_err("an orphan tool result never leaves the process");
    assert!(
        error.to_string().contains("no assistant turn announced"),
        "the refusal names the cause: {error}"
    );

    // A result that does answer the announced call still renders.
    let correlated = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: vec![
            ChatMessage {
                role: ChatRole::User,
                content: "do one thing".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::Assistant,
                content: "on it".to_string(),
                tool_call_id: None,
                tool_calls: vec![WireToolCall {
                    id: "call_1".to_string(),
                    name: "tool/shell".to_string(),
                    arguments: "{}".to_string(),
                }],
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::Tool,
                content: "done".to_string(),
                tool_call_id: Some("call_1".to_string()),
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
        ],
        tools: Vec::new(),
    };
    shape_for_provider("openai")
        .chat_body("m", &correlated)
        .expect("a correlated result renders");
}

/// Misplaced tool history is a caller bug: loud at render time,
/// never silently dropped or sent to the wrong field.
#[test]
fn openai_misplaced_tool_history_errors_loudly() {
    use provider::WireToolCall;
    let call = || WireToolCall {
        id: "call_1".to_string(),
        name: "tool/shell".to_string(),
        arguments: "{}".to_string(),
    };
    let shape = shape_for_provider("openai");
    // Tool message without correlation.
    let missing_id = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: vec![ChatMessage {
            role: ChatRole::Tool,
            content: "x".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images: Vec::new(),
        }],
        tools: Vec::new(),
    };
    assert!(shape.chat_body("m", &missing_id).is_err());
    // Correlation on a user message.
    let stray_id = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: vec![ChatMessage {
            role: ChatRole::User,
            content: "x".to_string(),
            tool_call_id: Some("call_1".to_string()),
            tool_calls: Vec::new(),
            images: Vec::new(),
        }],
        tools: Vec::new(),
    };
    assert!(shape.chat_body("m", &stray_id).is_err());
    // Echoed calls on a tool message.
    let stray_calls = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: vec![ChatMessage {
            role: ChatRole::Tool,
            content: "x".to_string(),
            tool_call_id: Some("call_1".to_string()),
            tool_calls: vec![call()],
            images: Vec::new(),
        }],
        tools: Vec::new(),
    };
    assert!(shape.chat_body("m", &stray_calls).is_err());
    // Empty id, control byte in name, over-long arguments.
    for bad in [
        WireToolCall {
            id: String::new(),
            ..call()
        },
        WireToolCall {
            name: "bad\nname".to_string(),
            ..call()
        },
        WireToolCall {
            arguments: "x".repeat(64 * 1024 + 1),
            ..call()
        },
    ] {
        let request = ChatRequest {
            thinking: ThinkingLevel::Off,
            model: "m".to_string(),
            messages: vec![ChatMessage {
                role: ChatRole::Assistant,
                content: String::new(),
                tool_call_id: None,
                tool_calls: vec![bad],
                images: Vec::new(),
            }],
            tools: Vec::new(),
        };
        assert!(shape.chat_body("m", &request).is_err());
    }
}

/// Follow-up history to Anthropic/Gemini renders as native tool
/// blocks (tool_use/tool_result, functionCall/functionResponse) —
/// never a silent text downgrade that would drop tool results the
/// model must observe. Orphan results still fail before any byte
/// is sent.
#[test]
fn non_openai_shapes_render_correlated_tool_history() {
    use provider::WireToolCall;
    let history = ChatRequest {
        thinking: ThinkingLevel::Off,
        model: "m".to_string(),
        messages: vec![
            ChatMessage {
                role: ChatRole::User,
                content: "hi".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::Assistant,
                content: String::new(),
                tool_call_id: None,
                tool_calls: vec![WireToolCall {
                    id: "call_1".to_string(),
                    name: "t".to_string(),
                    arguments: "{}".to_string(),
                }],
                images: Vec::new(),
            },
            ChatMessage {
                role: ChatRole::Tool,
                content: "ok".to_string(),
                tool_call_id: Some("call_1".to_string()),
                tool_calls: Vec::new(),
                images: Vec::new(),
            },
        ],
        tools: Vec::new(),
    };
    for provider in ["anthropic", "gemini"] {
        let body = shape_for_provider(provider)
            .chat_body("m", &history)
            .expect("correlated tool history renders");
        let native = if provider == "anthropic" {
            body.contains("\"type\":\"tool_use\"") && body.contains("\"type\":\"tool_result\"")
        } else {
            body.contains("\"functionCall\"") && body.contains("\"functionResponse\"")
        };
        assert!(native, "{provider} renders native tool blocks: {body}");
        // The same history with the announcing assistant turn removed
        // is an orphan and is refused before any byte is sent.
        let mut orphan = history.clone();
        orphan.messages.remove(1);
        let error = shape_for_provider(provider)
            .chat_body("m", &orphan)
            .expect_err("orphan tool history rejected");
        assert!(matches!(error, ProviderError::Protocol(_)), "got {error:?}");
    }
}

/// Feeds one SSE line pair (an `event:` header line plus its
/// `data:` payload) through the shape's parser the way the real
/// stream loop does: `is_terminal_line` absorbs the event header
/// and records `last_event`, then `line_chunks` reads the
/// payload. Gemini and OpenAI have no `event:` header, so the
/// event line is absent and only the payload is fed.
fn parse_line_pair(
    shape: &ApiShape,
    state: &mut SseStreamState,
    event_line: Option<&str>,
    data_line: &str,
) -> Result<Vec<Chunk>, ProviderError> {
    let cancel = CancelFlag::new();
    if let Some(event) = event_line {
        shape
            .is_terminal_line(state, event.as_bytes(), &cancel)
            .expect("event header parses");
    }
    shape.line_chunks(state, data_line.as_bytes(), "")
}

/// A documented blocked/refused/filtered finish reason must be a
/// distinguishable outcome, not the same `Protocol` string a
/// garbled SSE frame produces. The defect this pins (caught in
/// the audit's structural pass on
/// `crates/provider/src/shapes.rs:406-418,505-517,1158-1170`):
/// three narrow finish-reason whitelists sent Anthropic
/// `refusal` / `pause_turn`, Gemini `SAFETY` / `RECITATION` /
/// `MALFORMED_FUNCTION_CALL` / `TOO_MANY_TOOL_CALLS` /
/// `IMAGE_SAFETY`, and OpenAI `content_filter` into the same
/// `other =>` arm as a genuinely unknown reason. An operator
/// whose answer a safety filter blocked got "provider protocol:
/// unknown stop_reason: refusal" — a corrupt-wire diagnostic —
/// and the journal could not tell it from a garbled stream.
/// `ProviderError::Refused` separates them: same non-retryable
/// verdict (repeating a blocked request cannot succeed — the
/// operator has to change it), different taxonomy, different
/// `Display`.
///
/// An *undocumented* reason still stays `Protocol`: a peer that
/// sends a finish reason no vendor documents is a protocol
/// violation, not a safety verdict, and must not be laundered
/// into the permissive bucket.
#[test]
fn documented_blocked_finish_reasons_are_refused_not_protocol() {
    let shape = shape_for_provider("anthropic");
    for reason in ["refusal", "pause_turn"] {
        let data = format!("data: {{\"delta\":{{\"stop_reason\":\"{reason}\"}}}}\n");
        let error = parse_line_pair(
            &shape,
            &mut SseStreamState::default(),
            Some("event: message_delta"),
            &data,
        )
        .expect_err("a blocked stop_reason is an error");
        assert_eq!(
            error,
            ProviderError::Refused {
                reason: reason.to_string(),
                usage: None,
            },
            "anthropic {reason} is Refused, not Protocol"
        );
    }

    let shape = shape_for_provider("gemini");
    for reason in [
        "SAFETY",
        "RECITATION",
        "MALFORMED_FUNCTION_CALL",
        "TOO_MANY_TOOL_CALLS",
        "IMAGE_SAFETY",
    ] {
        let data = format!(
            "data: {{\"candidates\":[{{\"content\":{{\"parts\":[]}},\"finishReason\":\"{reason}\"}}]}}\n"
        );
        let error = parse_line_pair(&shape, &mut SseStreamState::default(), None, &data)
            .expect_err("a blocked finishReason is an error");
        assert_eq!(
            error,
            ProviderError::Refused {
                reason: reason.to_string(),
                usage: None,
            },
            "gemini {reason} is Refused, not Protocol"
        );
    }

    let shape = shape_for_provider("openai");
    let data = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n";
    let error = parse_line_pair(&shape, &mut SseStreamState::default(), None, data)
        .expect_err("a filtered finish_reason is an error");
    assert_eq!(
        error,
        ProviderError::Refused {
            reason: "content_filter".to_string(),
            usage: None,
        },
        "openai content_filter is Refused, not Protocol"
    );
}

/// The other half of the split: a finish reason no vendor
/// documents is a protocol violation and stays `Protocol`,
/// sanitized, so a malformed peer cannot smuggle tokens into
/// the diagnostic. This guards against the fix over-widening:
/// the permissive bucket only holds documented safety verdicts,
/// never arbitrary provider text.
#[test]
fn undocumented_finish_reasons_stay_protocol() {
    let shape = shape_for_provider("anthropic");
    let data = "data: {\"delta\":{\"stop_reason\":\"mystery_whitelist_gap\"}}\n";
    let error = parse_line_pair(
        &shape,
        &mut SseStreamState::default(),
        Some("event: message_delta"),
        data,
    )
    .expect_err("an undocumented stop_reason is an error");
    assert_eq!(
        error,
        ProviderError::Protocol("unknown reason mystery_whitelist_gap".to_string()),
        "undocumented anthropic reason stays Protocol"
    );

    let shape = shape_for_provider("gemini");
    let data =
        "data: {\"candidates\":[{\"content\":{\"parts\":[]},\"finishReason\":\"WHATEVER\"}]}\n";
    let error = parse_line_pair(&shape, &mut SseStreamState::default(), None, data)
        .expect_err("an undocumented finishReason is an error");
    assert_eq!(
        error,
        ProviderError::Protocol("unknown reason WHATEVER".to_string()),
        "undocumented gemini reason stays Protocol"
    );

    let shape = shape_for_provider("openai");
    let data = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"boss_fight\"}]}\n";
    let error = parse_line_pair(&shape, &mut SseStreamState::default(), None, data)
        .expect_err("an undocumented finish_reason is an error");
    assert_eq!(
        error,
        ProviderError::Protocol("unknown reason boss_fight".to_string()),
        "undocumented openai reason stays Protocol"
    );
}

/// `Display` reads as a content verdict, not wire corruption: an
/// operator whose turn was safety-filtered sees "provider
/// refused or filtered the answer", not "provider protocol".
/// The `Refused` payload is the provider's own token (sanitized
/// to printable ASCII), so the reason reaches the journal and
/// the operator can act on it.
#[test]
fn refused_displays_as_a_content_verdict_not_wire_corruption() {
    let refused = ProviderError::Refused {
        reason: "SAFETY".to_string(),
        usage: None,
    };
    let shown = refused.to_string();
    assert!(
        shown.contains("refused or filtered"),
        "Refused reads as a content verdict: {shown:?}"
    );
    assert!(
        shown.contains("SAFETY"),
        "the provider's own token survives into the message: {shown:?}"
    );
    assert!(
        !shown.contains("protocol"),
        "Refused must not read as wire corruption: {shown:?}"
    );

    // Control: a `Protocol` error keeps its corrupt-wire reading.
    let garbled = ProviderError::Protocol("unknown reason boss_fight".to_string());
    assert!(
        garbled.to_string().contains("protocol"),
        "Protocol still reads as wire corruption: {garbled}"
    );
}

/// An `input_json_delta` for a content block no `content_block_start`
/// announced must fail loudly, never attach to a guessed tool index:
/// the old `unwrap_or(block_index)` fallback read the content-block
/// index as a renumbered tool index, so fragments landed on the wrong
/// call (or a phantom one) and corrupted execution silently.
#[test]
fn anthropic_unannounced_block_delta_errors_loudly() {
    let anthropic_sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"role\":\"assistant\",\"usage\":{\"input_tokens\":3}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t1\",\"name\":\"get\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"x\\\"\"}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(anthropic_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let (_chunks, outcome) = collect(&adapter, &request());
    assert!(
        matches!(outcome, Err(ProviderError::Protocol(_))),
        "unannounced block delta is a loud protocol error, got {outcome:?}"
    );
}

/// All three shapes truncate model listings at one shared bound:
/// the OpenAI parser, the shape parsers, and the pricing overlay
/// must agree, so the bound lives in exactly one place.
#[test]
fn every_shape_truncates_models_at_the_shared_bound() {
    assert_eq!(provider::MAX_MODELS_LISTED, 1024);
    let mut doc = String::from("{\"data\":[");
    for index in 0..1026 {
        if index > 0 {
            doc.push(',');
        }
        doc.push_str(&format!("{{\"id\":\"m-{index}\"}}"));
    }
    doc.push_str("]}");
    for provider in ["openai", "anthropic"] {
        let ids = shape_for_provider(provider)
            .parse_models(doc.as_bytes())
            .expect("models parse");
        assert_eq!(
            ids.len(),
            provider::MAX_MODELS_LISTED,
            "{provider} truncates at the shared bound"
        );
        assert_eq!(ids[1023].id, "m-1023");
    }
    let float_models = shape_for_provider("mistral")
        .parse_models(
            br#"{"data":[{"id":"mistral-small","pricing":{"prompt":0.0001,"ratio":1.5}}]}"#,
        )
        .expect("decimal metadata in /models must parse");
    assert_eq!(float_models[0].id, "mistral-small");
    let opencode_hdrs = shape_for_provider("opencode-go")
        .auth_headers("sk-test", "opencode.ai")
        .expect("opencode headers");
    assert!(opencode_hdrs.contains("x-opencode-session: wisp-session"));
}

/// A JSON document fragmented across two `data:` lines is refused,
/// not concatenated: the parser's contract is one JSON document per
/// `data:` line (stricter than the SSE spec; no known provider
/// fragments payloads this way).
#[test]
fn split_json_across_data_lines_is_refused_not_concatenated() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\n",
        "data: \"}}]}\n\n",
        "data: [DONE]\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "openai", "");
    let (_chunks, outcome) = collect(&adapter, &request());
    assert!(
        matches!(outcome, Err(ProviderError::Protocol(_))),
        "fragmented data lines are a loud protocol error, got {outcome:?}"
    );
}

/// Two parallel calls to the SAME tool stay two calls.
///
/// Continuation detection keyed on the function NAME alone, so a
/// second `functionCall` named `lookup` in the same line was treated as
/// a fragment of the first: it emitted an empty id and name under the
/// SAME index, and `run_turn`'s assembler concatenated
/// `{"a":1}{"b":2}` — invalid JSON, so the whole turn failed with
/// "arguments are not valid JSON". Gemini sends each call in its own
/// part with complete arguments, so a real parallel-tool turn was
/// silently destroyed.
#[test]
fn two_parallel_calls_to_the_same_tool_stay_distinct() {
    let shape = ApiShape::Gemini;
    let mut state = SseStreamState::default();
    let line = br#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"lookup","args":{"a":1}}},{"functionCall":{"name":"lookup","args":{"b":2}}}],"role":"model"}}]}"#;
    let chunks = shape
        .line_chunks(&mut state, line, "")
        .expect("the line parses");
    let calls: Vec<(u32, String, String, String)> = chunks
        .iter()
        .filter_map(|chunk| match chunk {
            Chunk::ToolCallDelta {
                index,
                id,
                name,
                arguments,
            } => Some((*index, id.clone(), name.clone(), arguments.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls.len(),
        2,
        "one delta per distinct call, not a continuation: {calls:?}"
    );
    assert_ne!(calls[0].0, calls[1].0, "distinct tool indices: {calls:?}");
    for (index, id, name, args) in &calls {
        assert!(!id.is_empty(), "call {index} carries an id: {calls:?}");
        assert_eq!(name, "lookup", "call {index} carries its name");
        // Each call carries exactly ONE json object. The bug produced
        // `{"a":1}{"b":2}` when the assembler concatenated them, which
        // is not a single object — that is what failed the turn.
        assert_eq!(
            args.matches('{').count(),
            1,
            "call {index} is one object, not a concatenation: {args:?}"
        );
    }
}

/// Anthropic completion tokens are counted once, not once per delta.
///
/// Anthropic reports `output_tokens` as a RUNNING total on every
/// `message_delta`, and `run_turn` accumulates each `Chunk::Usage` with
/// `saturating_add`. Echoing the running total therefore counted the
/// same completion tokens again on every delta, so the journaled
/// `completion_tokens` — and the cost derived from it — grew with the
/// number of deltas rather than with the length of the answer.
#[test]
fn anthropic_completion_tokens_are_counted_once_across_deltas() {
    let shape = ApiShape::Anthropic;
    let mut state = SseStreamState::default();
    let mut total = 0u64;
    // A three-delta stream: the running total climbs 5, 12, 20.
    for running in [5u64, 12, 20] {
        // `is_terminal_line` is what records the `event:` field into
        // `last_event`; `line_chunks` reads it. Using both mirrors the
        // real stream reader rather than assuming `line_chunks` parses
        // event lines itself.
        let cancel = provider::CancelFlag::new();
        shape
            .is_terminal_line(&mut state, b"event: message_delta", &cancel)
            .expect("event line");
        let line = format!(
            "data: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":null}},\"usage\":{{\"output_tokens\":{running}}}}}"
        );
        let chunks = shape
            .line_chunks(&mut state, line.as_bytes(), "")
            .expect("the delta parses");
        for chunk in &chunks {
            if let Chunk::Usage(usage) = chunk {
                total += usage.completion_tokens;
            }
        }
    }
    assert_eq!(
        total,
        20,
        "the final running total is counted once, not summed per delta (5+12+20={})",
        5 + 12 + 20
    );
}

/// A Gemini tool-call turn keeps its ToolCalls finish.
///
/// Gemini emits a synthetic `ToolCalls` when it sees a `functionCall`
/// part, and a `STOP` finishReason after it. The progress accumulator
/// assigned unconditionally, so the later `STOP` REPLACED the
/// `ToolCalls`: the turn ended `Stop` with tool deltas already emitted,
/// and `finish_tool_calls` errored "provider emitted tool deltas
/// without a tool_calls finish". The adapter's comment always claimed
/// the first finish was kept.
#[test]
fn gemini_keeps_the_tool_calls_finish_a_stop_line_follows() {
    // One line carrying both, which is the order that exposed it.
    let gemini_sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"functionCall\":{\"name\":\"lookup\",\"args\":{\"a\":1}}}],\"role\":\"model\"},\"finishReason\":\"STOP\"}]}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(gemini_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "gemini", "");
    let (chunks, outcome) = collect(&adapter, &request());
    assert!(
        chunks
            .iter()
            .any(|chunk| matches!(chunk, Chunk::ToolCallDelta { .. })),
        "the tool call reaches the caller: {chunks:?}"
    );
    assert_eq!(
        outcome,
        Ok(FinishReason::ToolCalls),
        "the tool-call verdict survives the STOP line, so the assembler is not left with \
         pending deltas: {chunks:?}"
    );
}

/// A refused answer carries out the usage the provider billed for it.
///
/// `SAFETY` (and Anthropic's `refusal`) map to a refusal, which is an
/// `Err` — and an `Err` from the chunk parser discards the `Vec` it was
/// building, so the `usageMetadata`/`usage` block that ran after the
/// `?` never delivered its `Chunk::Usage` anywhere. A blocked answer is
/// still billed, and without the usage on the error those tokens were
/// invisible, so cost reporting under-counted every refusal.
#[test]
fn a_refused_answer_carries_the_usage_it_was_billed() {
    // Gemini: the usage arrives on the SAME line as the SAFETY verdict.
    let gemini_sse = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"blocked\"}],\"role\":\"model\"},\"finishReason\":\"SAFETY\"}],\"usageMetadata\":{\"promptTokenCount\":11,\"candidatesTokenCount\":2,\"totalTokenCount\":13}}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(gemini_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "gemini", "");
    let (_, outcome) = collect(&adapter, &request());
    match outcome {
        Err(ProviderError::Refused { reason, usage }) => {
            assert_eq!(reason, "SAFETY", "the provider's own token survives");
            let usage = usage.expect("the refusal carries its billed usage");
            assert_eq!(usage.prompt_tokens, 11, "prompt tokens survive the refusal");
            assert_eq!(
                usage.completion_tokens, 2,
                "completion tokens survive the refusal"
            );
            assert_eq!(usage.total_tokens, 13, "the total survives too");
        }
        other => panic!("expected a refusal carrying usage, got {other:?}"),
    }
}

/// Anthropic's refusal error carries usage accumulated across events.
///
/// Prompt/cache tokens arrive in `message_start`, and `output_tokens`
/// is a running total on `message_delta`. The refusal error must retain
/// both even though its own event cannot emit the accumulated chunks.
#[test]
fn an_anthropic_refusal_carries_cumulative_usage() {
    let anthropic_sse = concat!(
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"role":"assistant","usage":{"input_tokens":5,"cache_creation_input_tokens":3,"cache_read_input_tokens":2}}}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{},"usage":{"output_tokens":1}}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"refusal"},"usage":{"output_tokens":2}}"#,
        "\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(anthropic_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let (chunks, outcome) = collect(&adapter, &request());
    assert_eq!(
        total_usage(&chunks),
        Usage {
            prompt_tokens: 5,
            completion_tokens: 1,
            total_tokens: 0,
            cache_read_tokens: 2,
            cache_write_tokens: 3,
        },
        "the stream reports prompt/cache and the first completion increment"
    );
    match outcome {
        Err(ProviderError::Refused { reason, usage }) => {
            assert_eq!(reason, "refusal");
            assert_eq!(
                usage,
                Some(Usage {
                    prompt_tokens: 5,
                    completion_tokens: 2,
                    total_tokens: 0,
                    cache_read_tokens: 2,
                    cache_write_tokens: 3,
                }),
                "the refusal carries cumulative prompt/cache and running completion usage"
            );
        }
        other => panic!("expected a refusal carrying cumulative usage, got {other:?}"),
    }
}

/// A refusal with no usage stays distinguishable from a zero-token one.
///
/// `None` means the provider reported nothing; `Some(0)` would claim it
/// billed nothing. Collapsing the two would journal a fabricated zero
/// for every provider that sends no usage on a refusal.
#[test]
fn a_refusal_without_usage_reports_none_not_zero() {
    // Anthropic `refusal` with no usage block at all.
    let anthropic_sse = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"role\":\"assistant\"}}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"}}\n\n",
    );
    let mock = serve(move |_, stream| {
        stream.write_all(&sse_response(anthropic_sse)).unwrap();
        stream.flush().unwrap();
    });
    let adapter = shaped(&mock, "anthropic", "");
    let (_, outcome) = collect(&adapter, &request());
    match outcome {
        Err(ProviderError::Refused { reason, usage }) => {
            assert_eq!(reason, "refusal");
            assert!(
                usage.is_none(),
                "no reported usage is None, never a fabricated zero: {usage:?}"
            );
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn thinking_levels_parse_cycle_and_display() {
    let names = ["off", "minimal", "low", "medium", "high", "xhigh", "max"];
    for name in names {
        let level = ThinkingLevel::parse(name).expect("every level name parses");
        assert_eq!(level.to_string(), name, "display round-trips the name");
    }
    assert!(
        ThinkingLevel::parse("extreme").is_none(),
        "an unknown name is refused, never a guess"
    );
    assert!(
        ThinkingLevel::parse("").is_none(),
        "an empty name is refused"
    );
    // The cycle is the names in order, then back to off.
    let mut level = ThinkingLevel::Off;
    for name in names.iter().skip(1).chain(names.iter().take(1)) {
        level = level.next();
        assert_eq!(
            &level.to_string(),
            name,
            "the cycle follows the level order"
        );
    }
    assert_eq!(ThinkingLevel::default(), ThinkingLevel::Off);
}

#[test]
fn thinking_support_is_a_precise_family_match() {
    use ApiShape::{Anthropic, Gemini, OpenAi};
    // Supported: one family per shape, with dated and suffixed ids.
    for (shape, model) in [
        (OpenAi, "gpt-5-mini"),
        (OpenAi, "gpt-5-2025-08-07"),
        (Anthropic, "MiniMax-M3.1-Flash"),
        (OpenAi, "o3-mini"),
        (OpenAi, "o1-2024-12-17"),
        (OpenAi, "o4-mini"),
        (Anthropic, "claude-sonnet-4-5-20250929"),
        (Anthropic, "claude-opus-4-1"),
        (Anthropic, "claude-3-7-sonnet-20250219"),
        (Gemini, "gemini-2.5-flash"),
        (Gemini, "gemini-2.5-pro"),
    ] {
        assert!(
            thinking_supported(shape, model),
            "{model} on {shape:?} takes a thinking control"
        );
    }
    // Refused: capable-looking ids on the wrong shape, non-reasoning
    // families, and near-misses a substring match would admit.
    for (shape, model) in [
        (OpenAi, "gpt-4o"),
        (OpenAi, "gpt-4o-mini"),
        (OpenAi, "deepseek-reasoner"),
        (OpenAi, "grok-4"),
        (OpenAi, "claude-sonnet-4-5"),
        (Anthropic, "claude-3-5-sonnet-20241022"),
        (Anthropic, "gpt-5-mini"),
        (Gemini, "gemini-2.0-flash"),
        (Gemini, "gpt-5-mini"),
        (OpenAi, ""),
    ] {
        assert!(
            !thinking_supported(shape, model),
            "{model:?} on {shape:?} is refused the level rather than sent it"
        );
    }
}

#[test]
fn a_thinking_level_renders_on_all_three_wire_shapes() {
    let mut req = request();
    req.thinking = ThinkingLevel::Medium;
    let openai = ApiShape::OpenAi
        .chat_body("gpt-5-mini", &req)
        .expect("openai renders");
    assert!(
        openai.contains("\"reasoning_effort\":\"medium\""),
        "medium rides the OpenAI body as an effort name: {openai}"
    );
    let anthropic = ApiShape::Anthropic
        .chat_body("claude-sonnet-4-5", &req)
        .expect("anthropic renders");
    assert!(
        anthropic.contains("\"thinking\":{\"type\":\"enabled\",\"budget_tokens\":2048}"),
        "medium rides the Anthropic body as a thinking budget: {anthropic}"
    );
    let gemini = ApiShape::Gemini
        .chat_body("gemini-2.5-flash", &req)
        .expect("gemini renders");
    assert!(
        gemini.contains("\"thinkingBudget\":2048"),
        "medium rides the Gemini body as a thinking budget: {gemini}"
    );
}

#[test]
fn an_off_level_sends_byte_identical_bodies() {
    let plain = request();
    let mut off = request();
    off.thinking = ThinkingLevel::Off;
    for (shape, model) in [
        (ApiShape::OpenAi, "gpt-5-mini"),
        (ApiShape::Anthropic, "claude-sonnet-4-5"),
        (ApiShape::Gemini, "gemini-2.5-flash"),
    ] {
        let before = shape
            .chat_body(model, &plain)
            .expect("the plain body renders");
        let after = shape.chat_body(model, &off).expect("the off body renders");
        assert_eq!(
            before, after,
            "off sends exactly the bytes a request without thinking sends on {shape:?}"
        );
        assert!(
            !after.contains("reasoning_effort")
                && !after.contains("thinkingBudget")
                && !after.contains("\"thinking\""),
            "off carries no thinking parameter on {shape:?}: {after}"
        );
    }
}

#[test]
fn effort_names_clamp_to_what_each_family_accepts() {
    // The o-series takes low/medium/high only: out-of-range levels
    // clamp to the nearest supported name instead of 400ing.
    let mut req = request();
    req.thinking = ThinkingLevel::Minimal;
    let body = ApiShape::OpenAi
        .chat_body("o3-mini", &req)
        .expect("o3 renders");
    assert!(
        body.contains("\"reasoning_effort\":\"low\""),
        "minimal clamps to low on the o-series: {body}"
    );
    req.thinking = ThinkingLevel::Max;
    let body = ApiShape::OpenAi
        .chat_body("o3-mini", &req)
        .expect("o3 renders");
    assert!(
        body.contains("\"reasoning_effort\":\"high\""),
        "max clamps to high on the o-series: {body}"
    );
    // gpt-5 keeps the full range; max is the strongest effort on offer.
    req.thinking = ThinkingLevel::Minimal;
    let body = ApiShape::OpenAi
        .chat_body("gpt-5", &req)
        .expect("gpt-5 renders");
    assert!(
        body.contains("\"reasoning_effort\":\"minimal\""),
        "gpt-5 keeps minimal: {body}"
    );
    req.thinking = ThinkingLevel::Max;
    let body = ApiShape::OpenAi
        .chat_body("gpt-5", &req)
        .expect("gpt-5 renders");
    assert!(
        body.contains("\"reasoning_effort\":\"xhigh\""),
        "max is xhigh on gpt-5: {body}"
    );
}

#[test]
fn image_gen_round_trip() {
    // A base64 stub, not a real PNG: the provider returns text,
    // the CLI decodes and stores bytes.
    let payload = "iVBORw0KGgo=";
    let doc = format!(r#"{{"created":1,"data":[{{"b64_json":"{payload}"}}]}}"#);
    let mock = serve(move |_head, stream| {
        stream
            .write_all(&json_response(&doc))
            .expect("mock replies");
    });
    let adapter = OpenAiAdapter::new(&ProviderConfig::new(&mock.base_url, API_KEY, "gpt-image-1"))
        .expect("mock config binds");
    let request = ImageGenRequest {
        model: "gpt-image-1".to_string(),
        prompt: "a red circle".to_string(),
    };
    let images = adapter
        .generate_images(&request)
        .expect("generation parses");
    assert_eq!(images.len(), 1, "one image back");
    assert_eq!(images[0].data_base64, payload, "payload verbatim");
    let raw = mock
        .request
        .recv_timeout(RECV_BOUND)
        .expect("mock captures");
    assert!(
        raw.starts_with("POST /images/generations "),
        "images path: {raw}"
    );
    assert!(raw.contains(r#""model":"gpt-image-1""#), "model: {raw}");
    assert!(raw.contains(r#""prompt":"a red circle""#), "prompt: {raw}");
    assert!(raw.contains("b64_json"), "base64 format: {raw}");
    assert!(raw.contains("Authorization: Bearer"), "bearer auth: {raw}");
}

#[test]
fn image_gen_refuses_unknown_models_and_shapes() {
    let adapter = OpenAiAdapter::new(&ProviderConfig::new(
        "http://127.0.0.1:9",
        API_KEY,
        "gpt-image-1",
    ))
    .expect("mock config binds");
    // A chat model is not an image model: refused before any byte
    // is sent (port 9 is discard — a send would fail differently).
    let chat = ImageGenRequest {
        model: "gpt-4o".to_string(),
        prompt: "a red circle".to_string(),
    };
    assert!(
        matches!(
            adapter.generate_images(&chat),
            Err(ProviderError::Transport(_))
        ),
        "chat model refused"
    );
    let anthropic = OpenAiAdapter::with_shape(
        &ProviderConfig::new("http://127.0.0.1:9", API_KEY, "gpt-image-1"),
        ApiShape::Anthropic,
    )
    .expect("anthropic config binds");
    let request = ImageGenRequest {
        model: "gpt-image-1".to_string(),
        prompt: "a red circle".to_string(),
    };
    assert!(
        matches!(
            anthropic.generate_images(&request),
            Err(ProviderError::Transport(_))
        ),
        "non-OpenAI shape refused"
    );
}

/// An OpenAI-shape content stream that carries reasoning as an
/// inline `<think>` span (MiniMax M-series) must not reach the
/// turn assembler as text: the reasoning is not answer text, and
/// the tags are not prose. The spans are stripped across chunk
/// boundaries, including a tag that itself may straddle two lines.
#[test]
fn openai_shape_content_strips_inline_think_spans_when_composed() {
    use provider::SseStreamState;

    let shape = shape_for_provider("minimax");
    let mut state = SseStreamState::default();
    let mut seen = String::new();
    let lines = [
        b"data: {\"choices\":[{\"delta\":{\"content\":\"<think>We need \"},\"finish_reason\":null}]}".as_slice(),
        b"data: {\"choices\":[{\"delta\":{\"content\":\"to respond greetingly</thi\"},\"finish_reason\":null}]}".as_slice(),
        b"data: {\"choices\":[{\"delta\":{\"content\":\"nk>\"},\"finish_reason\":null}]}".as_slice(),
        b"data: {\"choices\":[{\"delta\":{\"content\":\"Hi! How can I \"},\"finish_reason\":null}]}".as_slice(),
        b"data: {\"choices\":[{\"delta\":{\"content\":\"help?\"},\"finish_reason\":\"stop\"}]}".as_slice(),
        b"data: [DONE]".as_slice(),
    ];
    for line in lines {
        for chunk in shape
            .line_chunks(&mut state, line, "")
            .expect("line parses")
        {
            if let Chunk::Text(text) = chunk {
                seen.push_str(&text);
            }
        }
    }
    assert_eq!(seen, "Hi! How can I help?");
}

/// A think open tag split across two chunks (`<thi` then `nk>`)
/// is still detected, and the bytes before it flush verbatim.
/// Content that merely begins with `<` and never forms a tag
/// keeps its characters (the held-back tail flushes on finish,
/// never disappears).
#[test]
fn openai_shape_think_filter_holds_back_split_tags_and_flushes_tail() {
    use provider::SseStreamState;

    let shape = shape_for_provider("openai");
    let mut state = SseStreamState::default();
    let mut seen = String::new();
    let lines = [
        b"data: {\"choices\":[{\"delta\":{\"content\":\"a <\"},\"finish_reason\":null}]}".as_slice(),
        b"data: {\"choices\":[{\"delta\":{\"content\":\"b <thi\"},\"finish_reason\":null}]}".as_slice(),
        b"data: {\"choices\":[{\"delta\":{\"content\":\"nk>internal</think>answer\"},\"finish_reason\":\"stop\"}]}".as_slice(),
    ];
    for line in lines {
        for chunk in shape
            .line_chunks(&mut state, line, "")
            .expect("line parses")
        {
            if let Chunk::Text(text) = chunk {
                seen.push_str(&text);
            }
        }
    }
    assert_eq!(
        seen, "a <b answer",
        "the split `<think>` still opens (its `</think>`-less payload \
         is dropped), the `<` before it is literal text, and the tail \
         before the finish is the answer's own characters"
    );
    // A literal trailing partial tag flushes as text on finish:
    // it was never a span, so it is answer text, not reasoning.
    let mut state = SseStreamState::default();
    let mut seen = String::new();
    let lines = [
        b"data: {\"choices\":[{\"delta\":{\"content\":\"left a <\"},\"finish_reason\":null}]}"
            .as_slice(),
        b"data: {\"choices\":[{\"delta\":{\"content\":\"\"},\"finish_reason\":\"length\"}]}"
            .as_slice(),
    ];
    for line in lines {
        for chunk in shape
            .line_chunks(&mut state, line, "")
            .expect("line parses")
        {
            if let Chunk::Text(text) = chunk {
                seen.push_str(&text);
            }
        }
    }
    assert_eq!(seen, "left a <", "the held `<` emits on finish");
}

/// A mid-stream provider error on an Anthropic stream surfaces its
/// type and message as the turn failure — it is not dropped into
/// the void by the allow-list gate, where the turn would then end
/// as truncation.
#[test]
fn anthropic_mid_stream_error_surfaces() {
    let shape = shape_for_provider("anthropic");
    let mut state = SseStreamState::default();
    // Stream a little text first, then the provider errors.
    let mut seen = String::new();
    let lines = [
        (
            "event: message_start",
            "data: {\"message\":{\"usage\":{\"input_tokens\":3}}}",
        ),
        (
            "event: content_block_start",
            "data: {\"content_block\":{\"type\":\"text\"}}",
        ),
        (
            "event: content_block_delta",
            "data: {\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}",
        ),
    ];
    for (event, data) in lines {
        for chunk in
            parse_line_pair(&shape, &mut state, Some(event), data).expect("preamble parses")
        {
            if let Chunk::Text(text) = chunk {
                seen.push_str(&text);
            }
        }
    }
    assert_eq!(seen, "hi");
    let error = parse_line_pair(
        &shape,
        &mut state,
        Some("event: error"),
        "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"capacity busy\"}}",
    )
    .expect_err("a mid-stream error ends the turn");
    assert!(matches!(error, ProviderError::Protocol(_)), "got {error:?}");
    let rendered = error.to_string();
    assert!(
        rendered.contains("overloaded_error") && rendered.contains("capacity busy"),
        "the provider's own detail surfaces: {rendered}"
    );
}

/// A stream that ends with `[DONE]` (or a marker-less close)
/// without a finish-reason line does not drop the think-tag held
/// tail: the bytes held behind a possible split tag flush as
/// answer text at the close, exactly as they do on a finish line.
#[test]
fn think_tail_flushes_at_stream_end_without_a_finish_line() {
    use provider::SseStreamState;

    let shape = shape_for_provider("openai");
    let mut state = SseStreamState::default();
    let lines = [
        b"data: {\"choices\":[{\"delta\":{\"content\":\"left a <\"},\"finish_reason\":null}]}"
            .as_slice(),
        b"data: {\"choices\":[{\"delta\":{\"content\":\"b <thi\"},\"finish_reason\":null}]}"
            .as_slice(),
    ];
    for line in lines {
        // No finish_reason ever reaches these chunks.
        for chunk in shape
            .line_chunks(&mut state, line, "")
            .expect("line parses")
        {
            if let Chunk::Finish(_) = chunk {
                panic!("no finish line was fed");
            }
        }
    }
    let tail = shape
        .flush_tail(&mut state)
        .expect("the held tail flushes at the close");
    assert_eq!(tail, "<thi", "the literal held bytes come out");
}

/// Duplicate and conflicting transfer framing is `Protocol`, not
/// `Transport`: a well-formed peer that writes bad headers has
/// misbehaved, and the verdict is never retried.
#[test]
fn header_framing_violations_are_protocol() {
    for headers in [
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 3\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nContent-Length: 4\r\n\r\n",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked\r\n\r\n",
    ] {
        let mock = {
            let body = headers.to_string();
            serve(move |_, stream| {
                stream.write_all(body.as_bytes()).unwrap();
                stream.flush().unwrap();
            })
        };
        let adapter = shaped(&mock, "openai", "/v1");
        let (_, outcome) = collect(&adapter, &request());
        assert!(
            matches!(outcome, Err(ProviderError::Protocol(_))),
            "framing violation reads Protocol, got {outcome:?}"
        );
    }
}

/// A provider that echoes the credential it was sent must not be able
/// to publish it through a diagnostic.
///
/// The HTTP body path compares every peer-echoed string against the
/// configured key; the stream path did not, so an Anthropic error
/// frame's message, a refusal reason, and an unknown finish reason
/// each carried the credential into the operator's terminal and into
/// the session journal. The shape half of the funnel catches the
/// well-known vendor prefixes; the exact half is what sees an opaque
/// key, which has no prefix to recognise — and it has to run before
/// the diagnostic cap truncates the peer text, or a key longer than
/// the cap is cut down to a shape neither half recognises.
#[test]
fn a_peer_echoed_credential_never_reaches_a_diagnostic() {
    let key = "opaque-credential-0123456789abcdef";
    let shape = ApiShape::Anthropic;
    let cancel = CancelFlag::new();

    // An Anthropic `event: error` frame quoting the credential.
    let state = &mut SseStreamState::default();
    shape
        .is_terminal_line(state, b"event: error", &cancel)
        .expect("event header parses");
    let payload = format!(
        "data: {{\"error\":{{\"type\":\"invalid_request_error\",\"message\":\"bad key {key}\"}}}}"
    );
    let error = shape
        .line_chunks(state, payload.as_bytes(), key)
        .expect_err("an error frame is a failure");
    let text = format!("{error:?}");
    assert!(
        !text.contains(key),
        "the credential reached the diagnostic: {text}"
    );

    // An unknown OpenAI finish reason quoting the credential.
    let shape = ApiShape::OpenAi;
    let state = &mut SseStreamState::default();
    let payload =
        format!("data: {{\"choices\":[{{\"finish_reason\":\"weird_{key}\",\"message\":{{}}}}]}}");
    let error = shape
        .line_chunks(state, payload.as_bytes(), key)
        .expect_err("an unknown finish reason is a failure");
    let text = format!("{error:?}");
    assert!(
        !text.contains(key),
        "the credential reached the diagnostic: {text}"
    );

    // A vendor-prefixed key is caught by the shape half even with no
    // adapter context at all: the funnel does not depend on knowing
    // the configured key to see a `sk-` run.
    let prefixed = "sk-ant-api03-0123456789abcdef0123456789";
    let shape = ApiShape::Anthropic;
    let state = &mut SseStreamState::default();
    shape
        .is_terminal_line(state, b"event: error", &cancel)
        .expect("event header parses");
    let payload = format!(
        "data: {{\"error\":{{\"type\":\"invalid_request_error\",\"message\":\"key {prefixed}\"}}}}"
    );
    let error = shape
        .line_chunks(state, payload.as_bytes(), "")
        .expect_err("an error frame is a failure");
    let text = format!("{error:?}");
    assert!(
        !text.contains(prefixed),
        "the prefixed credential reached the diagnostic: {text}"
    );
    assert!(
        text.contains("[redacted]"),
        "the prefixed credential was redacted, not merely dropped: {text}"
    );
}

/// The support matrix is a contract, not prose drift: every provider the
/// adapter advertises appears in it, the capability columns stay present,
/// and opt-in live checks stay documented as outside the offline gates.
#[test]
fn support_matrix_doc_names_every_known_provider_and_capability() {
    const DOC: &str = include_str!("../../../docs/design/provider-support-matrix-v0.md");
    for (provider, _) in known_providers() {
        let token = format!("`");
        assert!(
            DOC.contains(&format!("{token}{provider}{token}")),
            "support matrix omits known provider {provider}"
        );
    }
    for column in [
        "Wire shape",
        "Auth",
        "Model discovery",
        "Streaming",
        "Tools",
        "Images",
        "Cancellation",
        "Usage",
    ] {
        assert!(
            DOC.contains(column),
            "support matrix lost capability column {column}"
        );
    }
    for shape in ["OpenAi", "Anthropic", "Gemini"] {
        assert!(
            DOC.contains(&format!("| {shape} |")),
            "support matrix lost wire shape {shape}"
        );
    }
    assert!(
        DOC.contains("WISP_LIVE_TEST=1") && DOC.contains("live-provider.yml"),
        "support matrix names the opt-in live path"
    );
    assert!(
        DOC.contains("opt-in") && DOC.contains("offline"),
        "support matrix keeps live checks outside offline gates"
    );
}
