# Tool approval shapes v0 (`always`/`once`/`auto`/`steered`, `ask_question`)

Phase 2 parity slice: eve's approval helper shapes, the decision-model
seam behind `auto()`, `steered()` joins, and the opt-in `ask_question`
tool. Contract first; the host path lands against this document.

Cited eve docs (main-branch docs; read 2026-12-28):
`https://eve.dev/docs/human-in-the-loop`,
`https://eve.dev/docs/tools`,
`https://eve.dev/docs/concepts/built-in-tools`,
`https://eve.dev/docs/concepts/security-model`. Wisp reimplements the
behaviour in Rust; the local copies live outside the tree and only the
semantics are cited here.

## The shapes

Eve attaches an `approval` policy to every tool — `never()`, `once()`,
`always()`, `auto()`, `steered()`, or a function — and an agent-wide
policy composes with each tool's. Wisp adopts the same five shapes as a
first-class vocabulary in `pluginapi::approval::ApprovalShape` (helper
constructors `never()`, `always()`, `once()`, `auto()`, `steered()`):

| Shape      | What it says |
| ---------- | ------------ |
| `never()`  | No gate from this source. The default when omitted. Does not remove a gate another source adds. |
| `always()` | Ask a person before every call. The answer is never remembered. |
| `once()`   | Ask until a person approves; remember that approval for the tool's final name for the rest of the session. |
| `auto()`   | Send the exact call to a decision classifier: `clear` runs, `caution` (or any failure/incomplete input) asks. |
| `steered()`| Ask the turn's caller when other people's messages joined the running turn; otherwise leave the decision to the other sources. |

Eve's rules, kept as stated:

- A call that waits for approval has not started; a denied call never
  runs. (Wisp's admission queue is sequential: sibling calls from the
  same model response wait behind a parked call; see the not-shipped
  list.)
- Omitted approval behaves like `never()`.
- An agent-wide policy can add a gate to any call, including one whose
  tool omits approval. Composition keeps the **stricter** result:
  denied > user approval > allowed; `undefined`/not-applicable from a
  source leaves the other source's decision. A source can add a gate
  but never remove one.
- A plain `always()`/user-approval from the agent-wide policy asks on
  every call, even for a tool whose `once()` approval a person already
  gave. `once()` memory covers only prompts that a `once()` status
  asked for.
- Approval is consent, not authorization and not exactly-once: it does
  not make a side effect idempotent, and the approved call still runs
  with the requesting caller's authority (wisp: the ambient user
  authority of the session, never an approver's).

## One authority model

The shapes do not get a second gate beside the existing one. They
compose inside `ApprovalGate::check` with every rule that is already
there, and every check still appends exactly one audit record:

1. **Catalog / schema** — unknown tools and schema-invalid arguments
   refuse before any shape is consulted.
2. **Hard denies and allowlist** — `policy.deny_tools` (user and
   project layers additive; literal names) plus the selected agent's
   tool allowlist refuse before any shape is consulted. `never()`,
   `auto()` clear, and an accepted caller approval can never widen
   these.
3. **Base policy rule** — `ApprovalPolicy::{default, per_tool}` with
   the existing `PolicyRule::{Allow, Ask, Deny}`, including the armed
   `destructive_gate` (`destructive_class` pins classified names to
   `Ask` under an `Allow` default) and the `danger_outranks_owner_allow`
   lane. A `Deny` base rule is final; a base `Ask` is a plain
   user-approval source.
4. **Shape sources** — the tool's own shape and the agent-wide shape,
   each defaulting to `never()`, evaluated for the exact call:
   - `always()` → ask (not remembered);
   - `once()` → ask unless this session already holds an approval for
     the tool's final name;
   - `auto()` → classify (below), `clear` adds nothing, `caution` asks;
   - `steered()` → ask only while a steer from someone other than the
     turn's caller has joined the turn; otherwise adds nothing.
5. **Session grants** — a remembered approval (from `once()`, or a
   restored legacy session grant under a plain base `Ask`) satisfies
   an ask only when the asking sources are a plain base `Ask` alone or
   `once()` alone. When a plain `Ask`/`always()` and another source
   both ask, the plain ask dominates: it asks every call and remembers
   nothing. A denial of a `once()` prompt revokes an earlier `once()`
   approval (the next call asks again). Approved `once()` grants ride
   the existing `<root>/session.cache` persistence, `grant_scope`, and
   `/policy` revocation paths — there is no new grant store.
