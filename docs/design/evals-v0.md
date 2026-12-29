# EVE-70 — Recorded-fixture regression evals per provider and model

> Sibling layers: behavioral evals against a real loopback `wisp serve`
> session server (`wisp eval behavior`, judge-free deterministic stream
> checks, tool stubs, fixed history) are specified in
> [`behavioral-evals-v0.md`](behavioral-evals-v0.md). The third layer —
> replay-diff evals (`wisp eval diff <segments-dir> <session-id>
> [--turn n] [--json]`), which replays a real recorded session turn
> through the current loop and diffs the same normalized projection
> against the recorded journal — is specified in
> [`replay-diff-evals-v0.md`](replay-diff-evals-v0.md). This document
> covers the recorded-fixture loop-conformance layer unchanged.

## Goal

A model swap that regresses behavior fails the eval gate. Fixtures are
recorded offline (no network, no live providers); the gate replays
each fixture through the real `AgentLoop` and requires an
event-sequence match. Deviation fails the suite — `cargo test` is the
gate, so red means regressed.

## Fixture (`eval`)

One fixture = one versioned file image (`EVEEVL01`, v1, 64KiB
cap): `record()` runs a provider script once through a real loop
and captures the observed sequence as `expect`; the gate later
`load()`s the image and replays the same script, requiring an
exact sequence match. Tests round-trip images through temp files,
so the file path itself is covered.

- Header: `provider` (e.g. `scripted-openai`), `model` (e.g.
  `gpt-x`) — plain labels selecting which recorded pair runs,
  envelope `EVEEVL01` version 1. No provider registry: any script
  replays through the scripted provider.
- `script`: the provider event stream (text chunks, tool calls with
  id/name/args, turn ends, run end) — the *input* the model once
  produced, recorded verbatim.
- `expect`: the normalized event sequence the loop must emit:
  tool-call admissions by `name` (`Admit`), one element per call, in
  sequence order and never de-duplicated
  (`admissions_are_one_element_per_call_in_order` — a two-call fixture
  records two admissions and two settlements, so a "tidy the sequence"
  pass that collapsed repeats would be caught rather than shipped),
  assistant text and
  tool-output hashes (FNV-1a-64, call ids normalized by first
  appearance), settlement discriminant bytes, turn markers,
  terminal `RunOutcome` tag, and the settled / failed / denied
  call counts (`calls_unknown` excluded — it also journals a
  `CallSettled` frame, so the discriminant pins it).

A gate denial is the one thing that reaches the expectation *only* as a
count. A script calling a tool outside `catalog_tools` is refused, and
the refusal journals no admission, no settlement, and no output, so it
pins `Counts.denied` and nothing else — which is what keeps a fixture
able to name a tool the model must not reach without also describing a
settlement it never had
(`a_gate_denied_call_journals_nothing_and_pins_only_the_denied_count`).
The buckets are asserted separately for a reason: a denial folded into
`settled` would read as ordinary success in every fixture that only
checks "this run failed". `turns` counts turn markers, not settlements,
so a denied call still ends its turn.

Two readers consume that same discriminant byte and they do not agree on
the malformed case, which is worth stating rather than discovering. The
snapshot loader (`corelib::segments::terminal_outcome`) accepts only 0,
1, and 2, and calls everything else — including a payload too short to
carry a byte 1 — `Corrupt`, explicitly "never a guessed outcome". The
eval reader is lenient: it takes `payload.get(1)` and substitutes the
sentinel `0xff` when the byte is absent. `0xff` is not a real
discriminant, so a corrupt terminal frame cannot masquerade as a settled,
failed, or unknown call; it shows up in the report as a value no fixture
can legitimately expect, which fails the comparison. That is fail-closed
by way of a mismatch rather than by way of an error, and the sentinel is
deliberate — a fixture is free to record a discriminant byte, and a
refusal to decode would leave the expectation unreadable rather than
merely unmet. The distinction is asserted on the core side, where the
boundary is public (`terminal_outcome_rejects_non_terminal_frames`); the
eval side is not separately pinned, because the sequence builder is
private and reachable only through a full replay.

Normalization is deliberate: exact text chunks hash per turn (order
matters, whitespace matters), but journal paths, timestamps, and
session ids never enter the expectation. What the model *did* must
match; where it ran must not.

