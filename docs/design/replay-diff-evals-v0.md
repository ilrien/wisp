# Replay-diff evals (v0)

Status: implemented contract. The third eval layer.

| layer | input | what it pins | doc |
| --- | --- | --- | --- |
| fixture conformance | a recorded `EVEEVL01` fixture | the loop still emits the recorded normalized sequence for a scripted provider stream | [`evals-v0.md`](evals-v0.md) |
| behavioral smoke | a live loopback `wisp serve` | a send produces the expected stream facts, tool calls, and outcome | [`behavioral-evals-v0.md`](behavioral-evals-v0.md) |
| replay-diff | a **real recorded session journal** | the current loop still reproduces the recorded normalized projection of a past turn | this document |

```
wisp eval diff <segments-dir> <session-id> [--turn n] [--json]
```

Exit codes: `0` the replayed projection is identical to the recorded one; `1`
the replay completed and the projections diverge (signal, not a retry); `2`
usage, unreadable or missing journal, invalid session id, unsupported recorded
schema, or a harness failure before the loop could run (the diff did not
complete). Never a live provider call and never network: the diff replays a
recorded provider stream and recorded tool results.

## What a replay-diff eval is

Take one recorded session turn from a journal (`<segments-dir>` +
`<session-id>`, as `wisp replay` takes them, optionally narrowed with
`--turn <n>`), reconstruct the provider stream the loop consumed when the
session was recorded, re-run that stream through the current loop, and diff
the normalized event sequence the current loop emits against the normalized
sequence recorded in the journal.

The journal is the expectation. No fixture file is produced, and nothing is
re-recorded: the recorded frames are projected with the exact normalization
the fixture layer already uses, and the replay is pushed through the same
`AgentLoop` open/run path `record()` and `run_fixture()` use.

## Normalization (reused, not duplicated)

The normalized sequence is the fixture layer's [`ExpectEvent`] projection,
element for element:

- assistant text chunks hash per chunk (FNV-1a-64, verbatim bytes, no
  trimming);
- tool admissions by tool name (`Admit`), one per call in order;
- tool output hashes with call ids normalized by first appearance;
- settlement discriminants (0 settled, 1 failed, 2 unknown) with the same
  first-appearance call normalization;
- turn markers (`eve/loop-turn-v0` frames);
- the terminal `RunOutcome` tag and the settled / failed / denied counts.

There is one normalization implementation (`crates/eval/src/lib.rs`); the
diff's recorded side and the diff's replayed side both call it. The only
thing the recorded side derives that a live `RunReport` supplies on the
replayed side is the tail:

- **Outcome tag** from the final turn marker's `outcome=` word:
  `completed` = 1, `cancelled` = 2, `output-bound` = 3, `quota-halted` = 4,
  `failed` = 5.
- **Counts** from the journal frames: `turns` is the number of turn markers,
  `settled` counts settlement discriminant 0, `failed` counts discriminant 1
  (an unknown settlement is pinned by its own `Settled { discriminant: 2 }`
  element, exactly as in the fixture layer, so it is not folded into
  `failed`), and `denied` is 0. Gate denials journal nothing at all — by loop
  contract, not eval choice — so a recorded journal cannot know them. A
  denied call is also absent from the reconstructed provider stream (it left
  no admission frame), so a faithful replay of a session whose denials all
  journaled nothing reports `denied: 0` on both sides.

## Provider input reconstruction

The journal does not store the provider event stream verbatim; it stores what
the loop emitted for it. The reconstructed stream is therefore the recorded
provider-facing facts, in journal order:

| recorded frame | reconstructed provider event |
| --- | --- |
| `Message` with no call (`EventKind::Message`, `call = None`) | `ProviderEvent::TextChunk(payload)` |
| `CallAdmitted` (`tool=<name>` on the first line, bounded args on the second, call id in the envelope) | `ProviderEvent::ToolCall { id, name, args }` |
| `eve/loop-turn-v0` marker | `ProviderEvent::TurnEnd`; a terminal marker whose `outcome=failed` reconstructs `ProviderEvent::TurnFailed` (the only marker outcome the provider surface can reproduce) |
| end of the recorded slice | `ProviderEvent::RunEnd` unless the stream already ended in `TurnFailed` |

Everything else the journal carries — user notes, session phases, usage
frames, provider-failure records, other custom schemas — is not provider
input and does not enter the script. The tool arguments on a `CallAdmitted`
frame are the bounded copy the admission journaled (the loop's own
`RUN_FACT_TEXT_BUDGET`); the normalized projection pins the tool name, not
the arguments, so the bound cannot change a comparison, but it is the exact
input the replay sees.