6. **Ask** — no approver installed means `DeniedHeadless`; an
   approver refusal records `DeniedByAsk`; an approver error records
   `DeniedHookFailed`. Exactly one audit row records the whole check,
   with the deciding authority in `detail` (`policy allow`,
   `auto classifier clear`, `session approval`, `approver allowed`,
   …).

`ApprovalGate::rule_for` (and the loop/session peeks over it) keeps
reporting the base policy rule; the destructive gate and the provider
schema filter keep their current meaning. A new peek,
`needs_prompt(tool, args, caller_present)`, performs the full
resolution without recording anything or admitting anything, and
caches one classifier verdict for the matching dispatch so `auto()`
runs once per call, not twice.

### Where shapes are declared

User config (the operator's own layer) gains two keys beside
`policy.deny_tools`:

```text
policy.approval = never | always | once | auto | steered
policy.approval.<tool-name> = never | always | once | auto | steered
```

`policy.approval` is the agent-wide shape (eve's `approval` in
`agent.ts`); `policy.approval.<tool>` is that tool's own shape
(`defineTool({ approval })`). Values are validated at startup; an
invalid value stops startup like an invalid `deny_tools` entry. The
keys are user-layer only: a project config can suggest them, but the
suggestion is ignored with one notice (the same no-auto-exec rule
`tools.builtins` keeps — a checked-in repo may not set the operator's
approval posture). No new CLI command is added: the session's existing
`/policy allow|ask|deny` still sets the base default, and the shapes
are declared in config. `session.cache` keeps persisting the base
default and session grants as before.

### `once()` memory

`once()` remembers the latest answer to its prompts for the tool's
final name across turns and context clears until the session ends:
approval inserts the tool into the gate's session approvals, denial
removes it, and only prompts asked because a `once()` source was the
sole asker are remembered. `always()`, `auto()` asks, `steered()`
asks, and a plain base `Ask` record nothing (the base `Ask` keeps
honoring a restored legacy grant and a custom approver's
`remember_approval()` exactly as before). One approval covers later
calls whatever their input; a remembered approval is consent, not
authorization — hard denies, schema, and base `Deny` still run first.

## `auto()` and the decision-model seam

`auto()` classifies the **exact** call — tool name and validated
argument bytes — through a host-injected seam:

```rust
pub trait AutoClassifier {
    fn classify(&mut self, request: &ClassifierRequest<'_>) -> Result<AutoVerdict, String>;
}
pub enum AutoVerdict { Clear, Caution }
```

- `Clear` lets that source add nothing: the call runs only if the
  rest of the authority model also allows it (`AllowedByPolicy`,
  detail `auto classifier clear`).
- `Caution`, a classifier error or timeout, and incomplete input
  (argument bytes over the 64 KiB eve cap, `AUTO_MAX_INPUT_BYTES`)
  ask a person. Headless gates deny (`DeniedHeadless`); a refusal
  records `DeniedByAsk`; nothing is silently allowed.
- **No classifier installed is not a clear verdict.** Wisp ships no
  decision model and makes no network call in its gates: with no
  classifier installed, every `auto()` evaluation takes the failed
  review path and asks (headless: denies). The contract is honest
  about what `auto()` is: a classifier's opinion, not a guarantee, and
  when a classifier is installed, the tool name and input go to that
  classifier's provider.
- The conformance fixture is `ScriptedClassifier` (scripted
  `Clear`/`Caution`/error verdicts plus the seen requests). Production
  injects a real classifier through `ApprovalGate::set_classifier` /
  `AgentLoop::set_approval_classifier`; the offline gates use the
  fixture only.
- A direct `invokeTool`-style call that `auto()` would ask about is
  rejected rather than parked: wisp's channel host turns `Ask` into a
  headless denial unless a UI answer wait is configured, and the
  channel decision surface settles `auto()` asks exactly like other
  approvals.

## `steered()` joins

Eve records, in `ctx.session.auth.steeredBy`, the people other than
the turn's caller whose messages joined the running turn. Wisp has no
signed-in principals (local-first, ambient user authority); its
honest analog is **surface provenance**:

- A **steer-inbox message** (`steer.inbox`, written by `wisp steer`,
  a channel host's busy delivery, or another supervisor process)
  carries someone else's words into the running turn. When such a
  message joins a running turn it is recorded as a `steeredBy` entry
  (its delivery token) on the loop's approval gate.
- The **caller's own** message (operator queue steering into the
  turn, a new local prompt) and an **accepted caller approval** clear
  the list. A denial, a rejected approval, or a non-caller answer
  does not clear it.
- A turn starts with the list empty.
- `steered()` asks only while the list is non-empty. When it asks:
  - **Only the turn's caller can approve.** In wisp the caller is the
    local interactive surface holding the session's stdin/TUI (the
    answer `plain.rs`/the key driver reads); an answer arriving
    through the supervisor answer file, `wisp answer`, the web
    approval route, or the channel decision surface is *not* the
    caller and is refused with `DeniedBySteered` without running the
    call.
  - An accepted caller approval clears the list, so one approval
    covers later calls until another steer-inbox message joins. A
    caller denial keeps it set.
  - When the surface has **no caller** (headless `wisp exec`, a
    queue worker, a schedule, or a headless channel turn with no
    interactive caller present), `steered()` **denies instead of
    asking** — no park, `DeniedBySteered`.