Call ids are normalized to their first-appearance ordinal, so a recorded
fixture survives the model naming its calls differently — `call-1` today,
a provider-minted `toolu_…` tomorrow, for identical behaviour
(`a_changed_call_id_still_matches_the_recorded_expectation`). This is the
one asymmetry worth defending hardest, because the failure is silent in
the worst direction: a harness that let the raw id through would not
start reporting wrong verdicts, it would start rotting every stored
fixture on an unrelated provider upgrade, and a gate that cries wolf
gets switched off rather than fixed.

That test and the whitespace one above are deliberate mirrors — one
asserts the eval is sensitive to what the model said, the other that it
is insensitive to what it called its calls. A harness that normalized
everything, or nothing, would satisfy either on its own.

Whitespace is the half that needs saying out loud, because a tolerant
harness would plausibly trim its input and nobody would notice for a
long time. The text hash covers the bytes verbatim: a single trailing
space diverges the expectation at that chunk, and the divergence is
reported against the text hash rather than some later element
(`whitespace_in_assistant_text_diverges_the_expectation`). That fixture
replays the recorded expectation against its own script first, so a
`Match` there proves the expectation is reachable — without it, a fixture
that could never match would satisfy the assertion for the wrong reason.

## Verdicts (`EvalReport`)

`run_fixture` replays the script through a fresh `AgentLoop` (own
scratch root, echo executor, `Allow` policy — same bones as
`fleet` sessions) and compares the emitted sequence to `expect`:

- `Match` — every element equal.
- `Mismatch { at, expected, observed }` — first divergence, with the
  sequence index. The gate fails the test on any mismatch.
- Fixture files that fail to parse or exceed caps (64KiB per
  file, 256 fixtures per run, decoded element counts bounded by
  remaining bytes) fail closed too — a corrupt eval is a failed
  eval, never a skipped one.

`run_suite` aggregates per-fixture verdicts into `EvalReport`, whose
`passed()` is asserted directly by the test gate — but read `passed()`
as "did every fixture that ran match", not "is the corpus healthy". It
is `results.iter().all(..)`, and on an empty report that is `true`, so a
suite of zero fixtures is green over zero coverage
(`an_empty_suite_reports_green_so_callers_must_check_non_emptiness`).
This is the sharpest form of the failure the crate exists to prevent: a
*corrupt* fixture is refused, never skipped, but an *absent* suite is
not corrupt and sails through. A caller that filters the corpus down to
nothing — a tag matching no fixture, a directory that failed to
enumerate — gets a passing gate and no signal that it covered nothing.

So every caller owes a non-emptiness check before trusting the boolean.
The committed-corpus gate pays that debt explicitly, and the fixture
pins the hazard rather than the wish: it asserts the vacuous pass holds
today, so that changing `passed()` to refuse empty reports fails loudly
and drags the documentation along with it instead of leaving it stale.

## Regression proof

The suite ships a deliberately regressed variant: same provider,
`model: gpt-x-regressed`, whose recorded script drops a tool call the
expectation still requires. That fixture MUST fail — a test asserts
`!passed()` on the regressed pair, so a gate that silently passes
everything fails itself. Green on healthy pairs + red on the
regressed pair = the gate discriminates.

## Committed corpus and operator surface

`crates/eval/fixtures/*.eval` is the recorded baseline,
written by `eve_eval::record` — there is no `record_corpus`, and the
CLI has no recording subcommand at all, so re-recording is a
deliberate programmatic baseline change, never a refresh. The
corpus gate loads every committed image and requires a match, so
behavior is pinned across commits, not just within one run.
`wisp eval run <fixtures-dir>`
replays any fixture directory with per-fixture `MATCH` /
`MISMATCH` / `HARNESS` verdicts and exits 1 on any failure,
empty directory, or unloadable image.

  `HARNESS` was the one verdict no fixture ever produced, and it is
  the one that must not be confused with the other two: it means the
  replay could not run — a catalog that will not stage, before the
  model is asked to reproduce anything — so the model is not
  implicated at all. Reported as a mismatch it would blame a healthy
  model for a harness bug, and since every other fixture replays
  green, a suite whose one unusable image turned into a model verdict
  would still read as an ordinary single-fixture regression
  (`a_harness_failure_is_reported_as_harness_and_never_as_a_model_verdict`).

## What this does NOT do

No live providers, no network, no scoring/grading of text quality:
the gate checks behavioral regression (did the model do the same
things), not quality (did it do them well). No flake retries: replay
is deterministic, so a mismatch is signal, never retried away.
