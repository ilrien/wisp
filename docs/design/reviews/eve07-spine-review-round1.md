## Review

Read-only source/spec review; no files changed, commands executed, agents spawned, or network used. No Git diff/ref was available; findings concern the named implementation.

### Correct
- **Gate evidence:** `docs/design/reviews/eve07-evidence/gates.log:2,5,9,150,155` records all five gates passing. Test summaries total **52 passed**, including **6 spine tests** at lines 59–67. The log does not show command arguments, so it does not independently establish locked/offline invocation.
- **Evidence manifest:** inspected `docs/design/reviews/eve07-evidence/sha256.txt:1–9`; it lists implementation, tests, and documentation. Digests were not recomputed under the no-command restriction.
- **Ordinary drop-oldest:** for contiguous, single-session, fitting events and positive limits, eviction updates accounted bytes and drop counts correctly (`crates/corelib/src/spine.rs:141–151,240–243`).
- **Bulk isolation and loud refusal:** subscribers own separate bulk state; subscription and control overflow return typed errors without fallback queues (`crates/corelib/src/spine.rs:217–228,240–244,250–259`).
- **Close/high-water:** close prevents further admission while preserving buffered data; every existing subscriber receives `Closed` on subsequent drains. High-water uses the maximum published sequence per session, including dropped events (`crates/corelib/src/spine.rs:233–237,272–305`). Repeated terminal markers are consistent with the implementation’s documented drain semantics.
- **Determinism:** all six tests use explicit publish/drain operations, without sleeps or threads in assertions (`crates/corelib/tests/spine.rs:47–329`).

### Findings
- **P0 — Unbounded retained session metadata.** `crates/corelib/src/spine.rs:200,237,301–305` appends a high-water entry for every distinct session, with no cap or reclamation—even with zero subscribers or immediately drained rings. Fixed spine limits therefore do not bound retained memory, contradicting `docs/design/event-spine-v0.md:12–15`.
  **Smallest fix:** bound admitted session metadata and refuse new sessions explicitly at capacity, or scope a spine to one session; add a distinct-session saturation test.

- **P0 — Oversized events allocate before rejection.** `crates/corelib/src/spine.rs:242` clones the entire envelope for each subscriber before `BulkRing::push` checks its byte requirement at lines 134–139. `EventEnvelope.payload` is a public `Vec<u8>` (`crates/corelib/src/envelope.rs:55–75`), so decoder limits do not constrain this API. Arbitrarily large rejected payloads cause arbitrarily large additional allocation despite tiny ring limits.
  **Smallest fix:** check admissibility on a borrowed envelope before cloning; record oversize drops without copying payloads. Test peak allocation rather than only drain length.
  The `payload.len() + 64` accounting also excludes variable identifier storage and vector capacity (`crates/corelib/src/spine.rs:126–130`); it is not an actual allocation-byte measurement.

- **P0 — Merged gaps can be reversed, non-exact, and out of order.** `crates/corelib/src/spine.rs:137–159` merges every drop into one tuple; lines 165–175 always emit it before retained events. With limits `(1,128)`, publish sequence 1 with empty payload, sequence 2 with 65-byte payload, then sequence 3 with empty payload. Sequence 2 is rejected, then sequence 1 evicted: drain returns `Lagged { dropped: 2, first_dropped: 2, last_dropped: 1 }`, then event 3. With larger capacity, oversized events interspersed with retained events similarly produce ranges covering delivered sequences.
  **Smallest fix:** retain bounded, ordered gap records and merge only compatible adjacent runs; explicitly define marker-pressure behavior. Add mixed fitting/oversized tests. This contradicts exact, inline ranges in `docs/design/event-spine-v0.md:42–55`.

- **P1 — Gaps lack session identity.** `crates/corelib/src/spine.rs:60–67,135,154–159` records only sequence numbers, although sequences are session-wide (`crates/corelib/src/envelope.rs:61–62`) and one spine accepts multiple sessions. Dropping A:1 and B:1 yields one unqualified range `1..1` with count 2; a consumer cannot determine which session journals to replay.
  **Smallest fix:** include session identity in gap records and prohibit cross-session merging, or enforce a single-session spine.

- **P0 — Control admission is independent; delivery is not the promised responsive fan-out.** `crates/corelib/src/spine.rs:250–259` only enqueues. `drain` processes bulk first, then destructively empties the global control ring (`:264–281`). With subscribers A and B, publish Cancel, drain A, then B: only A receives cancellation, contrary to the fan-out comment at `:201`. There is no control-only observation path; without a subscriber drain, cancellation is never observed.
  **Assessment:** a synchronous polling transport need not use mpsc or threads, but this implementation proves only independent bounded **enqueueing**, not immediate delivery or cancellation responsiveness promised by `docs/design/event-spine-v0.md:25–28,59–61`.
  **Smallest fix:** expose independently drainable control delivery with explicit recipients and bounded fan-out bookkeeping; specify observation at polling boundaries honestly. Test two subscribers and control observation without bulk draining.

- **P1 — Message limits are not enforced as advertised.** `crates/corelib/src/spine.rs:141–151` breaks out of eviction when empty, then admits an event even when `max_messages == 0`. Also, the pending marker is outside the count despite `SubscriberLimits` documenting that markers count (`:17`); capacity 4 can retain four events plus a marker.
  **Smallest fix:** reject invalid zero limits or define a zero-capacity drop policy, and reconcile marker accounting across API/spec/tests. The test currently permits five records (`crates/corelib/tests/spine.rs:56–69`).

- **P1 — Subscriber tokens are not bound to their owning spine.** `crates/corelib/src/spine.rs:187–190,229,268–269` uses only a slot index. The first subscriber token from spine A successfully drains spine B’s first channel, consuming B’s bulk and controls.
  **Smallest fix:** validate spine identity in each token; add a foreign-token rejection test.

- **P1 — Conformance assertions overclaim the demonstrated guarantees.** `crates/corelib/tests/spine.rs:56–69` measures delivered counts, not allocation; lines 109,173,292 deduplicate sequence coverage, masking overlap despite “exactly once” claims. The control test has one subscriber and observes only after bulk draining (`:178–205`). The close test checks length, not the terminal variant (`:310–311`).
  **Smallest fix:** add deterministic regressions for the findings above, assert exact ordered records without deduplication, instrument bounded storage/peak allocation, and check `Closed`, retained controls, repeated drains, and non-monotonic/multi-session high-water values. Update the allocation claim in `docs/testing.md:6–9`.

- **P2 — Drop-statistics contract mismatch.** `docs/design/event-spine-v0.md:62–64` promises per-subscriber statistics, but `crates/corelib/src/spine.rs:234–245` returns one aggregate count, losing subscriber attribution.
  **Smallest fix:** document aggregate semantics if intentional, otherwise return bounded subscriber-attributed results.

### Merge verdict: BLOCK
Passing gates establish the existing tests pass, not that the bounded-spine acceptance contract holds.

## BLOCKERS
- Bound retained high-water metadata and reject oversized events before copying.
- Make gap records exact, ordered, and session-identifiable.
- Provide genuinely independent, explicitly routed control observation; the current shared destructive drain does not satisfy the normative delivery claim.
- Correct message-limit enforcement and add deterministic regressions demonstrating these guarantees.