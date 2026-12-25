//! Strict paid-reservation admission for the headless spend cap.
//!
//! Strict `--max-budget-usd` only admits a physical route whose complete
//! request and billing terms can be bounded before dispatch. v0 supports
//! the canonical Anthropic Messages route with a Wisp API-key credential,
//! positive tariff rows, text/tool/thinking requests, no images, and the
//! fixed `max_tokens` output bound the shape already sends. Everything
//! else refuses with the generic unenforceable message and suggests the
//! estimated `--stop-after-budget-usd` threshold.

use crate::session::{LiveProvider, LiveSource};

/// Refusal shared by admission and the early turn gate when a strict
/// paid request would carry image parts.
pub(crate) const PAID_IMAGE_REFUSAL: &str = "spend cap unenforceable: strict paid reservations do not cover image inputs. Use --stop-after-budget-usd for an estimated between-request threshold";

/// Maps a resolved credential source to the adapter's route kind.
pub(crate) fn credential_kind(auth: config::credentials::AuthSource) -> provider::CredentialKind {
    match auth {
        config::credentials::AuthSource::ApiKey => provider::CredentialKind::ApiKey,
        config::credentials::AuthSource::OAuth => provider::CredentialKind::OAuth,
        config::credentials::AuthSource::External => provider::CredentialKind::External,
        config::credentials::AuthSource::Keyless => provider::CredentialKind::Keyless,
    }
}

fn http_adapter(provider: &LiveProvider) -> Option<&provider::OpenAiAdapter> {
    match &provider.source {
        LiveSource::Http(adapter) => Some(adapter),
        LiveSource::Plugin(_) | LiveSource::Virtual => None,
    }
}

fn unsupported_ceiling(pair: &str, detail: &str) -> String {
    format!(
        "spend cap unenforceable: {pair} has no verified per-request cost ceiling ({detail}). Use --stop-after-budget-usd for an estimated between-request threshold"
    )
}

/// Tariff snapshot selected for one supported physical route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PaidRouteQuote {
    pub(crate) tariff_source: &'static str,
    pub(crate) pricing_version: u32,
    pub(crate) fetched_at: u64,
    pub(crate) rates: provider::Rates,
    pub(crate) output_token_ceiling: u64,
}

/// Admission result: the recorded snapshot data plus the bounded request
/// shape and reserved ceiling.
#[derive(Debug, Clone)]
pub(crate) struct PaidAdmission {
    pub(crate) tariff_source: &'static str,
    pub(crate) pricing_version: u32,
    pub(crate) fetched_at: u64,
    pub(crate) rates: provider::Rates,
    pub(crate) input_token_ceiling: u64,
    pub(crate) output_token_ceiling: u64,
    pub(crate) wire_bytes: u64,
    pub(crate) messages: u64,
    pub(crate) tools: u64,
    pub(crate) reserved_micro: u64,
    pub(crate) thinking: String,
}

