//! Credential-gated live OpenAI-compatible smoke.
//!
//! This test is intentionally ignored. It performs exactly one request
//! only when the operator explicitly opts in and supplies all settings:
//!
//! ```text
//! WISP_LIVE_TEST=1 \
//! WISP_LIVE_TEST_BASE_URL=https://.../v1/ \
//! WISP_LIVE_TEST_MODEL=... \
//! WISP_LIVE_TEST_API_KEY=... \
//! cargo test -p cli --test live_provider --locked --offline -- --ignored
//! ```
//!
//! Missing opt-in/configuration is an explicit skip; a selected but
//! unavailable provider fails loudly. Ordinary gates never invoke it.

use std::time::Duration;

#[test]
#[ignore = "requires explicit WISP_LIVE_TEST=1 and provider credentials"]
fn one_live_openai_compatible_request() {
    if std::env::var("WISP_LIVE_TEST").as_deref() != Ok("1") {
        eprintln!("live smoke skipped: set WISP_LIVE_TEST=1 to opt in");
        return;
    }
    let base = required("WISP_LIVE_TEST_BASE_URL");
    let model = required("WISP_LIVE_TEST_MODEL");
    let key = required("WISP_LIVE_TEST_API_KEY");
    let config = provider::ProviderConfig {
        base_url: base,
        api_key: key,
        model: model.clone(),
        connect_timeout: Duration::from_secs(10),
        idle_timeout: Duration::from_secs(30),
    };
    let adapter = provider::OpenAiAdapter::new(&config)
        .expect("live OpenAI-compatible adapter configuration is valid");
    let request = provider::ChatRequest {
        model: model.clone(),
        messages: vec![provider::ChatMessage {
            role: provider::ChatRole::User,
            content: "Reply with exactly: wisp-live-smoke".to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images: Vec::new(),
        }],
        tools: Vec::new(),
        thinking: provider::ThinkingLevel::Off,
    };
    let mut text = String::new();
    let mut requests = 0_u32;
    let finish = adapter
        .stream(&request, &provider::CancelFlag::new(), &mut |chunk| {
            requests += 1;
            if let provider::Chunk::Text(fragment) = chunk {
                text.push_str(&fragment);
            }
        })
        .expect("one selected live request succeeds");
    assert!(requests > 0, "live provider returned no chunks");
    assert_eq!(finish, provider::FinishReason::Stop);
    assert!(!text.trim().is_empty(), "live provider returned no text");
}

fn required(name: &str) -> String {
    match std::env::var(name) {
        Ok(value) if !value.trim().is_empty() => value,
        _ => panic!("live smoke selected but {name} is missing or empty"),
    }
}
