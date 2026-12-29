# Hook receipts v0 — journaled hook invocations

Status: implemented contract (additive over
[`hooks-v1.md`](hooks-v1.md) and [`hooks-tasks-v0.md`](hooks-tasks-v0.md)).
The Phase 2 advanced item hooks-v1 deferred ("no receipts yet") ships
here: every hook invocation writes one durable receipt fact with its
outcome, in invocation order, replayable from a journal.

## Claim

A hook invocation is an **invocation** of one subscription at one hook
point. Hooks v1 keeps a bounded in-memory error log, which is lost when
the process ends; a run whose permission hook denied a call, whose
advisory hook retired a session, or whose observer was notified has no
durable per-invocation record. Hook receipts add that record as one
`eve/hook-receipt-v0` custom journal frame per invocation. They add no
new verdict, no new authority, and no new dispatch rule.

## Honesty bounds

- **Ambient authority.** Hook handlers remain supervised plugin
  subprocesses running with the operator's OS authority. Receipts do
  not sandbox, confine, or permission-prompt anything; see
  `docs/design/safety-yolo-v0.md`.
- **A receipt is an audit record, not isolation.** It records what the
  host decided about an invoked hook. It does not prevent a hook from
  doing anything its plugin authority allows, and it is not a
  tamper-evident ledger.
- **A receipt is not a verdict.** Writing a receipt changes no hook
  decision: allow, deny, retire, fail-closed permission denial, and
  fail-open advisory/observer behaviour are exactly v0/v1. The one
  place a receipt can affect an outcome is the pinned write-failure
  rule below: a permission receipt that cannot be journaled fails
  closed before dispatch (a missing audit record never becomes a
  silent allow).
- **No mutation, network, or new write authority.** A receipt cannot
  rewrite args, results, facts, or earlier frames; the hook protocol
  gains no operation, URL, or callback. The only writer is the host's
  receipt journal.
- **No model-facing content.** Receipts are not part of model context
  and do not appear in the transcript. Fact payloads stay bounded
  metadata; no args or tool output are copied into a receipt.
- **Bounded.** Per-receipt size, per-session receipt count, and journal
  segment size are pinned (§Bounds). A pathological hook loop cannot
  grow the journal without limit.

## Journal

A receipt is one `EventKind::Custom` envelope:

- schema tag `eve/hook-receipt-v0`, followed by `\n` and one flat JSON
  object (the same tagged-payload shape as `eve/hook-retire-v0` in
  `crates/hooks/src/retire.rs`);
- plugin provenance `hooks` (`PluginId` `hooks`, the same provenance
  the retirement record uses);
- schema version `V0`;
- session id and branch from the host's session;
- dense per-journal sequence from the segment writer.

**Where it lives.** Receipts live in a dedicated locked segment journal
at `<session-root>/hook-receipts/` (same `LockedSegmentWriter`
discipline, 1 MiB segment rollover, 64 MiB quota budget, `<dir>.lock`
sibling lock as the `goals/` side journal). The session's main
`segments/` journal has exactly one writer, held by the loop for the
whole run, and a second writer against it is refused by the kernel
lock. A hook runs inside that loop, so receipts take their own journal
rather than racing the loop's writer or weakening the single-writer
rule. The journal is opened only when a host has hooks to dispatch.

**Ordering.** Receipts append in invocation order: the receipt
journal's dense sequence is the session's receipt order. Each receipt
additionally carries `order`, the 0-based invocation index within the
fact dispatch that produced it (chain order; observers continue the
numbering after the advisory invocations). So both the position within
one fact's dispatch and the session-wide order are durable.

**Replay.** `hooks::read_receipts(dir, session)` replays the journal
lock-free, filters by the session id, and refuses malformed receipts
rather than reading them as empty (the same rule as
`read_retirements`). A receipt whose session is not the requested one,
or whose payload exceeds the size bound, is malformed or foreign and
never silently skipped as a valid record.

## Receipt fields