/// Checks the physical route against strict paid support and returns the
/// tariff snapshot its requests must be admitted and settled under.
pub(crate) fn paid_route_quote(
    provider: &LiveProvider,
    overlay: &provider::PricingOverlay,
    now: u64,
) -> Result<PaidRouteQuote, String> {
    let pair = format!("{}/{}", provider.name, provider.model);
    let normalized = config::credentials::normalize_provider(&provider.name);
    if normalized.as_deref() != Some("anthropic") {
        return Err(unsupported_ceiling(
            &pair,
            "only the canonical anthropic route has a bounded request shape and tariff",
        ));
    }
    let Some(adapter) = http_adapter(provider) else {
        return Err(unsupported_ceiling(
            &pair,
            "request shape is not a built-in HTTP adapter",
        ));
    };
    if adapter.shape() != provider::ApiShape::Anthropic
        || provider::shape_for_provider("anthropic") != provider::ApiShape::Anthropic
    {
        return Err(unsupported_ceiling(
            &pair,
            "wire shape is not the fixed-output Anthropic Messages shape",
        ));
    }
    let Some(canonical) = provider::default_base_url("anthropic") else {
        return Err(unsupported_ceiling(
            &pair,
            "canonical endpoint is unavailable",
        ));
    };
    if !adapter.matches_base_url(canonical) {
        return Err(unsupported_ceiling(
            &pair,
            "endpoint override is not a canonical priced route",
        ));
    }
    if adapter.credential() != provider::CredentialKind::ApiKey {
        return Err(unsupported_ceiling(
            &pair,
            "credential is not a Wisp API key on the canonical route",
        ));
    }
    let output_token_ceiling = u64::from(provider::ANTHROPIC_DEFAULT_MAX_TOKENS);
    let overlay_row = overlay
        .rates
        .iter()
        .any(|rate| rate.id.eq_ignore_ascii_case(&provider.model));
    if overlay_row {
        if !provider::tariff_overlay_fresh(overlay, now) {
            return Err(format!(
                "spend cap unenforceable: {pair} tariff snapshot is stale or undated (registry pricing older than {} seconds). Run `wisp models {} --refresh` or use --stop-after-budget-usd for an estimated between-request threshold",
                provider::TARIFF_OVERLAY_MAX_AGE_SECS,
                normalized.as_deref().unwrap_or(&provider.name),
            ));
        }
        let Some(rates) = provider::overlay_rates(&provider.model, overlay) else {
            return Err(unsupported_ceiling(
                &pair,
                "registry tariff row is not a positive paid rate",
            ));
        };
        return Ok(PaidRouteQuote {
            tariff_source: "registry",
            pricing_version: provider::PRICING_OVERLAY_VERSION,
            fetched_at: overlay.fetched_at.unwrap_or(0),
            rates,
            output_token_ceiling,
        });
    }
    if !provider.model.to_ascii_lowercase().contains("claude") {
        return Err(unsupported_ceiling(
            &pair,
            "model has no Anthropic tariff row",
        ));
    }
    let Some(rates) = provider::static_rates(&provider.model) else {
        return Err(unsupported_ceiling(
            &pair,
            "model has no positive paid tariff row",
        ));
    };
    Ok(PaidRouteQuote {
        tariff_source: "builtin",
        pricing_version: provider::PRICING_VERSION,
        fetched_at: 0,
        rates,
        output_token_ceiling,
    })
}

/// The exact request the adapter will serialize on the wire: tool names
/// containing `/` are rewritten to `__` for hosts that reject slashes.
/// Admission and dispatch share this seam so the counted body is the
/// body that is sent.
pub(crate) fn wire_request_for_adapter(
    adapter: &provider::OpenAiAdapter,
    request: &provider::ChatRequest,
) -> (
    provider::ChatRequest,
    std::collections::BTreeMap<String, String>,
) {
    let sanitize_slash = matches!(
        adapter.host(),
        "openrouter.ai"
            | "api.mistral.ai"
            | "generativelanguage.googleapis.com"
            | "api.anthropic.com"
            | "integrate.api.nvidia.com"
    );
    if !sanitize_slash {
        return (request.clone(), std::collections::BTreeMap::new());
    }
    let mut wire_to_internal = std::collections::BTreeMap::new();
    let mut rewritten = request.clone();
    for tool in &mut rewritten.tools {
        if tool.name.contains('/') {
            let wire = tool.name.replace('/', "__");
            wire_to_internal.insert(wire.clone(), tool.name.clone());
            tool.name = wire;
        }
    }
    for message in &mut rewritten.messages {
        for call in &mut message.tool_calls {
            if call.name.contains('/') {
                let wire = call.name.replace('/', "__");
                wire_to_internal
                    .entry(wire.clone())
                    .or_insert_with(|| call.name.clone());
                call.name = wire;
            }
        }
    }
    (rewritten, wire_to_internal)
}

/// Serializes the request exactly as dispatch will send it for cost bounds.
pub(crate) fn wire_chat_body(
    adapter: &provider::OpenAiAdapter,
    model: &str,
    request: &provider::ChatRequest,
) -> Result<String, String> {
    let (wire, _) = wire_request_for_adapter(adapter, request);
    adapter
        .shape()
        .chat_body(model, &wire)
        .map_err(|error| error.to_string())
}

