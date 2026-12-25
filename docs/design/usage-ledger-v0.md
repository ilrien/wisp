# Usage ledger (EVE-55)

Every live provider call journals one usage record; `wisp usage`
reads them back. Tokens are exact provider-reported facts; dollars
are labeled estimates, never quotes.

## Record

`EventKind::Usage` frames carry [`CallUsage`][cu] JSON, one object
per provider turn: schema `v`, model id, prompt/completion/total,
plus the cache split (`cache_read`/`cache_write`) since schema v3 and
the `reported` flag since schema v4. `prompt` is fresh input only — a
cache read is reported as cache, not as prompt — so a prompt count from
before the split reads higher than the same turn journals today; the
ordinary estimate keeps the billed total unchanged by pricing cache at
the prompt rate. Strict paid settlement prices each category separately
from its recorded tariff snapshot: cache read at the prompt rate and
cache write at twice the prompt rate as conservative ceiling allowances.
[Paid reservations](paid-reservations-v0.md)
v1/v2 lines parse with zero cache, and v1–v3 lines parse with
`reported: true` so existing journals keep their billed usage. A v4
line without a valid boolean `reported` is refused.
`reported: false` marks an incomplete record: the call reached a
provider whose usage could not be observed (a cancelled or failed
stream, a refusal with no usage report, or a summary stream with no
usage event). Its counters are zero placeholders, its price estimate
is null, and its `pricing_v` is zero. It is durable evidence that a
call happened without inventing a zero bill. `summary.rs` journals
incomplete records for provider summary calls instead of dropping
them.
`cost_usd_micro` is null when no row prices the model, never `0` —
zero is a priced call that happened to cost nothing, and the two must not
be conflated (`an_unpriced_model_is_none_rather_than_zero`). Matching is
by substring with the first table hit winning, which makes the order of
the rate table load-bearing: `gpt-4o-mini` contains `gpt-4o`, so the
specific row must come first or every mini call is billed at the family
rate — about sixteen times over, with no error anywhere
(`a_specific_model_id_outranks_the_family_prefix_it_contains`). Sorting
the table alphabetically is the obvious refactor to apply to it and does
exactly that, so the ordering is pinned by test rather than by a comment.

The registry overlay is keyed by **exact** model id (case-insensitively)
and matches nothing else, so an overlay row for `gpt-4o` cannot reprice
`gpt-4o-mini` the way a static row would
(`the_registry_overlay_shadows_the_static_table_and_matches_exactly`).
A corrupt or absent overlay parses to no rows and declines to price
anything, leaving the static table to answer — a bad pricing file
cannot zero out a ledger.

The overlay-versus-static **precedence** is the caller's choice —
`round_cost_micro` — and it is pinned separately, by staging a real
`pricing-<provider>.json` beside a fake credentials file
(`the_registry_overlay_shadows_the_static_table_when_pricing_a_round`).
Both directions are asserted: a model both cover prices from the overlay
and journals the overlay version, while a model only the static table
covers falls through to it rather than costing nothing. The second is
the quieter failure — a zero cost is still a number, and nobody audits
for numbers that are suspiciously round.

The static-table patterns are literal substrings, so an id the table does not match —
`claude-3-5-sonnet-20241022` does not contain `claude-sonnet` — is
unpriced and reports null rather than a guessed number.

(including retry backoff), `attempts`, and the pricing table
version behind the estimate. The loop journals the frame inside
the turn's commit, so a crash before commit loses at most the
in-flight turn — usage is never journaled without its text.

Text and usage are appended to the writer's buffer as they arrive and
made durable together by the `commit()` inside `end_turn`; neither
reaches the journal without the other. That holds for a turn whose
boundary arrives as an explicit `TurnEnd` *and* for one that ends at
`RunEnd` without it, which is what an ordinary streaming provider does
(`a_run_ending_at_run_end_commits_its_usage_without_an_explicit_turn_end`).
Every other usage fixture closes each turn explicitly, so the implicit
`RunEnd` flush was untested — and losing it is silent: the run reports
the turn it billed while the frames stay uncommitted, so billing
entries disappear with no error anywhere.

[cu]: ../../../crates/loop/src/lib.rs

