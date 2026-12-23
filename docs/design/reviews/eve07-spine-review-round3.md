## Review

Read-only current-state review against `docs/design/reviews/eve07-spine-review-round2.md`. No files changed, commands executed, agents spawned, or network used. This is not a Git diff review.

### Correct — round-2 blockers resolved
- **Combined record cap:** fitting admission checks events plus markers (`crates/corelib/src/spine.rs:165–166,238–265`). Oversized rejection now creates room by evicting the oldest event when necessary, or expands an existing marker without adding a slot (`:273–292`). The former two-slot/three-record counterexample now explicitly expects two records and two dropped publications (`crates/corelib/tests/spine.rs:364–376`).
- **Terminal sequence arithmetic and bridging:** adjacency uses saturating arithmetic; normalization merges overlapping/adjacent ranges after extension (`crates/corelib/src/spine.rs:174–232`). Tests cover `u64::MAX` through rejection and fitting-event eviction, including a bridging drop (`crates/corelib/tests/spine.rs:379–403`).
- **Close idempotence:** the spine-level closed guard prevents re-arming terminal flags (`crates/corelib/src/spine.rs:487–494`); the lifecycle regression repeats close after terminal delivery and verifies empty subsequent drains (`crates/corelib/tests/spine.rs:310–352`).
- **No dedup masking:** exact-coverage checks sort without deduplicating and compare full sequence vectors; the four-slot test now enforces four total records (`crates/corelib/tests/spine.rs:58–99,148–150,279–280`). Source search found no deduplication calls in the core source/tests.
- **Genuine conservative marker pressure:** the two-slot, one-byte scenario drops `[1,10,7,8]` and expects `[1]` plus `[7..10]` with count three, including an unpublished hole. A second scenario verifies bridging normalization (`crates/corelib/tests/spine.rs:406–423`). This exercises more than adjacent exact merging.

### Correct — additional contract checks
- **Control-only polling:** `drain_controls` validates ownership and accesses only the control ring; it neither traverses bulk nor consumes the terminal flag (`crates/corelib/src/spine.rs:468–476`). The integration test verifies both subscribers’ bulk backlogs remain available (`crates/corelib/tests/spine.rs:190–208`).
- **Atomic asymmetric-full fan-out:** all control rings are checked before any enqueue (`crates/corelib/src/spine.rs:420–437`). The regression empties A while B stays full, verifies refusal delivers nothing to A, then verifies successful delivery after B drains (`crates/corelib/tests/spine.rs:426–443`).
- **Accounted bytes:** rejection precedes cloning; fitting admission preserves the payload-length-plus-64 accounting invariant (`crates/corelib/src/spine.rs:128–130,238–265,404–409`). This is not an allocator-byte ceiling.
- **Deterministic model:** the internal test performs 8 × 4 × 4096 = **131072 admission operations**, checking slots, accounted bytes, retained collection/payload capacities, count conservation, range validity/nonoverlap, and coverage after each admission (`crates/corelib/src/spine.rs:510–582`). These are finite sampled invariant checks, not an exhaustive proof or allocator instrumentation.

### Finding
- **P2 — Drop-count exhaustion remains outside the advertised total/exact contract.**
  **Location:** `crates/corelib/src/spine.rs:182,213,228,258,404–410`; `docs/design/event-spine-v0.md:30–31,43–45`.
  **Source-derived counterexample — unexecuted:** use a one-message/one-byte subscriber and repeatedly publish the same valid empty-payload envelope without draining. Every publication is rejected into the same marker. Publication `usize::MAX + 1` overflows `candidate.count += 1`: overflow-checked builds panic; unchecked builds lose the exact count. Summing counts across runs also uses unchecked arithmetic.
  This does not create an unbounded storage path, and the horizon is extraordinarily remote on 64-bit systems, so it is a report-only note rather than a round-3 blocker.
  **Smallest contract-preserving direction:** define checked counter exhaustion with typed refusal before mutation; alternatively explicitly revise the exact-count contract to permit reported saturation. Add a near-exhaustion internal regression rather than attempting that many publications.

### Evidence and boundedness limits
- `docs/design/reviews/eve07-evidence/gates.log:2,10,18,167,175` and `gates-traced.log:21,33,45,201,213` record **five PASS gates**.
- Both logs report **60 passing workspace tests**, including **13 spine integration tests** and the internal spine model test (`gates.log:31–84`; remaining nonzero summaries at `:92,106,118,134,141`).
- The traced log records locked/offline check, clippy, test, and MSRV commands (`gates-traced.log:30,42,54,210`). I did not rerun them.
- `sha256.txt:1–15` lists current-artifact digests; I did not recompute or verify them. Logs and checksum listings are supplied evidence, not independently established source-to-run identity.
- Documentation now correctly distinguishes logical byte limits, retained-capacity checks, and allocator measurements (`docs/testing.md:6–12`; `docs/design/event-spine-v0.md:80–94`). Marker storage is bounded separately by records; identifiers, layout, and allocator overhead are excluded from byte accounting. Caller-retained drain outputs are outside spine storage (`docs/design/reviews/eve07-validation.md:35–45`).

### Merge verdict: OK-with-notes
All archived round-2 blockers are resolved in the inspected current source and corresponding regressions. Counter exhaustion remains a narrowly scoped contract note.

## BLOCKERS
None identified for round-3 acceptance.