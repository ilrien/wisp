# Provider support matrix (RD-32)

This matrix records what each supported wire shape and credential path
actually implements, what the offline fixtures pin, and what remains
opt-in. Every claim here is backed by a test in the workspace gates
unless the row explicitly names a live check; live checks require
`WISP_LIVE_TEST=1` and credentials and never run in locked or offline
verification.

## Shapes and capabilities

| Provider login name(s) | Wire shape | Auth | Model discovery | Streaming | Tools | Images | Cancellation | Usage | Offline evidence |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `openai`, `deepseek`, `xai`, `grok`, `groq`, `mistral`, `cerebras`, `fireworks`, `together`, `togetherai`, `openrouter`, `moonshot`, `kimi`, `minimax`, `qwen`, `alibaba`, `dashscope`, `zai`, `zhipu`, `bigmodel`, `nvidia`, `nim`, `ollama`, `lmstudio`, `llamacpp`, `loopback` (local loopback, dummy or no key), and custom endpoints | OpenAi | `Authorization: Bearer` (or no header for dummy-key local servers) | `GET {p}/models`, `data[].id` | `POST {p}/chat/completions`, SSE `data:` deltas, `[DONE]` | yes, `tools`/`tool_calls` | yes, `image_url` data URLs, capability-checked per model | yes, `CancelFlag`; chunked stream cancel wins over a quiet peer (`a_chunked_stream_cancel_wins_over_a_quiet_provider`) | yes, reported `usage` mapped; cache fields kept | `openai_shape_chat_and_models`, `deepseek_and_xai_ride_the_openai_shape`, `image_parts_render_per_shape_and_incapable_models_refuse`, `a_chunked_stream_cancel_wins_over_a_quiet_provider` |
| `anthropic`, `minimax-coding-plan`, `kimi-coding-plan` | Anthropic | `x-api-key` + `anthropic-version: 2023-06-01` | `GET {p}/v1/models`, `data[].id` | `POST {p}/v1/messages`, typed SSE events, `message_stop` | yes, native `tool_use` / `tool_result` blocks with correlation guard | yes, base64 `image` source | yes, `CancelFlag` and cancel-wins terminal handling | yes, prompt from `message_start`, completion from `message_delta`; `total_tokens` stays 0 | `anthropic_shape_chat_and_models`, `anthropic_usage_total_stays_zero_and_is_never_recomputed`, `anthropic_prompt_tokens_come_from_message_start_not_message_delta`, `anthropic_tool_history_is_correlated_not_mapped_to_user`, `image_parts_render_per_shape_and_incapable_models_refuse` |
| `gemini`, `google` | Gemini | `x-goog-api-key` | `GET {p}/v1beta/models`, `models[].name` with `models/` stripped | `POST {p}/v1beta/models/{model}:streamGenerateContent?alt=sse`, `data:` JSON, no terminal marker | yes, `functionCall` / `functionResponse` | yes, `inline_data` | yes, `CancelFlag` | yes, `usageMetadata` mapped | `gemini_shape_chat_and_models`, `gemini_model_id_is_validated_to_the_documented_charset_and_cap`, `non_openai_shapes_render_correlated_tool_history`, `image_parts_render_per_shape_and_incapable_models_refuse` |
| `opencode-go`, `minimax-coding-plan` (borrowed OpenCode key), `subq`, `subq-savant`, and Pi auth/model providers (`openrouter`, `kilocode`, `vercel-ai-gateway`, etc.) | provider shape by name | read-only external bridge when `WISP_OPENCODE_AUTH_FILE` / `WISP_PI_AUTH_FILE` / `WISP_SUBQ_KEY_FILE` is set (or ambient Pi/SubQ when `WISP_CREDENTIALS_FILE` is unset); Wisp env/store credentials win | provider catalog file, or Pi `models.json` / `models-store.json` entries | provider wire shape | provider wire shape | provider wire shape | provider wire shape | provider wire shape | `borrowed_credentials_use_only_the_matching_api_entry_and_canonical_target`, `bounded_reader_rejects_oversize_non_file_and_non_api_entries`, `bounded_reader_rejects_directories_sockets_and_corrupt_sources`, `pi_catalog_cache_reloads_when_sources_change_or_become_corrupt`, `minimax_plan_bridge_reads_without_importing_the_key`, `subq_and_pi_bridges_resolve_without_copying_secrets` |