The session catalog the replayed loop opens with is built from the admitted
tool names in the recorded slice (first appearance order), under the same
`Allow` policy the fixture harness uses. A tool that was denied when the
session ran left no admission frame, so it is neither reconstructed nor in
the catalog.

## Tool results are replayed, not re-executed

The replayed loop must not run side-effecting tools and must produce the same
output bytes the session recorded. The replay executor answers each call id
from the session's own journal:

- settlement discriminant 0 → `Ok(recorded output)` (empty when no output
  frame was recorded);
- settlement discriminant 1 → `Err(ToolError::FailedWithOutput { .. })` when
  an output frame was recorded, otherwise `Err(ToolError::Failed(..))`;
- any other or missing settlement → `Ok(output or empty)`, which the loop
  settles as settled; the comparison then reports the divergence at that
  settlement.

The recorded output frames are bounded by the recording session's own
admission bound; the diff runs the loop with the session-host bound
(256 KiB per tool output), not the fixture harness's 64 KiB bound.

## Turn selection

`--turn <n>` selects the turn-numbered marker (`turn=<n>` in
`eve/loop-turn-v0`): the frames after the preceding turn marker in journal
order through that marker inclusive. Without `--turn`, the diff projects the
whole journal's linear frame order (the same order the fixture normalization
walks) and compares the whole session. A requested turn number that the
journal does not carry is an error (exit 2). A journal with no turn markers
has nothing to diff (exit 2).

## Diff presentation

The comparison is positional: both sequences are indexed from 0, and every
index where the expected and observed elements differ (or where one side
ends early) is a divergence. The report names the first divergence and lists
all of them (capped at 16 listed, with the total count):

- text (default):
  - `MATCH session=<id> turn=<n|-> normalization=1 recorded_schema=<v> events=<n>`
  - `MISMATCH ... expected_events=<n> observed_events=<n> divergences=<n>`
    followed by one `at <index>: expected <event> (<frame> @ sequence <s> |
    derived tail) observed <event> (...)` line per listed divergence;
- `--json`, one object with schema tag `eve/replay-diff-v0`:
  `session`, `turn` (number or null), `normalization`, `recorded_schema`,
  `verdict` (`identical` | `diverged`), `expected_events`,
  `observed_events`, `divergence_count`, and `divergences` — each entry with
  `at`, and `expected`/`observed` objects (or `null` when that side ended)
  carrying `kind`, the event fields, `frame`, and `sequence` (the journal
  sequence the element came from, `null` for the derived tail). Hashes are
  JSON strings (ANSI-free, lossless past 2^53).

A divergence carries the frame tag and the journal sequence on both sides:
the recorded side points at the journal frame that recorded the expectation,
and the replayed side points at the frame the current loop just wrote in its
scratch journal.

## Version pinning

`normalization` is the replay-diff normalization version
(`REPLAY_DIFF_NORMALIZATION`, currently 1). It is bumped whenever the
meaning of an `ExpectEvent` element changes. `recorded_schema` is the
envelope schema version the journal's frames carry (the current reader
accepts v0 `0.1` and v1 `1.0`, per `docs/design/compat-matrix-v0.md`). A
journal whose recorded schema the current normalization cannot read — for
example a record written under a future schema — fails cleanly with exit 2
and names the incompatible version, never compared under a guessed
normalization and never silently skipped.

## Honest limits

- **No live model.** The diff replays the recorded provider stream; it does
  not re-infer the turn with a current model. It answers "does today's loop
  reproduce what this recorded session did for the same model output?", not
  "what would a new model do?".
- **Tool results are replayed, not re-executed.** The diff never runs a
  tool; a change in a tool's implementation or a filesystem is not seen
  here, only a change in the loop, gate, admission, or normalization.
- **Unknown settlements.** A crash-reconciled `Unknown` settlement cannot be
  produced through the normal executor contract; a session carrying one is
  reported as a divergence at that settlement rather than hidden.
- **Non-reproducible terminal markers.** `cancelled`, `output-bound`, and
  `quota-halted` terminal markers have no provider-event spelling on the
  replayed surface; those sessions diverge at the terminal outcome element.
  `failed` is reconstructed through `TurnFailed`.
- **Branches.** The projection walks the journal's linear frame order, the
  same order the fixture normalization uses; branch selection is not part of
  v0.
- **Bounded args.** Call arguments are the admission frame's bounded copy;
  arguments past the bound are not in the journal at all.
