# EVE-20 validation — public frontend host contract

## Spec

`docs/design/frontend-host-v0.md`: versioned handshake (exact-match
v1), `Tui/Rpc/Headless` kinds with pinned tags and per-kind
obligations, `History/LiveEvents/SessionInfo` capabilities with
`MissingCapability`-never-empty, lock-free reads through the EVE-14
resync paths, bounded replay with `truncated`, fail-visible storage
mapping, frozen-v1-tags compatibility promise. No rendering library,
no writes, no containment claim.

## Implementation

- `eve_core::segments::replay_session_dir` (additive): dense/gap
  validation identical to writer open, base-relative continuations,
  no lock/ledger/reconciliation, foreign-session refusal, empty dir
  reads empty.
- `crates/frontend` (new member): `FrontendKind`/`Capability`
  tags + strict parsers, `FrontendHello`/`Negotiated`/`HostError`
  (8 variants, all fail-visible), `FrontendEvent` projection
  (`message|call-admitted|call-settled|custom|recovered-tail`),
  `Session::{handshake,kind,consumed,info,replay,catch_up,join_live}`,
  `map_storage` (every `WriterError` variant classified, nothing
  becomes silent empty).
- `headless::HeadlessRunner` + `TranscriptReducer`: identical
  `Session` methods as any frontend; `wisp replay <dir> <session>`
  wires it into the CLI (verified against a real session dir: 8
  events, high-water 8).
- `crates/frontend/tests/host.rs` (8 tests): exact-version
  handshake + kind echo + bad versions/names/tags; pinned tags incl.
  all four journaled kinds; empty-grant MissingCapability on all
  five calls; headless-vs-test-frontend parity (catch_up 6/6,
  live batch applied/duplicates/gap identical, gap converged, close
  observed, transcripts byte-equal); 4106-event bounded replay +
  resume; gap + foreign refusal; empty dir; torn-tail recovery
  notice visible with prefix intact.

## Review disposition (`eve20-review.md`, BLOCKERS: none)

- P1 fixed: head-torn reads now map `Corrupt("truncated
  frame/header")` on the last index to `RecoveryPending` (same
  predicate as writer open); sealed-torn stays `HistoryCorrupt`.
  New test `head_torn_tail_reports_recovery_pending_not_corruption`
  proves both `replay` and `info` report pending pre-repair.
- P2 fixed: `recovered-tail` dropped at the replay cap now sets
  `truncated`; CLI usage corrected to `wisp replay
  <session-segments-dir> <session-id>` in the spec. P2 accepted:
  `catch_up` materializes one `Vec` (cursor API takes
  `IntoIterator`; a streaming variant is future work, spec uncapped);
  `reopen_file_continuing` opens read+write without byte mutation
  (no lock, no repair, no ledger on the read path).

Evidence: `docs/design/reviews/eve20-evidence/{gates.log,gates-traced.log,sha256.txt}`.
