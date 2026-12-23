## Review — EVE-09 round-3 verification (read-only)

Scope: round-2 BLOCK fixes only + regression hunt. Read `writer.rs`, `journal.rs`, `tests/writer.rs`, `tests/recovery.rs`, `session-writer-v0.md`, `eve09-review-round2.md`, `eve09-validation.md`, `lock.rs` acquire path.

- Correct P1 — create namespace sync present and correctly ordered: `writer.rs::create_or_recover` new-file branch does `SessionLock::acquire` → `load_evidence` orphan check → `create_new` → `SessionWriter::create` (file `flush+sync_all` inside `journal.rs::create_header`) → `lock::sync_parent(path)` → expose writer. File-sync before dir-sync before exposure matches `create_file`/`sync_file_and_namespace` rule. Lock-acquire `sync_parent` (`lock.rs:125`, on `<path>.lock`, before journal dirent exists) cannot cover the new dirent — validation §10 reasoning is sound.
- Correct P2a — orphan/partial sidecar refuses on create without creating journal: `load_evidence` call precedes `create_new`; non-empty → `Corrupt("orphan recovery evidence with no journal")`; partial/invalid → `Corrupt` from `parse_evidence`. Test `facade_create_refuses_orphan_sidecar_and_syncs_namespace` asserts `!path.exists()` and sidecar byte-preserved for both cases, then clean create appends durably and replays. `recover` (evidence-first) and `reopen_file` paths unchanged; `load_evidence`/`RepairEvidence` now `pub(crate)` (`journal.rs:280,329`) — minimal visibility widening, no API leak.
- Correct P2c — interleaved order matches impl: `journal.rs::replay` emits `while retained_bytes <= offset` before each `next_record`, plus trailing drain. Test `recovered_tail_is_ordered_before_first_post_repair_record` appends post-repair Record(2) and asserts exact `[Record(1), Tail(10), Record(2)]`. Spec now states interleaved order + create namespace rule.
- Correct P2b — no-trybuild deferral reasonable: `GroupReceipt` private fields + `pub(crate)` ctor (`writer.rs`) is a sound type-system guarantee; test documents E0603/E0422 snippet + `type_name` reachability with explicit offline-locked + MSRV 1.75 rationale. Acceptable for this gate.
- Correct — no regressions found: `try_lock_exclusive` only; stale PID/boot never grants ownership (`lock.rs:115`); no prod `unlink`/`rename`/`Drop` impl (only test cleanup); no PID takeover/probing/sentinel frames; `recover` intent-before-truncate + evidence-first intact.

No issues found.

## BLOCKERS

None. All round-2 BLOCK items (P1 namespace sync; P2a orphan-on-create; P2b deferral doc; P2c order test) verified fixed with matching tests + spec.

**Merge verdict: OK**