The payload after the schema line is one flat JSON object with exact
keys, all required:

| key | type | rule |
| --- | --- | --- |
| `v` | integer | payload version, `1` |
| `hook` | string | subscription name, 1..=128 bytes of ASCII graphics |
| `kind` | string | invocation channel: `pre_tool`, `post_tool`, `turn`, `session`, `observe` |
| `fact` | string | the hookable fact name for the invocation (e.g. `tool_completed`, `session_started`, `channel_turn`); for the class-based points `pre_tool`, `post_tool`, `turn` the point word |
| `scope` | string | the subscription's declared channel scope word: `*`, `<adapter>`, or `<adapter>:<scope>` (at most 64 bytes, `[a-z0-9._:-]` plus `*`) |
| `outcome` | string | `allow`, `deny`, `retire`, `observe-noop`, `error` |
| `order` | integer | 0-based invocation index within the fact dispatch |
| `text` | string | bounded verdict/reason/error text: ASCII graphics and space, at most 300 chars (`MAX_HOOK_TEXT_CHARS`); empty string when the outcome carries no text |

`kind` and `fact` together name the hookable position: a session fact
dispatch has `kind: session` with `fact: <FactName>`; an observer
notification has `kind: observe` with the fact name (or notification
point word) it observed; a pre-dispatch policy answer has `kind:
pre_tool`, `fact: pre_tool`.

### Outcome vocabulary

The outcome is a closed set of five:

- `allow` — the hook permitted or accepted the invocation: a permission
  pre-tool allow, an advisory pre/post-tool allow or note, an advisory
  turn `continue`, an advisory session/fact `continue`.
- `deny` — a permission pre-tool deny (fail-closed; `text` is the
  bounded deny reason and the call does not dispatch), or an advisory
  pre-tool deny recorded fail-open exactly as v1 does, or a turn `stop`
  verdict (`text` is the stop note, or `stop` when the reply carried
  none). An advisory deny does not veto; its receipt says what the hook
  answered, not what the host enforced.
- `retire` — an advisory session/fact retire verdict (`text` is the
  bounded reason). The retirement record `eve/hook-retire-v0` is still
  written as v1 specifies; the receipt is the per-invocation record,
  the retirement envelope remains the durable cause.
- `observe-noop` — a fire-and-forget `hook/observe` notification was
  enqueued for an observer. Observers have no reply and cannot change
  anything; `text` is empty.
- `error` — the invocation failed: timeout, transport death, plugin
  error, or malformed reply. `text` is the failure class word
  (`timeout`, `transport`, `plugin`, `malformed`). The host's
  fail-closed (permission) or fail-open (advisory/observer) posture is
  unchanged, and the bounded error log still records the failure.

## Bounds and failure policy

| bound | value | behaviour past the bound |
| --- | --- | --- |
| receipt payload | `MAX_RECEIPT_BYTES` = 1024 bytes (JSON payload, excluding the schema line) | append refuses (write failure), never writes a partial receipt |
| verdict text | `MAX_HOOK_TEXT_CHARS` = 300 chars, sanitised ASCII graphics + space (v0 `head`) | truncated to a prefix before encoding (existing hook-text policy) |
| receipts per session | `MAX_SESSION_RECEIPTS` = 4096 | append refuses once the journal holds 4096 receipts; counted as a write failure |
| segment size | `MAX_SEGMENT_BYTES` = 1 MiB | the segment writer rolls over (never splits a frame) |
| journal budget | 64 MiB | the segment writer's quota refuses further appends |

Field bounds are enforced on encode and on parse; a malformed or
foreign receipt never reads as valid.

**Write failure is surfaced, not swallowed.** The chain's receipt
writer is optional (a chain without one behaves exactly as v1). When a
receipt cannot be appended (I/O error, lock lost, payload bound,
session cap), the host sees it:

- **Permission pre-tool paths fail closed.** If the receipt for a
  permission hook invocation cannot be written, the pre-tool decision
  denies before dispatch with a reason naming the hook and the receipt
  failure. An admission decision that cannot be audited is not allowed
  through.
- **Advisory, observer, turn, session-fact, and retire paths are
  bounded fail-open.** Their verdicts and fail-open policy are
  unchanged; the write failure is appended to the chain's bounded
  `receipt_failures()` list (at most `MAX_HOOK_ERRORS` = 128 entries,
  overflow counted in `dropped_receipt_failures()`), and the host is
  expected to surface the list (the CLI prints a one-line notice to
  stderr for each failure). A retire verdict is still honored even if
  its receipt write fails; the retirement journal has its own failure
  surface (`SessionError::RetireJournal`).
- **Open failure.** A host that cannot open the receipt journal (lock
  held, I/O error) runs with no receipt writer and reports the open
  failure through the same host surface; it does not fail the session
  open.

## What a receipt is not (explicit failures)

- **Not isolation or sandboxing.** See the honesty bounds.
- **Not a verdict input.** Nothing in dispatch reads a receipt.
- **Not a transcript or model-context frame.** Receipts are an audit
  journal, not conversation.
- **Not the session's main journal.** `wisp replay` over `segments/`
  does not show receipts; the dedicated view is `wisp hooks receipts`.
- **Not a distribution or remote surface.** No registry, upload, or
  network call reads receipts.
- **Not a hook code execution path.** The declaration markdown stays
  data; receipts record invocations of existing plugin contributions.

## Audit surface

```
wisp hooks receipts <session-root> --session <session-id> [--json]
```

- Reads `<session-root>/hook-receipts/` lock-free through
  `hooks::read_receipts`. A journal belonging to another session is
  refused (exit 1) rather than shown as empty — the view never mixes
  sessions. A missing journal directory prints the empty notice and
  exits 0; a malformed journal prints the reason and exits 1; a usage
  error exits 2.
- Text lines, one per receipt, in journal sequence order:

  ```
  <sequence> <hook> kind=<kind> fact=<fact> scope=<scope> outcome=<outcome> order=<order> text=<text>
  ```

  `text=` is empty when the receipt carries no text.
- `--json`:
  `{"session":"<id>","receipts":[{"sequence":N,"hook":"...","kind":"...","fact":"...","scope":"...","outcome":"...","order":N,"text":"..."}]}`.
- The command starts no session or plugin, executes no hook code,
  creates nothing, and makes no network call (the read-only posture of
  `wisp hooks list`).

## Where the proof lives

- `crates/hooks/src/receipt.rs` — `HookReceipt`, `ReceiptOutcome`,
  `ReceiptJournal` (locked append with cap and size bound),
  `read_receipts` lock-free replay with malformed refusal.
- `crates/hooks/src/wire.rs` — `receipt_payload` / `parse_receipt_payload`
  flat JSON codec and bounds.
- `crates/hooks/src/lib.rs` — every invocation path emits one receipt
  (pre-tool permission and advisory, post-tool advisory, turn, session
  facts, observe notifications) with the documented outcome and
  `order`; permission receipt write failure fails closed; bounded
  `receipt_failures` for the rest.
- `crates/hooks/tests/receipts.rs` — per-path receipts and order, deny
  text preserved with fail-closed unchanged, retire cause receipted,
  observe receipted, truncation and payload/cap bounds, write-failure
  policy, malformed refusal, and receipts changing no verdict.
- `crates/cli/src/hooks_cli.rs` + `crates/cli/tests/hooks_decl.rs` —
  `wisp hooks receipts` text/JSON, empty journal, malformed journal,
  usage and exit codes; argv spec, registry, completion, and the
  command-count claims gating the unchanged command count (new verb on
  the existing `hooks` command).
- `crates/cli/src/session.rs` — the loop's hook path opens the receipt
  journal for configured subscriptions and enabled declared hook files
  (`docs/design/hooks-wiring-v0.md`) and surfaces write failures.
