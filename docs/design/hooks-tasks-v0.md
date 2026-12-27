# Session hooks and bounded background tasks v0 (EVE-65)

Additive v1 extension (declarative event-map hook files, `*` wildcard
over the hookable-fact vocabulary, channel-scoped declarations, and
session retirement with a journaled cause) is specified in
[`hooks-v1.md`](hooks-v1.md). The six session event names and four
hook points below stay exact and frozen.

## Claim

WISP can observe the lifecycle of a host session without adding a second
plugin protocol or changing `core`/`loop`. The existing supervised
hook chain gains one additive `hook/session` call for advisory hooks and
uses the existing fire-and-forget `hook/observe` notification for observers.
The host owns the lifecycle boundary and supplies the session identity.

Background work is host-owned and session-scoped. `tasks` provides a
small std-only task manager for trusted host closures. It has bounded active
work, labels, retained completion reports, output/error heads, and task ids.
Completion is reported only after the worker returns an explicit success,
failure, cancellation, output-limit, or panic outcome. A task completion is
then projected into the session hook stream as metadata; raw task output is
returned to the host, not copied into hook frames.

## Session event contract

The public `eve_hooks::SessionEvent` values are:

- `session_started(session)`;
- `turn_started(session, turn)`;
- `tool_completed(session, tool, ok)`;
- `turn_completed(session, turn, outcome)`;
- `task_completed(session, task, label, status, output_bytes, error?)`; and
- `session_finished(session, outcome)`.

The wire body is a strict, flat object with an `event` discriminator and a
validated session id. Counters are unsigned decimal values and `ok` is `1`
or `0` (`session_event_shapes_and_event_names`). Task output is deliberately
represented by its bounded byte count; the task report remains the
host-owned result, and an error longer than the event's own bound
(`MAX_SESSION_ERROR_BYTES`, 512) still
projects the completion rather than being dropped
(`session_task_error_beyond_event_bound_still_projects_completion`).
The two halves need different evidence, and it is worth saying why: the
integration fixture observes that a completion arrived, but not how much
error text rode along — the observer retains event names, not bodies —
so the *boundary* is pinned where it is decided, in the crate
(`a_task_error_over_the_event_bound_is_clamped_to_the_constant`: exactly
the bound is delivered whole, one byte more is clamped to it as a
prefix, and the clamp floors at a UTF-8 character boundary, which a
slicing clamp would panic on inside the projection). The earlier fixture
pinned the exception with the bound written in a comment, so raising it
to 2048 left every assertion satisfied while the exception stopped being
exercised. Event
fields are validated before a call or notification is attempted, and the
distinction matters: a field over `MAX_SESSION_FIELD_BYTES` (128) is
**refused, not clipped**. The whole event fails with
`session event field exceeds its bound` and nothing is delivered
(`session_event_fields_are_refused_past_the_bound_not_clipped`), exactly
at the bound encoding and one byte over refusing.

"Bounded" would be the wrong word — it reads as truncation, and the
documented task-*error* exception above encourages that reading. It is
the exception that makes the general rule worth stating. Clipping would
also be the wrong behaviour here rather than merely a different one: the
host would receive a frame naming a tool that does not exist under that
name.

For an advisory hook, the host calls `hook/session` and accepts the same
optional `{\"note\":\"...\"}` reply shape used by post-tool hooks. Hook
text is sanitised before it is stored, and the filter is broader than it
may look: a character survives only if it is ASCII graphic or a literal
space, so **every accented letter, CJK character, and emoji is replaced
by a space**. Session event fields deliberately do *not* do this: they
reject control characters only and encode non-ASCII verbatim, so a
lifecycle frame keeps an accented or CJK tool name intact
(`session_event_fields_keep_non_ascii_but_refuse_control_characters`).
The two paths are not interchangeable and the difference is intentional:
routing session fields through the note sanitiser would replace tool
names with spaces in lifecycle frames, which looks like a refactor and
behaves like data loss.

Control characters in a session field are refused outright rather than
escaped, even though the JSON encoder knows how to escape them. A
refusal is visible; an escaped control character is something every
downstream parser has to agree about. Quoting is the escape path that
is reachable, and it is exact — a quote in a tool name cannot terminate
its string early. A hook replying `héllo wörld` leaves the host holding
`h llo w rld`, and a note written entirely in a non-English language
arrives as a run of spaces. Nothing errors and the length is still
right — the content is simply gone. Control characters are sanitised for
the same reason a tab would otherwise split a field
(`hook_note_text_is_sanitised_to_ascii_graphics`).