/// Checks one paid request shape and computes its recorded snapshot,
/// token ceilings and reserved micro-USD ceiling.
pub(crate) fn paid_admission(
    provider: &LiveProvider,
    overlay: &provider::PricingOverlay,
    messages: &[provider::ChatMessage],
    tools: &[provider::ToolDef],
    model: &str,
    thinking: provider::ThinkingLevel,
    now: u64,
) -> Result<PaidAdmission, String> {
    let quote = paid_route_quote(provider, overlay, now)?;
    let pair = format!("{}/{}", provider.name, provider.model);
    let Some(adapter) = http_adapter(provider) else {
        return Err(unsupported_ceiling(
            &pair,
            "request shape is not a built-in HTTP adapter",
        ));
    };
    if model != provider.model.as_str() {
        return Err(unsupported_ceiling(
            &pair,
            "request model differs from the priced physical route",
        ));
    }
    if messages.iter().any(|message| !message.images.is_empty()) {
        return Err(PAID_IMAGE_REFUSAL.to_string());
    }
    let request = provider::ChatRequest {
        model: model.to_string(),
        messages: messages.to_vec(),
        tools: tools.to_vec(),
        thinking,
    };
    let body = wire_chat_body(adapter, model, &request)?;
    if !body.contains(&format!(
        "\"max_tokens\":{}",
        provider::ANTHROPIC_DEFAULT_MAX_TOKENS
    )) {
        return Err(
            "spend cap unenforceable: supported request shape is missing the fixed Anthropic output bound"
                .to_string(),
        );
    }
    let wire_bytes = body.len() as u64;
    let message_count = messages.len() as u64;
    let tool_count = tools.len() as u64;
    let input_token_ceiling =
        provider::request_input_token_ceiling(wire_bytes, message_count, tool_count);
    let output_token_ceiling = quote.output_token_ceiling;
    let reserved_micro =
        provider::ceiling_cost_micro(&quote.rates, input_token_ceiling, output_token_ceiling);
    Ok(PaidAdmission {
        tariff_source: quote.tariff_source,
        pricing_version: quote.pricing_version,
        fetched_at: quote.fetched_at,
        rates: quote.rates,
        input_token_ceiling,
        output_token_ceiling,
        wire_bytes,
        messages: message_count,
        tools: tool_count,
        reserved_micro,
        thinking: thinking.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        paid_admission, paid_route_quote, wire_chat_body, LiveProvider, LiveSource,
        PAID_IMAGE_REFUSAL,
    };
    use provider::{ApiShape, ChatImage, ChatMessage, ChatRequest, ChatRole, CredentialKind};
    use provider::{PricingOverlay, ThinkingLevel, ToolDef, Usage};

    fn canonical_anthropic(model: &str, credential: CredentialKind) -> LiveProvider {
        paid_provider(
            "anthropic",
            model,
            provider::default_base_url("anthropic").expect("canonical anthropic URL"),
            ApiShape::Anthropic,
            credential,
        )
    }

    fn paid_provider(
        provider_name: &str,
        model: &str,
        base_url: &str,
        shape: ApiShape,
        credential: CredentialKind,
    ) -> LiveProvider {
        let adapter = provider::OpenAiAdapter::with_shape(
            &provider::ProviderConfig::new(base_url, "fixture-key", provider::UNSET_MODEL),
            shape,
        )
        .expect("fixture adapter builds")
        .with_credential(credential);
        LiveProvider {
            name: provider_name.to_string(),
            model: model.to_string(),
            source: LiveSource::Http(adapter),
        }
    }

    fn message(role: ChatRole, content: &str) -> ChatMessage {
        ChatMessage {
            role,
            content: content.to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images: Vec::new(),
        }
    }

    fn tool(name: &str) -> ToolDef {
        ToolDef {
            name: name.to_string(),
            description: "read \"stuff\"\ncarefully".to_string(),
            parameters_json: r#"{"type":"object","properties":{"path":{"type":"string"}}}"#
                .to_string(),
        }
    }

    #[test]
    fn supported_route_requires_canonical_anthropic_api_key_route() {
        let overlay = PricingOverlay::default();
        let now = 1_000_000;
        let quote = paid_route_quote(
            &canonical_anthropic("claude-sonnet-4", CredentialKind::ApiKey),
            &overlay,
            now,
        )
        .expect("canonical anthropic api-key route is supported");
        assert_eq!(quote.tariff_source, "builtin");
        assert_eq!(quote.pricing_version, provider::PRICING_VERSION);
        assert_eq!(quote.fetched_at, 0);
        assert_eq!(
            quote.rates,
            provider::static_rates("claude-sonnet-4").expect("static rates")
        );
        assert_eq!(quote.output_token_ceiling, 4096);

        for credential in [
            CredentialKind::Unspecified,
            CredentialKind::OAuth,
            CredentialKind::External,
            CredentialKind::Keyless,
        ] {
            let error = paid_route_quote(
                &canonical_anthropic("claude-sonnet-4", credential),
                &overlay,
                now,
            )
            .expect_err("non-API-key credential cannot use a paid hard cap");
            assert!(
                error
                    .contains("anthropic/claude-sonnet-4 has no verified per-request cost ceiling"),
                "{error}"
            );
            assert!(error.contains("--stop-after-budget-usd"), "{error}");
        }
        let custom = paid_provider(
            "anthropic",
            "claude-sonnet-4",
            "http://127.0.0.1:9/v1",
            ApiShape::Anthropic,
            CredentialKind::ApiKey,
        );
        assert!(paid_route_quote(&custom, &overlay, now).is_err());
        let wrong_shape = paid_provider(
            "anthropic",
            "claude-sonnet-4",
            provider::default_base_url("anthropic").expect("canonical URL"),
            ApiShape::OpenAi,
            CredentialKind::ApiKey,
        );
        assert!(paid_route_quote(&wrong_shape, &overlay, now).is_err());
        let plan = paid_provider(
            "minimax-coding-plan",
            "MiniMax-M3.1-Flash",
            "https://api.minimax.io/anthropic",
            ApiShape::Anthropic,
            CredentialKind::ApiKey,
        );
        assert!(paid_route_quote(&plan, &overlay, now).is_err());
        assert!(paid_route_quote(
            &canonical_anthropic("MiniMax-M3.1-Flash", CredentialKind::ApiKey),
            &overlay,
            now
        )
        .is_err());
        assert!(paid_route_quote(
            &canonical_anthropic("gpt-4o", CredentialKind::ApiKey),
            &overlay,
            now
        )
        .is_err());
        assert!(paid_route_quote(
            &canonical_anthropic("claude-unlisted", CredentialKind::ApiKey),
            &overlay,
            now
        )
        .is_err());
    }

    #[test]
    fn tariff_overlay_must_be_fresh_dated_and_positive() {
        let now = 10_000_000;
        let provider = canonical_anthropic("claude-sonnet-4", CredentialKind::ApiKey);
        let fresh = provider::parse_overlay(
            format!(
                r#"{{"source":"models.dev","fetched_at":{},"rates":{{"claude-sonnet-4":{{"prompt":1000,"completion":2000}}}}}}"#,
                now - 60
            )
            .as_bytes(),
        );
        let quote = paid_route_quote(&provider, &fresh, now).expect("fresh overlay is a tariff");
        assert_eq!(quote.tariff_source, "registry");
        assert_eq!(quote.pricing_version, provider::PRICING_OVERLAY_VERSION);
        assert_eq!(quote.fetched_at, now - 60);
        assert_eq!(quote.rates.prompt_per_million_micro, 1000);
        assert_eq!(quote.rates.cache_write_per_million_micro, 2000);

        let stale = provider::parse_overlay(
            format!(
                r#"{{"source":"models.dev","fetched_at":{},"rates":{{"claude-sonnet-4":{{"prompt":1000,"completion":2000}}}}}}"#,
                now - provider::TARIFF_OVERLAY_MAX_AGE_SECS - 1
            )
            .as_bytes(),
        );
        let error = paid_route_quote(&provider, &stale, now)
            .expect_err("a stale overlay cannot surrender the paid cap");
        assert!(
            error.contains("tariff snapshot is stale or undated"),
            "{error}"
        );
        let undated = provider::parse_overlay(
            r#"{"rates":{"claude-sonnet-4":{"prompt":1000,"completion":2000}}}"#.as_bytes(),
        );
        let error = paid_route_quote(&provider, &undated, now)
            .expect_err("an undated overlay cannot surrender the paid cap");
        assert!(
            error.contains("tariff snapshot is stale or undated"),
            "{error}"
        );
        let zero = provider::parse_overlay(
            format!(
                r#"{{"source":"models.dev","fetched_at":{},"rates":{{"claude-sonnet-4":{{"prompt":0,"completion":2000}}}}}}"#,
                now
            )
            .as_bytes(),
        );
        let error = paid_route_quote(&provider, &zero, now)
            .expect_err("a zero-price overlay row is not a paid tariff");
        assert!(error.contains("not a positive paid rate"), "{error}");
    }

    #[test]
    fn admission_bound_uses_wire_body_rewrite_and_refuses_images() {
        let now = 10_000_000;
        let provider = canonical_anthropic("claude-sonnet-4", CredentialKind::ApiKey);
        let overlay = PricingOverlay::default();
        let messages = vec![message(ChatRole::User, "hello \"world\"")];
        let tools = vec![tool("fs/read")];
        let admission = paid_admission(
            &provider,
            &overlay,
            &messages,
            &tools,
            "claude-sonnet-4",
            ThinkingLevel::Off,
            now,
        )
        .expect("text and tools are bounded");
        assert_eq!(admission.tariff_source, "builtin");
        assert_eq!(admission.thinking, "off");
        assert_eq!(admission.output_token_ceiling, 4096);
        assert_eq!(admission.messages, 1);
        assert_eq!(admission.tools, 1);
        assert_eq!(
            admission.input_token_ceiling,
            admission.wire_bytes
                + provider::PAID_REQUEST_OVERHEAD_TOKENS
                + provider::PAID_MESSAGE_OVERHEAD_TOKENS
                + provider::PAID_TOOL_OVERHEAD_TOKENS
        );
        assert_eq!(
            admission.reserved_micro,
            provider::ceiling_cost_micro(
                &admission.rates,
                admission.input_token_ceiling,
                admission.output_token_ceiling
            )
        );
        let adapter = match &provider.source {
            LiveSource::Http(adapter) => adapter,
            _ => panic!("fixture is HTTP"),
        };
        let request = ChatRequest {
            model: "claude-sonnet-4".to_string(),
            messages: messages.clone(),
            tools: tools.clone(),
            thinking: ThinkingLevel::Off,
        };
        let body = wire_chat_body(adapter, "claude-sonnet-4", &request).expect("body serializes");
        assert_eq!(body.len() as u64, admission.wire_bytes);
        assert!(body.contains("\"max_tokens\":4096"), "{body}");
        assert!(body.contains("\"name\":\"fs__read\""), "{body}");
        assert!(!body.contains("fs/read"), "{body}");
        assert!(body.contains("read \\\"stuff\\\"\\ncarefully"), "{body}");

        let thinking = paid_admission(
            &provider,
            &overlay,
            &messages,
            &tools,
            "claude-sonnet-4",
            ThinkingLevel::Max,
            now,
        )
        .expect("thinking is bounded by max_tokens");
        assert_eq!(thinking.thinking, "max");
        assert_eq!(thinking.output_token_ceiling, 4096);
        assert!(thinking.wire_bytes > admission.wire_bytes);
        let thinking_request = ChatRequest {
            model: "claude-sonnet-4".to_string(),
            messages: messages.clone(),
            tools: tools.clone(),
            thinking: ThinkingLevel::Max,
        };
        let thinking_body = wire_chat_body(adapter, "claude-sonnet-4", &thinking_request)
            .expect("thinking body serializes");
        assert!(
            thinking_body.contains("\"budget_tokens\":3072"),
            "{thinking_body}"
        );
        assert!(
            thinking_body.contains("\"max_tokens\":4096"),
            "{thinking_body}"
        );

        let mut with_image = messages.clone();
        with_image[0].images.push(ChatImage {
            media_type: "image/png".to_string(),
            data_base64: "aGVsbG8=".to_string(),
        });
        let error = paid_admission(
            &provider,
            &overlay,
            &with_image,
            &tools,
            "claude-sonnet-4",
            ThinkingLevel::Off,
            now,
        )
        .expect_err("images are outside the supported paid request shape");
        assert_eq!(error, PAID_IMAGE_REFUSAL);

        let error = paid_admission(
            &provider,
            &overlay,
            &messages,
            &tools,
            "claude-opus-4",
            ThinkingLevel::Off,
            now,
        )
        .expect_err("a different model than the priced route is refused");
        assert!(error.contains("request model differs"), "{error}");
    }

    #[test]
    fn reconciliation_profiles_fit_the_reserved_ceiling_and_overruns_show() {
        let now = 10_000_000;
        let provider = canonical_anthropic("claude-sonnet-4", CredentialKind::ApiKey);
        let overlay = PricingOverlay::default();
        let tools = vec![tool("fs/read"), tool("bash/run")];
        let cases = [
            (
                "text",
                vec![message(ChatRole::User, "plain text question")],
                Vec::new(),
                ThinkingLevel::Off,
            ),
            (
                "tools",
                vec![message(ChatRole::User, "use tools")],
                tools.clone(),
                ThinkingLevel::Off,
            ),
            (
                "thinking",
                vec![message(ChatRole::User, "think hard")],
                tools.clone(),
                ThinkingLevel::Max,
            ),
        ];
        for (label, messages, tools, thinking) in cases {
            let admission = paid_admission(
                &provider,
                &overlay,
                &messages,
                &tools,
                "claude-sonnet-4",
                thinking,
                now,
            )
            .expect("profile admits");
            let input = admission.input_token_ceiling;
            let output = admission.output_token_ceiling;
            let profiles = [
                (
                    "fresh input boundary",
                    Usage {
                        prompt_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: input,
                        completion_tokens: output,
                        total_tokens: input + output,
                    },
                ),
                (
                    "cache read heavy",
                    Usage {
                        prompt_tokens: input / 4,
                        cache_read_tokens: input / 2,
                        cache_write_tokens: input / 4,
                        completion_tokens: output / 2,
                        total_tokens: input + output / 2,
                    },
                ),
                (
                    "provider overhead allowance",
                    Usage {
                        prompt_tokens: input.saturating_sub(64),
                        cache_read_tokens: 0,
                        cache_write_tokens: 32,
                        completion_tokens: output,
                        total_tokens: input + output,
                    },
                ),
            ];
            for (profile, usage) in profiles {
                let total_input =
                    usage.prompt_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
                assert!(
                    total_input <= input,
                    "{label}/{profile}: input {total_input} over ceiling {input}"
                );
                assert!(
                    usage.completion_tokens <= output,
                    "{label}/{profile}: completion over output ceiling"
                );
                let cost = provider::priced_cost_micro(&admission.rates, &usage);
                assert!(
                    cost <= admission.reserved_micro,
                    "{label}/{profile}: cost {cost} exceeds reserved {}",
                    admission.reserved_micro
                );
            }
            let boundary = Usage {
                prompt_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: input,
                completion_tokens: output,
                total_tokens: input + output,
            };
            assert_eq!(
                provider::priced_cost_micro(&admission.rates, &boundary),
                admission.reserved_micro,
                "{label}: the all-cache-write boundary hits the reserved ceiling exactly"
            );
            let over = Usage {
                prompt_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: input,
                completion_tokens: output + 1,
                total_tokens: input + output + 1,
            };
            assert!(
                provider::priced_cost_micro(&admission.rates, &over) > admission.reserved_micro,
                "{label}: one completion token past the output ceiling exceeds the reserved cost"
            );
        }
    }
}
