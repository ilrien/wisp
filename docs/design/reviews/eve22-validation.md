# EVE-22 validation — M0 integration gate

## Gate disposition

| Gate | Verdict | Evidence |
| --- | --- | --- |
| (a) loop + fake provider | PASS (per-crate + e2e) | `wisp-loop/tests/loop.rs` (8); `wisp-cli/tests/run.rs`; `wisp-m0/tests/gate.rs::loop_headless_tui_chain_matches` |
| (b) crash/resume, torn tail, version/branch | PASS (per-crate) | `wisp-core/tests/recovery.rs`, `journal.rs`, `segments.rs` |
| (c) handshake/invoke/cancel/crash + escalation | PASS (per-crate) | `wisp-supervise/tests/supervise.rs`, `cancel.rs::ignored_cancel_escalates_to_bounded_kill_and_durable_unknown` |
| (d) TUI/headless parity | PASS (per-crate + e2e) | `wisp-frontend/tests/host.rs`; chain test projects replay into `ChatView` + TestBackend render |
| (e) bounded queue/lag + caps | PASS (per-crate) | `wisp-core/tests/spine.rs`, `wisp-plugin-api/tests/framing.rs` |
| (f) startup cancellation | PASS (new) | `wisp-supervise/tests/m0_startup.rs`: hang-handshake dropped, writer journals after |
| (g) shutdown drain, both orders | PASS (new) | `gate.rs`: in-band cancel→close; turn-limit abandon→close + resume; both reopen dense |
| (h) registration rollback | PASS (per-crate) | `wisp-plugin-api/tests/registry.rs` (7) |
| (i) lag→resync reconstruction | PASS (per-crate) | `wisp-core/tests/resync.rs::lagging_reducer_matches_uninterrupted_consumer` + fallbacks |
| (j) quota saturation | PASS (new, wired) | `gate.rs::quota_gate_stops_admissions_and_replay_survives`: usage ≤ Q, bounded growth, replay dense |
| (k) snapshot failure | PASS (new, wired) | `gate.rs::snapshot_oversize_gate_leaves_journal_intact`: skip before I/O, 5/5 facts survive |
| (l) journal failure, no false ack | PASS (per-crate) | `journal.rs::write_flush_sync_failures_never_ack_or_publish_and_poison_writer`, `admission.rs` unknown tests |
| CLI run path | PASS (new) | `wisp run --headless` → Completed 1 settled; `wisp replay` → high-water 5 |
| Workspace quality | PASS | `verify.sh` 5/5 incl. traced rerun (see evidence) |

## Deltas from the plan

- `docs/design/m0-gate-v0.md` maps every gate to coverage.
- Out-of-band thread-cancel shutdown was reframed: `AgentLoop`
  is `!Send` (holds `dyn Approver`), so order B is turn-limit
  abandon under a live stream rather than a cross-thread cancel —
  same property (close under load, reopen dense, resume clean).
- Quota re-run after exhaustion fits one more turn before refusing;
  the gate asserts bounded growth + refusal, not zero turns.
- The TUI strip keys tool rows by call id (lossy-opaque doctrine);
  the chain test asserts `call-1`/Done rather than the tool name.

## Safety stance

No M0 safety failure is unresolved. Real first-party tools and
providers remain out of scope (M1); the gate runs fake providers
and fixture plugins only.

Evidence: `docs/design/reviews/eve22-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.