## Capture path

`stream_turn` sums `Chunk::Usage` across all attempts (failed
attempts still consumed tokens: they bill too —
`a_failed_attempt_still_contributes_its_tokens_to_the_billed_turn`
serves a first attempt that emits real usage and *then* stalls past the
idle deadline, so the retry path runs with tokens already on the books,
and asserts the ledger carries both attempts) and times the whole
turn. The active frontend driver pushes one `ProviderEvent::Usage` per
provider turn, between that turn's text chunk and its `TurnEnd`: the
submitted line's own turn, plus one for every follow-up round its tool
plans cause (see `model-followup-v0.md`, which bills per round so an
interrupted chain keeps what it spent). The echo
fallback pushes none (no provider call, nothing to bill), and a
failed turn journals nothing (no facts to record). The parser
refuses version drift, truncation, and overflowing counters —
a corrupt usage line is skipped and counted by the summary, never
fatal. **Counted, not silent:** a ledger that dropped a bad frame
quietly would look complete while under-reporting spend, so the
skipped count is part of the answer and is printed
(`a_corrupt_usage_record_is_skipped_counted_and_never_fatal` — a
planted unparseable frame, the good turn still summing, the summary
still exiting 0, and `skipped corrupt usage records: 1` on the
output).

## Pricing

`cost_estimate_usd_micro` prices the v1 table
(`PRICING_VERSION = 1`): well-known families as micro-USD per
million tokens, first substring match wins (specific ids precede
family prefixes). Unknown models yield `None` — the record still
journals tokens and latency with cost null, and the summary counts it
as an unpriced turn — rather than a
fabricated number. Arithmetic saturates instead of wrapping: the
counters are multiplied in `u128` and clamped to `u64::MAX`, so an
absurd token count reads as the ceiling instead of a wrapped number
about a million times too small — a *confident wrong number* is worse
than the `None` above, so the wide arithmetic is the contract, not an
optimisation
(`absurd_token_counts_saturate_instead_of_wrapping_into_a_refund`,
which pins `PRICING_VERSION = 1` so a v2 table has to break
deliberately, anchors the saturation claims to the exact gpt-4o row
sum, keeps a large-but-finite count exact rather than clipped, and
requires the estimate never to fall as the counters grow).

## `wisp usage [session-root]`

Read-only replay of the root's live session (default `.wisp-chat`):
billed turns, token totals, estimated cost in dollars, summed
latency, a per-model turn/token breakdown, the unpriced-turn
count, the incomplete-usage count, and the skipped-corrupt count.
An empty session reports zeros. Incomplete usage records are counted
by `incomplete usage turns` and never folded into billed turns,
token totals, per-model rows, unpriced turns, or cost; the line only
appears when the count is nonzero. `/usage`, `/state`, `wisp state`,
the report's spend section, and the `usage` object in
`eve/final-result-v0` use the same accounting.

Two billed turns — one priced, one unpriced — aggregate through the
real binary, with cost summing the priced turn only
(`usage_summarizes_billed_turns`), and an empty session reports
zeros rather than failing (`usage_on_empty_session_reports_zeros`):
no billed calls is a valid ledger, not an error.

## Boundaries

- `wisp models` catalog fetches are not session calls: they journal
  nothing. A catalog GET is a real provider request, so the tempting
  regression is to bill it — a fixture asserts the fetch really
  happens (ids printed, cache bytes exact) and then requires the
  session root to hold zero segment files and report zero billed
  turns
  (`models_catalog_fetch_leaves_the_usage_ledger_empty`).
- Poll-based providers (scripted M1 queues, the subprocess
  provider-host driver) journal usage only if they yield
  `ProviderEvent::Usage`. The driver accumulates plugin-reported
  counters but does not synthesize ledger facts from them: its
  wire carries no model id or pricing version, so it cannot build
  a `CallUsage` — extending the poll wire is EVE-68 SDK scope.
  A turn whose script reports counters *and* text is driven
  through the whole loop, and the journal must hold the text while
  holding zero `Usage` frames: the counters are already in hand at
  `finish`, so fabricating a `CallUsage` there is the tempting
  regression
  (`driver_usage_counters_become_no_ledger_frames`).