Truncation to `MAX_HOOK_TEXT_CHARS` (300) happens after that, so the
char budget and the byte budget agree here: the output is pure ASCII by
construction. The agreement is a property, not a comment: the loop
counts *bytes*, and only matches a character count because every
character the sanitiser keeps is ASCII. Both ends of the bound and that
agreement are measured, on notes longer than anything the earlier
fixtures used — a note of exactly 300 characters is stored whole, 301 is
cut to the cap as a *prefix*, and a 300-character note of two-byte
characters still fills the cap and stores one space per rejected
character
(`hook_note_truncation_lands_exactly_at_max_hook_text_chars`). A
transport, plugin, timeout, or malformed reply is fail-open and enters the
bounded hook error log (`session_advisory_failures_are_fail_open`, and
`advisory_fail_open_and_notes` for the post-tool shape it shares).

The posture splits by class, and both halves are pinned. **Permission
hooks fail closed**: a hook that dies, hangs, or answers with an
unparseable reply denies the call, naming the hook and the posture
(`a_failing_permission_hook_denies_fail_closed`). Transport failure and
malformed reply are driven separately, because they are separate
branches that meet at the same decision. An unanswered question is
treated as "no" — fail-open here would not cost a lost advisory note, it
would let a crashed permission hook wave every tool call through
unchecked, which is the worst outcome this crate has. The failure is
recorded against the hook, so a block stays explainable after the fact
rather than becoming a silent deny.

Note that the permission short-circuit test does not cover this.
`permission_order_and_short_circuit` stages a crashing hook and asserts
it was *never called*, because an earlier hook denies first — which is
what it is for. The crash path needs a chain containing only the failing
hook. Observer
hooks receive the same body as a
non-blocking `hook/observe` notification (`observers_never_block`). Permission hooks remain limited to
pre-tool admission and are not invoked for lifecycle facts: a lifecycle
fact cannot safely be made into an authorization decision after the effect
has happened. The restriction is total — a permission hook is called
once, for admission, and receives no post-tool, turn, or observe traffic
(`permission_hooks_are_invoked_only_at_pre_tool_admission`). This holds
by construction at every dispatch point, but structure is not a test: the
filter is a class comparison, and one that drifted to the wrong class
would quietly start feeding lifecycle facts to a policy plugin whose
answer cannot mean anything. The failure would be subtle — a late
invocation reads as a policy decision the host then ignores, or worse,
acts on.

The chain may be bound to a session with `HookChain::for_session`. The
existing `HookExecutor` and `SteeringProvider` then project tool and turn
completion facts automatically
(`session_bound_decorators_project_tool_and_turn_completion`), while hosts
explicitly project start, turn-start, task-completion, and finish
boundaries through `SessionRuntime`
(`session_runtime_orders_lifecycle_and_reports_task_completion`).

## Background task contract

`TaskManager` is constructed for one host/session and accepts only explicit
`Send + 'static` closures. `TaskLimits` bounds active tasks, retained
completion reports, label bytes, error bytes, and result bytes; each bound is
also checked against an absolute manager cap, so a pathological host
configuration is still bounded (`invalid_limits_and_labels_refuse_without_workers`).
A task label outside printable ASCII is **refused**, not mangled: the
accepted range is `0x20..=0x7e` excluding quotes and backslashes, and a
non-ASCII label means the task never starts and the host sees an error
naming it (`a_label_outside_printable_ascii_is_refused_before_any_worker_starts`).
That is deliberately the opposite of the hook-note policy — `hooks`
blanks non-ASCII to spaces instead — and the difference is not stylistic.
Refusing is loud and leaves no worker running; blanking starts the task
under a name nobody chose and reports a label matching no input.
All five caps are asserted at their boundary — each accepts exactly its
cap and refuses one past it
(`every_absolute_cap_accepts_its_own_value_and_refuses_one_past`). The
boundary is the point: the default limits sit *exactly* on the label and
output caps, so an off-by-one in either comparison would reject the
crate's own default configuration. That is the cheapest canary here, and
it is why `TaskLimits::default()` is validated before anything else.
`max_output_bytes` is deliberately the one field with no zero check: a
zero bound retains empty results only and reports `OutputLimit`, which is
a supported configuration rather than a gap.
A full active set refuses a new submission before spawning a thread
(`active_bound_is_checked_before_spawn`). Task ids are
manager-generated (`task-N`) and never reused by that manager
(`task_ids_are_never_reused_across_completions_and_eviction`). The id
is the only thing tying a completion report back to the work that
produced it, so reuse would file late reports against the wrong task
with no error anywhere — every id well-formed, the history simply
wrong. The fixture cycles more tasks than the active and report bounds
can hold, forcing completions, drains, and history eviction between
submissions, because that is the state in which a recycled id first
collides.

Note for callers: `TaskId` orders as a string, so `task-9` sorts after
`task-10`. Anything that needs submission order must read the numeric
suffix; the monotonicity assertion does exactly that.

