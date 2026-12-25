# Paid reservations v0 — RD-28

Companion to [plain-cli-v0.md](plain-cli-v0.md#headless-spend-controls),
[usage-ledger-v0.md](usage-ledger-v0.md), and
[session-event-stream-v0.md](session-event-stream-v0.md).

Strict `--max-budget-usd` requests take the "constrain" path of RD-28.
Instead of claiming a general paid ceiling for every provider, v0 admits
one physical route and one bounded request shape, records the tariff
snapshot before dispatch, and refuses anything it cannot bound before
opening a socket. The estimated `--stop-after-budget-usd` threshold is
unchanged: it remains a between-request check that one request can exceed.

## Supported physical route and plan identity

Admission requires all of these facts to agree:

- the provider normalizes exactly to `anthropic`;
- the live source is the built-in HTTP adapter, not a plugin or virtual
  source;
- the adapter's wire shape is `ApiShape::Anthropic`;
- the adapter's target matches the canonical
  `provider::default_base_url("anthropic")` endpoint, including its path;
- the adapter's recorded credential kind is a Wisp API key
  (`CredentialKind::ApiKey`);
- the request model equals the priced physical route's model, and the
  route has a positive paid tariff row.

The API-key requirement is plan identity, not just authentication:
OAuth access tokens, external borrowed keys, keyless endpoints, and
adapters whose caller recorded no credential provenance are refused.
A separately named plan such as `minimax-coding-plan` is refused even
though it uses the Anthropic wire shape, and an endpoint override is
refused even when its shape is Anthropic. `wisp` discovery and session
provider construction attach the resolved credential source to the
adapter so this check is about the actual route, not the provider label
alone. Virtual selections are evaluated by their landed physical route;
each round admits and settles under that physical route.

Supported requests carry text, tool definitions, and thinking, with no
image parts in any message. Image inputs are refused before the prompt
is journaled or an attachment asset is stored, including through the
early turn gate. The request uses the Anthropic Messages shape's fixed
`max_tokens` of 4096 (`ANTHROPIC_DEFAULT_MAX_TOKENS`). Thinking is
clamped by the existing shape rule to a budget no larger than 3072,
leaving 1024 tokens inside the output bound. Tool names containing
`/` are rewritten to `__` by one shared helper used by both admission
and dispatch, so the serialized body counted at admission is the body
sent on the wire, and response names map back through the same table.

Everything else refuses with a message naming the pair and the missing
ceiling, and points to `--stop-after-budget-usd` for estimated
between-request semantics. A refused route or shape appends no paid
reservation.

## Recorded tariff snapshot

A tariff snapshot is either:

- **builtin**: a positive row in the compiled static table
  (`PRICING_VERSION` 1), or
- **registry**: an exact model-id row in the fresh pricing overlay
  (`PRICING_OVERLAY_VERSION` 0).

A free built-in model, an unknown model, or a row with zero prompt or
completion price is not a paid tariff and refuses admission. Registry
overlays are trusted only when they carry a non-empty `source` and a
`fetched_at` timestamp that is not zero, not in the future, and no
more than 7 days old (`TARIFF_OVERLAY_MAX_AGE_SECS`). A stale or
undated overlay refuses strict admission and tells the operator to run
`wisp models <provider> --refresh`, rather than silently surrendering
to old rates. If the overlay has no row for the model, the static row is
used.

Rates are stored in micro-USD per million tokens. Paid admission derives
cache allowances from the prompt/completion row instead of folding cache
into a single prompt count:

- fresh prompt: the prompt rate;
- cache read: the prompt rate (1x);
- cache write: twice the prompt rate (2x);
- completion: the completion rate.

These are conservative ceiling allowances, not exact provider quotes.
Anthropic's published prompt-caching model prices cache reads at a
fraction of base input (0.1x for standard models) and cache writes at
1.25x base for 5-minute caches or 2x base for 1-hour caches, with
per-model exceptions. Charging cache reads at 1x and cache writes at 2x
dominates those published multipliers; the per-model exceptions and
provider-specific billing details are not verified by a live call here.

Admission records the snapshot in the journal before dispatch, and the
active request settles using that recorded snapshot. A pricing overlay
written or refreshed after admission cannot reprice an in-flight request.
A route change (for example sonnet to opus) requires a new admission and
its own snapshot.

## Declared request bound and reserved ceiling

Admission serializes the exact Anthropic request body once and counts
its UTF-8 byte length (`wire_bytes`). The declared input-token ceiling is:

```
wire_bytes
+ 64                         (per-request template allowance)
+ 16 * message_count         (per-message role/turn allowance)
+ 32 * tool_count            (per-tool definition allowance)
```

The output ceiling is the fixed `max_tokens` value, 4096. The reserved
ceiling is the worst-case cost over that bound, charging every input
token at the largest input rate in the snapshot and completion tokens at
the completion rate:

```
floor(input_ceiling * max(prompt, cache_read, cache_write) / 1_000_000)
+ floor(output_ceiling * completion / 1_000_000)
```

The byte-count bound relies on byte-level tokenization not producing more
tokens than bytes and on JSON escaping and tool rewriting only growing
the serialized body; the fixed allowances cover request framing, message
role/turn overhead, and tool schema framing that the provider's tokenizer
may add. Images are excluded entirely rather than bounded. The allowance
constants are declared ceiling allowances, not measured provider
tokenizer facts, and no provider contract test proves the provider cannot
add hidden billed input.

Before dispatch, admission requires `reserved <= cap - spent`. If the
remaining budget cannot fit the bounded request, or the route/shape is
unsupported, the turn refuses before any provider socket opens and
before any reservation record is appended.

After a reported usage outcome is committed, settlement prices the same
usage categories under the active snapshot, sums the integer floors, and
records whether the result fits:

- `cost_micro <= reserved_micro`;
- `prompt + cache_read + cache_write <= input_ceiling`;
- `completion <= output_ceiling`.

If all three hold, `within` is true and the reservation clears. If any
fails, `within` is false, the settlement record is still committed with
the actual cost, and the session sets a fail-closed overrun flag that
refuses further capped requests. Settlement never reprices from a fresh
overlay.

## Journal facts and crash windows

Strict paid reservations use journal schema `eve/paid-reservation-v0`
(version 1, one JSON object line, at most 4096 bytes). Two record kinds
are committed:

- `reserved`: attempt id, provider, model, wire shape, the complete
  tariff snapshot (source, pricing version, fetch time, four rates,
  input and output ceilings), reserved micro-USD ceiling, wire body
  bytes, message count, tool count, and thinking level;
- `settled`: attempt id, provider, model, prompt/completion/cache
  token counters, actual snapshot-priced cost, the reserved ceiling, and
  the `within` verdict.

The replay rules are fail-closed:

- a `reserved` record with no matching settlement leaves the attempt
  pending and blocks further capped requests, whether the crash happened
  before any usage or after usage was committed but before settlement;
- a settled record clears the pending attempt only when its attempt id
  and reserved ceiling match the pending reservation;
- malformed records, duplicate or out-of-order attempt ids, nested
  reservations, and mismatched settlements set an inconsistent-history
  flag that blocks capped requests;
- a settled record with `within: false` or `cost_micro > reserved_micro`
  sets the overrun flag, which also blocks capped requests;
- a request whose provider reported no usage remains unsettled and
  cannot be settled by an unrelated request;
- legacy `eve/spend-reservation-v0` records still replay as blocking
  outstanding reservations, and `eve/spend-attempt-v0` remains the
  estimated-threshold marker.

An uncapped request cannot clear any of these markers. A session opened
with an outstanding reservation needs a separate session or root for new
capped work.

## Fixtures and controlled reconciliation evidence

All evidence is offline and synthetic; no paid provider call is made.

- **Route and plan identity** — `crates/cli/src/spend.rs` unit tests
  refuse Unspecified, OAuth, External, Keyless, custom endpoint, wrong
  shape, `minimax-coding-plan`, free, unlisted, and non-Anthropic models,
  and accept only the canonical API-key Anthropic route.
  `crates/cli/tests/exec.rs` proves canonical tiny-cap reservation
  refusal, image refusal with no stored asset, OAuth plan-identity
  refusal, and endpoint-override refusal against a loopback listener
  that receives no connection.
- **Tariff freshness and provenance** — provider tests cover source and
  `fetched_at` parsing, future/stale/undated/zero rows, fixed micro-USD
  rates, and saturation; session and spend tests cover fresh registry
  snapshots, stale refusal, and behavior when an overlay is repriced
  after admission.
- **Provider overhead and request bounds** — provider tests assert the
  fixed 64/16/32 allowances and saturation; spend tests assert the body
  byte count, tool-name rewrite and escaping, `max_tokens: 4096`, and
  thinking `budget_tokens: 3072` inside the output ceiling.
- **Images, tools, and thinking profiles** — spend admission tests
  refuse images and reconcile text, tools, and thinking-max requests;
  provider tests verify every input category is priced separately and
  that the ceiling covers any prompt/cache split.
- **Cache rates** — provider tests pin cache-read and cache-write
  allowances and price categories separately; reconciliation profiles
  cover fresh-boundary, cache-read-heavy, and provider-overhead usage;
  session settlement records the reported cache split and prices it from
  the snapshot.
- **Boundary and overrun reconciliation** — spend tests show the
  all-cache-write input plus maximum output boundary equals the reserved
  ceiling exactly, and one additional completion token exceeds it.
  Session tests commit an over-ceiling usage, assert `within: false`,
  assert the overrun flag blocks further capped requests, and reopen the
  session to verify replay keeps it fail-closed.
- **Route changes and crash windows** — session tests cover a finished
  sonnet reservation followed by a refused custom endpoint (no journal
  record) and an opus admission with its own higher-rate snapshot, plus
  crash windows after reservation, after usage commit before settlement,
  and after settlement with attempt 2 advancing cleanly. Replay tests
  cover malformed, nested, mismatched, and overrun records.

## Claimed ceiling validation and remaining gap

What is validated:

- the request sets the documented Messages API `max_tokens` bound and
  clamps thinking inside it;
- the tariff snapshot uses positive list or fresh registry rates and
  conservatively dominates the published cache multipliers;
- the arithmetic in micro-USD charges every input category at the
  maximum input rate for the ceiling and per category for settlement;
- settlement is priced from the recorded snapshot, not a later overlay;
- over-ceiling or inconsistent usage fails closed for future capped
  requests.

What is not proven by offline evidence: no live Anthropic invoice was
reconciled against the reserved ceiling, and no provider contract proves
that tokenization, hidden request framing, per-model cache multipliers,
or future billing changes cannot exceed the declared bound. Static rows
are list-price approximations; registry freshness relies on Wisp's own
source/fetch metadata. The controlled reconciliation profiles in the
tests are synthetic usage records, not provider invoices. Any future live
reconciliation should record the provider's reported usage and billed
amount beside the journaled reserved and settled facts per physical route
and cache mix before this ceiling is treated as a general invoice
guarantee.

## Non-goals

v0 does not admit other providers or wire shapes, plugin or keyless
routes, OAuth or external-credential plans, endpoint overrides, image
inputs, or arbitrary unknown tariffs. It does not perform paid calls or
live billing calibration in the locked/offline gates.