- Honest limit: this is surface provenance, not authenticated
  identity. Two terminals of the same OS user are distinguished by
  which file/stdin path the answer came through, not by a principal.
  That is the trust model the rest of the local harness keeps.

## `ask_question` (opt-in built-in)

Eve ships `ask_question` as an opt-in built-in, not in the default
loadout: the model asks one question, optionally with two or three
mutually exclusive choices, and waits for the answer.

Wisp adds it as the optional built-in `ask_question` under the
existing user-config key `tools.builtins` (comma-separated; along
with `diagnostics`), absent from the default loadout and ignored when
suggested by a project config, with the same degrade-with-notice
behaviour as `diagnostics`. The model-visible tool is
`tool/ask_question` (host namespace, matching `tool/diagnostics`),
read-only by shape (not classified destructive).

Schema (`ParamSchema`; `options` is a JSON value, `ParamKind::Json`):

```json
{
  "question": "string, required, 1..=2000 bytes",
  "options": [
    {"label": "string, 1..=80 bytes", "description": "string, 1..=200 bytes"}
  ]
}
```

- `options` is optional. When present it must be an array of **2 or
  3** mutually exclusive choices, each with a non-empty label and a
  one-sentence description; anything else fails the call with a named
  reason the model reads. Free text is always a valid answer, so
  there is no "Other" option.
- The tool follows the same approval gate as every other cataloged
  tool (`policy.approval.tool/ask_question`, base policy, `deny_tools`,
  schema, journal). Eve exempts its built-in from approval gating;
  wisp keeps the one authority model and documents the divergence:
  under `/policy ask` the call is confirmed before the question parks,
  and `policy.deny_tools = tool/ask_question` denies it.
- When the session cannot request input (headless `wisp exec` with no
  answer wait, queue run, schedule, or any non-interactive execution
  surface), the call does not park: it returns
  `{"status":"unavailable"}` immediately and the model continues on
  its own judgment.
- When it can ask, it parks through the existing parked-question
  machinery:
  - publishes `question\n<question>\n- <label> — <description>…` to
    `<root>/ui.outbox` under a fresh request id (`eve/ui-v0`);
  - frontends: the local interactive surface asks the operator (plain
    line prompt, or the fullscreen question prompt that takes a
    typed answer); the headless web/channel wait (`WISP_WEB_UI_APPROVAL=1`
    + `WISP_UI_ANSWER_WAIT_SECS`) parks on `<root>/ui.inbox`;
  - the answer settles the same park by id: `eve/ui-answer-v0` text
    is the chosen label or typed answer (matching an option's label,
    or its 1-based option number, returns that label; any other
    non-empty text is returned as typed). `wisp answer --text <answer>
    --dir <root> --session <id> <qid>` writes it; the existing `y|n`
    form is unchanged and keeps refusing non-consent words. The host
    channel decision surface (`SessionSink::decide`) gains an optional
    `answer` text on `ChannelDecision`; a `question` park requires it,
    a `confirm` park keeps the `allow` boolean.
  - results the model reads: `{"status":"answered","answer":"…"}`;
    `{"status":"unavailable"}`; `{"interrupted":true}` when the
    question is dismissed or the turn is cancelled before an answer
    (the call does not run its question; the model reads the
    interruption).
