//! M0 integration gate plan (EVE-22; current CLI/web/headless surface).
//!
//! Maps implementation-plan M0 gates (a)–(l) plus startup cancellation
//! and shutdown drain to existing per-crate coverage, then names the
//! integration deltas EVE-22 must add. Per-crate tests prove seams;
//! the gate proves the seams wired together.

# M0 integration gate (EVE-22)

## Covered per-crate (no new unit tests needed)

| Gate | Coverage |
| --- | --- |
| (a) loop + scripted fake provider | `loop/tests/loop.rs`: multi-turn settle, tool error, deny/schema journal nothing, mid-call cancel → durable unknown |
| (b) crash/resume, torn tail, version/branch | `core/tests/recovery.rs` (5), `journal.rs` (version/order/refusal), `segments.rs` (gap refusal, lossless rollover) |
| (c) handshake/invoke/cancel/crash + cancel-ignored escalation | `supervise/tests/supervise.rs` (9), `cancel.rs::ignored_cancel_escalates_to_bounded_kill_and_durable_unknown` |
| (d) web/RPC/headless projection parity | `frontend/tests/host.rs` parity tests; `frontend/tests/projection_parity.rs` (one journal, two consumers, compared after every event; `the_view_and_the_headless_reducer_carry_the_same_ordered_facts`). The workbench crate that once hosted the test was retired on 2026-Q? per `docs/design/web-retirement.md`; the property moved with it. |
| (e) bounded queue/lag + byte/frame caps | `core/tests/spine.rs` (2), `pluginapi/tests/framing.rs` |
| (h) transactional registration rollback | `pluginapi/tests/registry.rs` (7) |
| (i) lag→resync reconstruction | `core/tests/resync.rs::lagging_reducer_matches_uninterrupted_consumer` + snapshot fallback variants |
| (j) quota saturation | `core/tests/quota.rs` (3) + `admission.rs` exhaustion/reservation tests |
| (k) snapshot failure | `core/tests/snapshots.rs`: oversize skip, failed publication keeps prior, old/new/temp charging |
| (l) journal failure, no false ack | `core/tests/journal.rs::write_flush_sync_failures_never_ack_or_publish_and_poison_writer`, `admission.rs::journal_failure_marks_unknown_and_replay_never_redispatches` |

## Integration deltas (EVE-22 work)

1. **Fake-provider CLI run path** (`wisp run --headless`): drive
   `AgentLoop` with the scripted fake provider against a real session
   directory, exit code reflects the run outcome. Reference consumer
   for gates (a)(b)(d)(i) end to end.
2. **Gate (f) startup cancellation**: NEW. A contributor (fixture
   plugin mode) that stalls at startup is dropped within its deadline
   and the persistence writer remains reopenable afterwards. No
   existing test covers the startup stall path.
3. **Gate (g) shutdown drain, both mount orders**: NEW. Loop-first
   vs persistence-first teardown both leave durable state intact and
   settle in-flight work per the cancel ladder. Existing cancel tests
   prove the ladder, not the ordering.
4. **End-to-end session test**: loop + fixture-plugin subprocess +
   segment persistence + headless replay in one test binary path;
   replay output matches journaled facts.
5. **Quota fault injection at the gate level** (j/k/l wired): fill a
   real session dir to quota via the CLI/runner path, show admissions
   stop, settlements fit reservations, replay still works.
6. **Evidence report** `docs/design/reviews/eve22-evidence/`: gate
   disposition table plus `verify.sh` logs and checksums.

## Non-goals

Real first-party tools (`wisp-fs`/`wisp-bash`/providers) stay out:
no M0 safety failure may be left unresolved beneath them, but the
gate itself runs fake providers and fixture plugins only.
