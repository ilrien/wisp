# Provider matrix + TLS (EVE-54)

One transport, one auth shape, per-vendor wire shaping. Every
provider rides the same TCP+TLS socket and the same credential
plumbing (one key per provider from the 0600 store, touching only
header bytes at send time, redacted everywhere else). What differs
is the wire shape, selected by provider name at `login`/`models`/
chat time (`provider::shape_for_provider`).

## Shapes

| Provider | Shape | Auth | Chat | Models |
| --- | --- | --- | --- | --- |
| OpenAI | OpenAi | `Authorization: Bearer` | `POST {p}/chat/completions`, `stream:true` | `GET {p}/models`, `data[].id` |
| DeepSeek | OpenAi | Bearer | same (`{p}` = `/v1`) | same |
| xAI Grok (`xai`, `grok`) | OpenAi | Bearer | same (`{p}` = `/v1`) | same |
| Groq, Mistral, Cerebras, Fireworks, Together, OpenRouter, Moonshot/Kimi, MiniMax, Qwen, ZAI, NVIDIA NIM | OpenAi | Bearer | same (each vendor's `{p}`, see Default endpoints) | same |
| Ollama, LM Studio, llama.cpp | OpenAi | Bearer (dummy key accepted) | same (loopback `{p}`) | same |
| Anthropic | Anthropic | `x-api-key` + `anthropic-version: 2023-06-01` | `POST {p}/v1/messages`, `max_tokens: 4096`, `stream:true` | `GET {p}/v1/models`, `data[].id` |
| MiniMax Token Plan (`minimax-coding-plan`) | Anthropic | `x-api-key` (key bridged read-only from the local harness auth file) | `POST {p}/v1/messages` (`{p}` = `/anthropic`), `stream:true` | `GET {p}/v1/models`, `data[].id` |
| Gemini (`gemini`, `google`) | Gemini | `x-goog-api-key` | `POST {p}/v1beta/models/{model}:streamGenerateContent?alt=sse` | `GET {p}/v1beta/models`, `models[].name` (`models/` stripped) |
| anything else | OpenAi | Bearer | OpenAI-compatible custom endpoint | `data[].id` |

Unknown names fall back to the OpenAI-compatible shape (custom
endpoints and proxies), never an error — the wire disagrees
loudly if the guess is wrong.

## Request shaping notes

- Anthropic: `system` role messages fold into the top-level
  `system` string; `user`/`assistant` roles pass through; at
  least one non-system message is required. `max_tokens` is the
  documented v0 constant `ANTHROPIC_DEFAULT_MAX_TOKENS = 4096`.
  **Tool messages are not mapped to plain `user` text.** Correlated
  tool history renders as native blocks: assistant calls become
  `tool_use`, tool results become `tool_result`. `validate_tool_history`
  runs before the message loop and refuses any tool message whose
  call no immediately preceding assistant turn announced, so an
  orphan result never reaches the model as if the user had typed
  it (`anthropic_tool_history_is_correlated_not_mapped_to_user`,
  `non_openai_shapes_render_correlated_tool_history`). Gemini
  shares the guard and renders `functionCall`/`functionResponse`.
  The same fixture pins that a system-only request is refused: a
  request with zero messages is the degenerate case and cannot
  tell "at least one non-system message" apart from "at least
  one message".
- Image parts ride user messages only, in each shape's own
  vocabulary: OpenAI `{"type":"image_url","image_url":{"url":
  "data:<mime>;base64,<data>"}}`, Anthropic `{"type":"image",
  "source":{"type":"base64","media_type":…,"data":…}}`, Gemini
  `{"inline_data":{"mime_type":…,"data":…}}`. Media allowlist is
  `png`/`jpeg`/`gif`/`webp`, matched by extension at the mention
  and re-checked at the wire; payloads must be base64 text. A
  model outside the `image_supported` family table — or an
  unknown id — refuses before any byte is sent, and a request
  without images renders byte-identical bodies to before
  (`image_parts_render_per_shape_and_incapable_models_refuse`).
- Gemini: roles map `user`→`user`, `assistant`→`model`;
  `system` messages become `system_instruction`. The model id is
  path-embedded and validated to `[A-Za-z0-9._-]` (≤128 chars)
  so it can never escape the path
  (`gemini_model_id_is_validated_to_the_documented_charset_and_cap`).
  Both ends of that cap are inclusive and the whole class is
  measured: 128 bytes is accepted, 129 is a `Protocol` refusal, an
  empty id is refused, and every character outside the class is
  refused — not just `/` and `.`. The class is a *character* filter,
  not a traversal filter: `.` is in it, so `..` is a legal id. What
  makes that safe is the suffix, not the class — the interpolated
  segment is `..:streamGenerateContent?alt=sse`, never a bare `..`,
  so it cannot name the parent directory. Reading "can never escape
  the path" as "dots are rejected" is wrong about the first half.
- Tool calling is live on all three shapes. Anthropic
  `input_json` deltas and Gemini `functionCall` parts are parsed
  into tool-call deltas, the schemas are rendered in the request,
  and the streamed calls are executed — the request-shaping notes
  below describe the native blocks each shape gets.

## SSE dialects and terminal conditions

`ProviderError::Refused` is the shipped answer to "the provider
blocked this, the wire is fine": every documented safety,
recitation, or content-filter finish reason maps to it, with the
provider's own token carried along, and it renders as
`provider refused or filtered the answer: <token>` rather than
`provider protocol: …`. An *undocumented* finish reason stays
`Protocol` — a peer that sends a reason no vendor documents is a
protocol violation, not a safety verdict. `retryable` declines to
retry a `Refused` exactly as it declines a `Protocol` (repeating
a blocked request gets the same verdict), so the retry loop is
unchanged; what the operator and the journal see is not. Pinned
by `documented_blocked_finish_reasons_are_refused_not_protocol`,
`undocumented_finish_reasons_stay_protocol`,
`refused_displays_as_a_content_verdict_not_wire_corruption`, and
`a_filtered_finish_reason_is_refused_not_protocol_and_is_not_retried`.

- OpenAI-family: `data:` JSON (`delta.content`,
  `finish_reason`, `usage`), `data: [DONE]` ends the turn;
  `event:`/`id:`/`retry:` lines ignored. `finish_reason`:
  `stop`→`Stop`, `length`→`Length`, `tool_calls`→`ToolCalls`,
  `content_filter`→`Refused`, anything *undocumented*
  →`Protocol`.
- Anthropic: typed events dispatched on the last `event:`
  value — `message_start` (carries `message.usage.input_tokens`
  and the prompt-cache fields `cache_creation_input_tokens` /
  `cache_read_input_tokens`; `input_tokens` alone is
  `Usage::prompt_tokens`, and the cache fields land in
  `Usage::cache_read_tokens` / `Usage::cache_write_tokens` —
  a cache read is reported as cache, not as fresh prompt input;
  billing prices all three at the prompt rate, so the billed
  total is unchanged),
  `content_block_delta` (`text_delta.text` → text),
  `message_delta` (`stop_reason`: `end_turn`/`stop_sequence`→
  `Stop`, `max_tokens`→`Length`, `tool_use`→`ToolCalls`;
  `refusal`/`pause_turn`→`Refused`; anything *undocumented*
  →`Protocol`; `usage.output_tokens` → `Usage::completion_tokens`),
  `message_stop` ends the turn (cancel wins ties, matching
  `[DONE]`). `Usage::total_tokens` stays 0, never recomputed
  (`anthropic_usage_total_stays_zero_and_is_never_recomputed`):
  the Messages API reports no total, and synthesizing
  `prompt + completion` would double-count when the turn loop
  sums `total_tokens` into session totals.

  The Anthropic wire splits the prompt/completion counters
  across two events: `input_tokens` (plus cache fields) on
  `message_start.message.usage`, and `output_tokens` on
  `message_delta.usage`. Reading `input_tokens` only from
  `message_start` and `output_tokens` only from `message_delta`
  matches the real wire; reading `input_tokens` from
  `message_delta` would either decode as 0 (the live API never
  puts it there) or double-count the prompt side. The contrast
  with OpenAI is the same per-dialect decision:
  `input_tokens: 3, output_tokens: 5` from the Anthropic
  `message_start` + `message_delta` pair yields
  `prompt_tokens: 3, completion_tokens: 5, total_tokens: 0`,
  and the same 3/5 on the OpenAI wire with a reported total
  yields `prompt_tokens: 3, completion_tokens: 5,
  total_tokens: 8`; both are asserted side by side in
  `anthropic_usage_total_stays_zero_and_is_never_recomputed`.
  That matters because turn accounting sums `total_tokens`
  into session totals, so a dialect that reports no total must
  not be silently summed. `Usage::total_tokens` is the
  *provider-reported* total by contract, never a derived one.
- Gemini: `data:` JSON (`candidates[0].content.parts[].text`;
  `finishReason`: `STOP`→`Stop`, `MAX_TOKENS`→`Length`,
  `SAFETY`/`RECITATION`/`MALFORMED_FUNCTION_CALL`/
  `TOO_MANY_TOOL_CALLS`/`IMAGE_SAFETY`→`Refused`, anything
  *undocumented* →`Protocol`; `usageMetadata` maps directly). No
  terminal marker: close after the finish reason ends the turn
  (exact-length and close-delimited tails both honor this);
  close without a finish reason is `Transport` truncation.

## Default endpoints

`wisp login <provider>` without a base URL stores no URL; `wisp
models` and chat fall back to the table below
(`provider::default_base_url`, pinned by
`default_base_urls_are_documented_https`). Fixtures and custom
endpoints override with an explicit `http(s)://` URL. Vendors
with no single default (Azure OpenAI is resource-specific,
GitHub Copilot needs OAuth) stay `None`: login requires the
URL and says so.

| Provider login name(s) | Default endpoint | Env key |
| --- | --- | --- |
| `openai` | `https://api.openai.com/v1` | `WISP_PROVIDER_OPENAI_API_KEY` |
| `anthropic` | `https://api.anthropic.com` | `WISP_PROVIDER_ANTHROPIC_API_KEY` |
| `deepseek` | `https://api.deepseek.com/v1` | `WISP_PROVIDER_DEEPSEEK_API_KEY` |
| `xai`, `grok` | `https://api.x.ai/v1` | `WISP_PROVIDER_XAI_API_KEY` |
| `gemini`, `google` | `https://generativelanguage.googleapis.com` | `WISP_PROVIDER_GEMINI_API_KEY` |
| `groq` | `https://api.groq.com/openai/v1` | `WISP_PROVIDER_GROQ_API_KEY` |
| `mistral` | `https://api.mistral.ai/v1` | `WISP_PROVIDER_MISTRAL_API_KEY` |
| `cerebras` | `https://api.cerebras.ai/v1` | `WISP_PROVIDER_CEREBRAS_API_KEY` |
| `fireworks` | `https://api.fireworks.ai/inference/v1` | `WISP_PROVIDER_FIREWORKS_API_KEY` |
| `together`, `togetherai` | `https://api.together.xyz/v1` | `WISP_PROVIDER_TOGETHER_API_KEY` |
| `openrouter` | `https://openrouter.ai/api/v1` | `WISP_PROVIDER_OPENROUTER_API_KEY` |
| `opencode-go` | `https://opencode.ai/inference/go/openai/v1` | read-only from `~/.local/share/opencode/auth.json`, overridable with `WISP_PROVIDER_OPENCODE_GO_API_KEY` |
| `minimax-coding-plan` | `https://api.minimax.io/anthropic` (Anthropic shape) | read-only from the OpenCode `minimax-coding-plan.key`, overridable with `WISP_PROVIDER_MINIMAX_CODING_PLAN_API_KEY` |
| `moonshot`, `kimi` | `https://api.moonshot.ai/v1` | `WISP_PROVIDER_MOONSHOT_API_KEY` |
| `minimax` | `https://api.minimax.io/v1` | `WISP_PROVIDER_MINIMAX_API_KEY` |
| `qwen` (+ `alibaba`, `dashscope`) | `https://dashscope-intl.aliyuncs.com/compatible-mode/v1` | `WISP_PROVIDER_QWEN_API_KEY` |
| `zai` (+ `zhipu`, `bigmodel`) | `https://api.z.ai/api/paas/v4` | `WISP_PROVIDER_ZAI_API_KEY` |
| `nvidia`, `nim` | `https://integrate.api.nvidia.com/v1` | `WISP_PROVIDER_NVIDIA_API_KEY` |
| `ollama` | `http://localhost:11434/v1` (loopback) | `WISP_PROVIDER_OLLAMA_API_KEY` (dummy accepted) |
| `lmstudio` (`lm-studio`) | `http://localhost:1234/v1` (loopback) | `WISP_PROVIDER_LM_STUDIO_API_KEY` (dummy accepted) |
| `llamacpp` (`llama`, `llama-server`) | `http://localhost:8080/v1` (loopback) | `WISP_PROVIDER_LLAMACPP_API_KEY` (dummy accepted) |

Names normalize before matching (case, `-`/`_` ignored), and the
same normalization names credential keys and catalog files, so
dashed vendors (`lm-studio` → `lm_studio`) resolve to one identity
at login, fetch, and picker time.

`opencode-go` and `minimax-coding-plan` support borrowing an OpenCode
API key when the operator explicitly sets `WISP_OPENCODE_AUTH_FILE`.
Wisp accepts a regular auth file up to 1 MiB and reads the matching API
entry. Borrowed credentials use the provider's canonical HTTPS
endpoint. Endpoint overrides apply to Wisp's own credentials.
Wisp credentials take precedence and an expired Wisp OAuth grant retains
its refresh path. The bridge leaves the source file and Wisp's store
untouched. `wisp logout` removes Wisp's stored credential. Unset
`WISP_OPENCODE_AUTH_FILE` to disconnect the bridge. The MiniMax plan
ships one first-class model, `MiniMax-M3.1-Flash`: zero published cost,
1,000,000 context tokens, 524,288 output tokens, text+image input,
tool calls, and `low`/`medium`/`high`/`xhigh`/`max` reasoning on the
Anthropic wire. Other MiniMax plan models are not registered.

## Login → models → picker flow

1. `wisp login <provider>` stores the key (0600 file) with no URL
   for tabled vendors — pinned per vendor by
   `login_matrix_covers_tabled_vendors_without_base_url`.
2. `wisp models <provider>` fetches the vendor's list through its
   shape and caches ids (offline after that; `--refresh` forces).
3. `/model` lists every authed provider's cached catalog with the
   provider per row (`model_picker_lists_every_authed_provider_and_switches_between_them`);
   selecting a foreign row switches provider and model together and
   journals both sides; `/model <provider> <id>` does the same
   without the picker.

## TLS story

- `https://` (default port 443) upgrades the connected socket
  with rustls 0.23: Mozilla roots via `webpki-roots`, SNI from
  the host, hostname/IP verification enforced. The handshake
  runs through the socket's configured timeouts, so no separate
  deadline is needed; handshake failure is `Transport`.
- `WISP_TLS_EXTRA_ROOTS` (PEM file path) adds trust roots for
  loopback fixtures and operator MITM proxies; unparsable
  entries are ignored, never fatal.
- Offline builds: rustls + roots are vendored (`vendor/`, 21
  new crates). The crypto provider needs a C toolchain at build
  time (documented constraint, same class as the MSRV floor).
- Test proof: `crates/provider/tests/data/loopback-cert.pem`
  (self-signed end-entity, `CA:FALSE`, SAN `IP:127.0.0.1` +
  `DNS:localhost`) with its key; the `https_loopback` test
  streams SSE over the encrypted socket, and
  `https_against_plain_mock` proves a plaintext peer fails
  closed as `Transport`.
  `CA:FALSE` is load-bearing rather than decorative: a fixture
  regenerated as `CA:TRUE` no longer verifies as its own
  end-entity and the handshake fails. Only the *other* SAN was
  unasserted — every TLS fixture ran against `127.0.0.1`, so
  `DNS:localhost` was never shown to the verifier and a cert
  regenerated without it passed every test; nothing asked
  whether a wrong name is refused either, so a build that had
  stopped verifying entirely would have looked identical
  (`the_test_root_verifies_localhost_and_127_0_0_1_and_nothing_else`:
  one trusted root, `127.0.0.1` and `localhost` both served,
  `127.0.0.2` refused as `Transport`).
  "Trusting only that root" is not quite right either:
  `tls_roots` loads the Mozilla bundle *and* the extras, so a
  loopback peer is trusted because no public root signs it, not
  because the public roots were excluded from the store.

## v0 limits (unchanged or new)

- No client certs, no custom cipher policy, no proxy
  (`CONNECT`) support, no IPv6 literals.
- Anthropic/Gemini tool calling is live (the native blocks, not a
  refusal).
- Per-model chat input budgets still follow the EVE-53 table;
  server-side context windows are not modeled.