## Credential resolution precedence

1. Usable OAuth access token (`WISP_PROVIDER_<NAME>_ACCESS_TOKEN` or
   `credentials.env`): an unexpired token with no expiry skew violation
   wins over an API key and is attributed to `AuthSource::OAuth`.
2. API key from process environment
   (`WISP_PROVIDER_<NAME>_API_KEY`), then API key from
   `credentials.env` (`AuthSource::ApiKey`). Process env wins over the
   file, and whitespace-only values count as unset
   (`process_env_override_wins_over_file`).
3. Expired Wisp OAuth grant with no fallback key reports
   `TokenExpired` and keeps its refresh path; it does not silently fall
   through to a borrowed bridge key
   (`primary_credentials_and_expired_grants_take_precedence`).
4. Read-only external bridge (`AuthSource::External`), only when Wisp has
   no credential for the provider: OpenCode (`WISP_OPENCODE_AUTH_FILE`),
   SubQ (`WISP_SUBQ_KEY_FILE` or ambient `~/.config/subq/key`), and Pi
   (`WISP_PI_AUTH_FILE` / `WISP_PI_MODELS_FILE`, or ambient
   `~/.pi/agent/` only when `WISP_CREDENTIALS_FILE` is unset). Borrowed
   keys use canonical endpoints; endpoint overrides apply only to Wisp's
   own stored credentials.

`credentials.env` is owner-only (0600 on Unix), atomically replaced, and
loaded only when it is a regular file no larger than 1 MiB. Directories,
symlinks, sockets and oversize or corrupt files are refused; errors name
the path and never echo stored values.

## Failure and capability semantics

- A failed provider turn preserves the selected provider and model. In
  headless `wisp exec --format final-json`, a provider failure settles as
  `outcome: failed` with the resolved `provider` and `model` fields and
  the human failure line; a later run on the same session root keeps the
  selection (`persistent_rate_limit_fails_and_preserves_selection_for_the_next_run`).
- Transport failures retry up to three attempts with bounded backoff;
  HTTP 401/403 and malformed responses are not retried. Transient rate
  limits recover; persistent rate limits fail with the provider, class
  and fix (`transient_rate_limit_retries_and_completes_without_leaking_the_key`,
  `rejected_key_fails_without_retrying_and_redacts_the_echoed_credential`).
- Unsupported capabilities refuse before sending: an image sent to a
  model outside the image-capable family, an unsupported media type, or
  a tool message outside a correlated call/result pair is refused with
  the capability or shape named (`image_parts_render_per_shape_and_incapable_models_refuse`,
  `anthropic_tool_history_is_correlated_not_mapped_to_user`).
- The PTY recovery fixture covers expired OAuth renewal, masked key
  replacement after HTTP 401, a removed model, a dropped catalog refresh
  with cached-model age and failure wording, and a rate-limited retry
  (`bare_wisp_recovers_from_provider_failures_without_losing_the_draft`).
- Hook, metrics and classification-only providers report the physical
  landing provider, not a virtual marker, when a routed turn fails.

## Opt-in live checks

`crates/cli/tests/live_provider.rs` (also reachable as
`live_provider_smoke`) is `#[ignore]` and requires all of
`WISP_LIVE_TEST=1`, `WISP_LIVE_TEST_BASE_URL`, `WISP_LIVE_TEST_MODEL` and
`WISP_LIVE_TEST_API_KEY`; it makes exactly one OpenAI-compatible request.
`.github/workflows/live-provider.yml` is `workflow_dispatch` only and
passes those values from dispatch inputs and the
`WISP_LIVE_TEST_API_KEY` repository secret. No push, pull-request or
source verification gate enables it, and the standard gates stay offline
and locked. Paid or live provider compatibility remains unverified until
an operator dispatches that workflow or runs the ignored test with their
own credentials.

## Related documents

- [Provider matrix and TLS](provider-matrix-v0.md) — wire details and SSE dialects.
- [Config and secret handling](config-secrets-v0.md) — config layers and file gates.
- [Plain CLI contract](plain-cli-v0.md) — recovery lines and terminal behavior.
- [Native platform evidence](native-platform-evidence-v0.md) — host validation records.