A worker receives a cooperative `TaskContext`; it can observe cancellation or
return `Cancelled` at a checkpoint. Cancellation is a request, not a claim
that an arbitrary closure was preempted
(`cancellation_is_reported_after_worker_returns`). Panics are caught and
become a bounded failed report, and a result over the output bound is
reported as `OutputLimit` and never retained
(`failure_panic_and_output_limit_are_typed_and_bounded`). "Never retained"
means nothing at all — not even a truncated prefix
(`an_oversized_result_is_reported_and_never_retained`). A prefix is the
worst of the three options: it is not what the task produced, but it is
shaped exactly like a result, so a host that renders it cannot tell it is
incomplete. The bound is asserted in both directions, because a rule that
dropped anything non-empty would satisfy "never retained" perfectly and
be useless, and the overshoot in the fixture is a megabyte because the
property claimed is that retained memory does not scale with what the
closure returned.
`poll_completed` is
non-blocking and deterministic by task id; `wait_for_all` uses a caller
provided deadline. Pending completion reports are never silently evicted;
only already-returned historical reports age out, and that count is bounded
(`completion_is_reported_once_and_retained_in_history`). The distinction is
between losing work and losing a *copy*, and it is now asserted under
pressure rather than only in the easy case
(`pending_reports_are_never_evicted_while_history_churns`): every report
is delivered exactly once, and the accounting partitions — retained plus
dropped equals submitted, so an eviction that went uncounted shows up as a
gap in the sum rather than as a plausible-looking count.

That fixture runs at the minimum legal ratio, `max_reports` equal to
`max_active`, which is where the invariant is tightest. `record` leans on
it: a task leaves the active set before its report is queued, so pending
can hold at most `max_active` reports and never reaches `max_reports`.
That ratio check in `TaskLimits::validate` — not the `debug_assert`
alongside it — is what makes a pending eviction unreachable rather than
merely unlikely.

The other half of that invariant is the admission bound, and it counts
the reports the host has not collected as well as the tasks still
running: `max_active` outstanding in total. A report nobody collected
is still outstanding work, and admitting a task on top of it would let
the pending queue grow past its cap — the queue could then reach
`max_reports`, which the ratio check alone does not prevent, because the
queue is filled by completions rather than by admissions. The manager
refuses the admission instead (`the_pending_queue_never_outgrows_its_cap`
), so the host is told to poll rather than finding a queue that grew
past its bound.

`SessionRuntime` owns the manager, projects each drained report exactly once
to `task_completed`, and refuses `finish` while active work remains. This
keeps a session from claiming its terminal lifecycle event while a task is
still owned by it: a refused finish delivers no `session_finished`, and the
observer sees exactly one terminal event, at the real end
(`finish_refuses_while_a_task_is_active_and_no_session_finished_is_delivered`).
The runtime does not silently retry work, execute plugin
files, or write a second journal: hosts remain responsible for durable task
records if they need replay beyond the session hook observation.

## Host dispatch (shipped)

The CLI subscribes hooks from the user config: `hooks.<name> =
permission|advisory|observer`, one key per subscription, file order is
chain order. The project layer never subscribes — a repo config can
neither arm a veto over the operator's session nor attach an observer
to it — though its `hooks.*` keys still validate as known so strictness
is kept. A registry-invalid name is an unknown key at load (loud, with
the line named); a bad class is an invalid value naming the value
(`hooks_parse_from_the_user_layer_in_file_order`,
`hooks_reject_bad_classes`,
`hooks_reject_registry_invalid_names_at_load`,
`hooks_ignore_the_project_layer`).

Every loop open preflights the subscriptions against the loadout's
committed registry: each name must hold a contribution of the declared
class, or the open refuses with the registry's own reason before the
first turn. Each tool call then builds a per-call chain through the
loadout's supervisor — the lock drops before the dispatch arms run, so
a plugin tool call never deadlocks on the hook's own lock — and
`pre_tool` answers before any arm: allow runs the effect with a
fail-open `post_tool` after, deny fails the call with `hook denied:
<reason>`, journalled verbatim into the settle. The hook's verdict text
is the settle's authorship, durable in the export
(`a_configured_hook_answers_a_tool_call`: an installed gatekeeper
plugin denies `fs/read`, the run fails the turn like any refused call,
and the `CallSettled` payload carries `veto-by-gate-hook`). Advisory
notes used to drain nowhere — `Allow { .. }` discarded them and
`post_tool`'s return went unread — so a hook's note reached
nobody. They now print as one-line stderr notices at the executor
boundary; they still are not journaled and still never change
admission. `tasks` stays library-only: no CLI
surface dispatches background tasks.

## Failure and non-goals

- Hook lifecycle delivery is fail-open for advisory hooks and best-effort for
  observers; it never changes the already-settled tool/task result.
- Background task execution is not a sandbox. Closures are trusted host code;
  external plugin work must use the existing supervised plugin boundary.
- No unbounded queue, implicit retry, network access, or global task pool is
  introduced. The manager's absolute caps make caller-provided limits bounded
  even when a host supplies a pathological configuration.
- A dropped/late observer notification is recorded as hook transport error,
  never presented as delivered completion.
- Session hook events are an observation surface, not durable acknowledgements;
  the journal remains authoritative for session facts.