- The call is journaled and gated like any other tool call; the
  answer rides the pending-call result, so history replay and the
  provider's tool-result pairing agree.

## Explicitly not shipped

- **No bundled decision model for `auto()`.** The seam is real and
  tested with a fixture; production must inject a classifier, and
  without one `auto()` asks (never allows). No live-model calls in
  the gates.
- **No custom approval prompt text or `response` policy** (eve's
  object form `{request, prompt, response}` and designated approvers):
  wisp keeps the one prompt text and local caller model.
- **No subagent or workflow-tool policy inheritance beyond the local
  loop**: wisp's host gates each cataloged tool call in the session
  process; there is no remote-agent deployment policy layer.
- **No dynamic `approval` function per tool** like eve's TypeScript
  policy callbacks; shapes are declarative (`never`/`always`/`once`/
  `auto`/`steered`) and the base `Allow`/`Ask`/`Deny` rules stay
  exact-name policy.
- **No per-prompt multiple-approval batching and no sibling-call
  concurrency**: wisp parks one prompt at a time and dispatches one
  model plan at a time, so other calls from the same response wait
  behind a parked call rather than running while it waits; eve's
  "denial among the answers wins" case is represented by sequential
  prompts, and a single denial still revokes a `once()` grant.
- **No durable park resume across process death for `ask_question`**
  (nor for approvals): the wait lives in the session process and
  settles through files another process writes; a killed process does
  not resume the parked call.
- **No web approval UI for `question` parks**: the existing web
  `pending_approval` surface parses `confirm` only; questions settle
  through the interactive surfaces, `wisp answer --text`, the answer
  file, or the channel host decision surface. Slack/Discord question
  selects are adapter work outside this slice.
- **No withdraw-on-steer for a parked question**: a steer message
  arriving while a question is parked waits for the question to settle
  and is delivered on the next model request (eve withdraws the
  question and returns `{interrupted:true}`); local dismissal and turn
  cancellation do return `{interrupted:true}`.
- **No sandbox or containment claim**: shapes and questions are
  approval/consent machinery only; subprocess plugins still run with
  ambient user authority (`docs/design/safety-yolo-v0.md`).

## Regression coverage (shipped with the implementation)

- `pluginapi` approval tests: shape composition (stricter wins, deny
  and destructive gate precede shapes); `always()` asks each call;
  `once()` holds after the first grant, a denial revokes it, plain
  `Ask` dominates `once()` memory; `auto()` clear/caution/error/oversize/
  absent-classifier; classifier runs once per call through peek →
  check; `steered()` inactive/active, caller-only approval clears the
  list, non-caller denied, no-caller surface denies instead of asking;
  peek records nothing.
- `config` tests: `policy.approval` and `policy.approval.<tool>` parse
  and validate; project-layer shape suggestions are ignored with a
  notice; `tools.builtins = ask_question` validation alongside
  `diagnostics`.
- `cli` unit tests: `needs_prompt` admission for each shape through the
  loop; ask_question park → outbox question → answer from stdin or the
  answer file → model sees `{"status":"answered","answer":…}`;
  headless returns `{"status":"unavailable"}`; interrupted on
  dismissal; `DeniedBySteered` for a supervisor answer and the
  no-caller exec path after a live steer join; channel host `decide`
  settling a `question` park with an `answer` and refusing a missing
  one.
- `cli` process tests (`optional_builtins.rs`, `answer.rs`): the
  shipped binary with `tools.builtins = ask_question` offers the tool
  only when enabled; `wisp answer --text` writes the answer line; a
  configured shape (`policy.approval.tool/shell = always`) parks and is
  answered; `policy.deny_tools` still refuses first.
