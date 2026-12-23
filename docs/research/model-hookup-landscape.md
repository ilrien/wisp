# How coding CLIs hook up models — landscape and Wisp decision

Date: 2026-09-22. Purpose: record what rivals actually do so Wisp
never builds the wrong thing (notably: its own inference
gateway). Verified against primary sources where noted;
secondary-only claims are marked.

## The core distinction (the costly mistake, avoided)

Every CLI separates two concerns, and they have different
answers:

1. **Model INFORMATION** (catalog: ids, pricing, context,
   capabilities) — comes from **public registries, no auth, no
   gateway**. The standard is `https://models.dev/api.json`
   (community-run by the SST/opencode team; opencode fetches it
   at startup and every 60 min into
   `~/.cache/opencode/models.json`, overridable via
   `OPENCODE_MODELS_URL`). OpenRouter's `GET /api/v1/models`
   is likewise public and keyless. The universal shape is
   network → disk cache → stale fallback, never hard-fail
   offline.
2. **Model ACCESS** (inference) — goes **direct to the vendor**
   with the user's key, or through a **gateway someone else
   runs** (the vendor's own, or a third-party aggregator). No
   CLI implements multi-vendor fan-out client-side.

## Landscape

| CLI | Auth modes | Inference path | Catalog source |
|---|---|---|---|
| opencode | BYOK per vendor, or subscription → `opencode.ai`/Zen gateway (`opencode/<provider>/<model>` ids, one base URL auto-routes across OpenAI/Anthropic/Alibaba wire shapes); any `baseURL` override (e.g. OpenRouter) | Direct, or vendor-run gateway | `models.dev/api.json` at startup + disk cache |
| Codex CLI | Sign in with ChatGPT (plan) → OpenAI's Codex backend; or API key → `api.openai.com` Responses API direct | Direct, or vendor-run backend | Static model slugs in CLI/config |
| Gemini CLI | Login with Google (OAuth tokens in `~/.gemini/oauth_creds.json`) → `cloudcode-pa.googleapis.com` (Cloud Code Assist backend, NOT the public API); or `GEMINI_API_KEY` → public API direct | Direct, or vendor-run backend | Static list, default model pinned |
| Claude Code (secondary) | Subscription OAuth token, or API key — both against `api.anthropic.com` (same endpoint; OAuth buys quota, not a different route) | Direct (OAuth changes billing, not routing) | Static list |
| pi (secondary) | BYOK env keys per vendor (`--provider`, default google) via Vercel AI SDK providers | Direct | SDK-bundled provider packages |
| dsh (DeepSeek Harness) | Keys in `.credentials.yaml`; native DeepSeek + Anthropic/OpenAI/Bedrock/Vertex/Azure directory + any OpenAI-compatible custom endpoint + Codex-native auth | Direct | Plugin/profile composition (`settings.yaml`) |
| grok CLI | Env/config keys to x.ai endpoints; `*_PROXY_BASE_URL` overrides | Direct, proxy-pluggable | Static + live `/models` |

Third-party aggregators (OpenRouter, Vercel AI Gateway,
LiteLLM proxy) all present as **OpenAI-compatible base URLs**:
to every CLI they are indistinguishable from a vendor. That is
why `baseURL` overrides exist everywhere — gateway
compatibility is a protocol property, not a feature.

## What nobody does

- No CLI ships its own multi-vendor inference gateway; the
  gateways that exist are **services with billing attached**
  (Zen subscriptions, ChatGPT plans, Google accounts,
  OpenRouter credits). Building one is an ops/business
  decision, not a CLI feature.
- No CLI fetches its catalog through its gateway; catalogs
  come from public registries or the vendor's own keyless
  `/models` endpoints.
- No CLI requires a key for catalog reads.

## Wisp decision record

Wisp matches the landscape without a gateway:

- Direct HTTPS + Bearer (key or OAuth token), key from file
  (`0600`) or env, per-provider `base_url` override →
  gateway-compatible (proven: namespaced-id `exec` turn
  through a mock Zen-shaped gateway, `auth.rs`).
- OAuth sign-in as generic RFC 8628 device flow
  (`wisp login --oauth`), refresh-on-use, token storage beside
  keys — the Codex/Gemini *mechanism* without pretending Wisp
  operates a backend.
- Readiness probe (`wisp auth check`) — the cheapest
  credential-proving call, pi-style.
- Catalog: static bundle + live vendor `/models` + keyless
  registry URLs with stale-cache fallback; `models.dev` is a
  one-word preset (`WISP_PROVIDER_X_CATALOG_URL=models.dev`),
  parsed per-provider from its `{provider: {models: …}}`
  envelope.

Wisp will NOT build: a first-party inference gateway, a
built-in OAuth client id (the operator names the
authorizer), or a private catalog service.

## Follow-ups (landed)

- models.dev `cost` metadata feeds `cost.rs` via a
  `pricing-<provider>.json` overlay (exact-id rows shadow the
  static table; journaled as pricing version `0`, source and
  fetch time in the overlay file). Registry parsing grew an
  opt-in float path (`parse_json_floats`) — the strict
  protocol parser is untouched.
- Registry refresh TTL: fresh caches serve without network
  (24h default, `WISP_CATALOG_TTL_SECS` override);
  `wisp models <provider> --refresh` forces the pull. Vendor
  endpoints always call live.
- OAuth endpoint presets without client ids: Gemini/Google
  prefill Google's public device/token endpoints; `--client-id`
  (and scope) stay operator-supplied. Standing rule kept: Wisp
  ships no client id.
