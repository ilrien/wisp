# Code mode v0 — the opt-in Rust-native `tool/code` built-in

Status: implemented contract (eve.dev parity, Phase 3 slice). Additive
over the opt-in built-ins in
[`tool-approval-shapes-v0.md`](tool-approval-shapes-v0.md) and the
durable park/journal seam in [`sleep-tool-v0.md`](sleep-tool-v0.md).
Eve's `workflow({ mode: "execute", tools: true })` code mode is the
reference; the **owner decision (2026-12-30)** is the Rust-native shape:
a host-executed tool-composition script with its own small grammar.
There is no JavaScript program, no embedded runtime, and no WASM guest
— the host parses the script and executes each step itself through the
one approval/admission/executor/journal path.

## Claim

Wisp's optional built-in `tool/code` lets the model compose several
cataloged tool calls in one authored script. The host parses the script,
then executes its steps one at a time as ordinary tool calls: each step
passes the same catalog/schema/hard-deny/approval gate, the same
admission and call-frame journal, and the same executor arms and hooks
as a direct call. An approval inside a script parks the turn on the
session's existing approval prompt and resumes after the answer. The
model receives one `tool/code` result — the script's status and its
bound variables — instead of one result per step.

Opt-in through the user layer's `tools.builtins = code`; the tool is
not in the default catalog, is not advertised when the option is off,
and is user-layer only like every optional built-in (a project-layer
suggestion is ignored with the existing notice).

## Grammar (small and explicit, by owner decision)

A script is UTF-8 text, at most **8192 bytes**, with at most **16
steps**. It is line-oriented:

```text
# comment line (ignored, as are blank lines)
let first = tool/shell {"command":"printf hello"}
tool/shell {"command":"$first"}
let report = tool/search {"query":"needle"}
```

- **Step line.** A step is one line of the form

  ```text
  let <var> = <tool> <json-object>
  ```

  or the same without the binding:

  ```text
  <tool> <json-object>
  ```

  `<var>` matches `[A-Za-z_][A-Za-z0-9_]{0,31}` and may be bound only
  once per script. `<tool>` matches `[A-Za-z0-9_./-]{1,128}`. The
  argument object is a complete JSON **object** on that line (no
  argument continuation lines), at most **4096 bytes**. Leading and
  trailing spaces/tabs on the line are ignored. There is no trailing
  content after the JSON object, and any other line shape is a grammar
  error.
- **Value references.** A JSON **string value** whose entire content
  matches `$<var>` or `$<var>.<key>` with further dot-separated path
  segments is replaced, as a whole value, by the bound value at that
  path. It is not string interpolation: `"prefix $x"`, `"$"`, and any
  other string that does not match the reference syntax is a literal.
  Object keys are never references. The variable must be bound by an
  **earlier** step; referencing an unknown variable is a grammar error.
  A path segment is an object key, or a zero-based array index when the
  current value is an array; a path missing from the bound value fails
  the step that used it.
- **What a variable holds.** The step's output text decoded as JSON
  when the whole output parses as JSON, otherwise the output text as a
  JSON string. Only variables are returned to the model; every step's
  full output is its own journaled call frame.
- **Forbidden step tools.** `tool/code` (no recursion),
  `tool/ask_question`, `tool/sleep`, and `eve__tool` cannot be steps;
  listing one is a grammar error. They park or route the turn themselves
  and remain direct calls.
- **No control flow.** v0 has no `repeat`, no `if`, no expressions, no
  arithmetic, and no partial-line comments. Everything the grammar
  accepts is one of the two step-line forms above.

**Error behaviour.** Any grammar error is returned to the model as the
`tool/code` result `{"status":"error","reason":"..."}`. No step runs and
no `eve/code-start-v0` fact is written; the outer `tool/code` call still
passes its own gate/journal and its output is that error result. The
session does not crash.

## Tool surface

User config: `tools.builtins = code` enables the built-in. The
model-visible tool is `tool/code` (host namespace), read-only by shape
(not classified destructive).

Arguments (`ParamSchema`):

```json
{
  "script": "string, required, non-empty, 1..=8192 bytes",
  "name": "string, optional, 1..=64 bytes of [A-Za-z0-9_.-]"
}
```

Unknown fields, a missing or non-string `script`, an empty script, an
oversized script, or a malformed `name` fail the outer call's schema or
request validation with a named reason the model reads. `name` is a
label carried on the journal facts.

## Execution model

1. **Outer call.** `tool/code` is dispatched like every cataloged tool:
   sandbox check, approval resolution, admission, call frames, executor,
   hooks. A hard-denied, allowlist-blocked, schema-invalid, or
   policy-`Deny` outer call is dispatched directly and denied by the gate
   — no script is parsed and no step runs. When approval resolution asks
   a person (`Ask`, `always()`, `once()`, `auto()` caution, `steered()`),
   the outer call parks on the session's existing approval prompt; `y`
   runs the script and re-seeds the one-shot approval for the outer
   call's own dispatch, `n` dispatches the denial record, and Esc cancels
   with nothing journaled for the outer call.
2. **Script start.** Once the outer call is allowed and the script
   parses, the host appends and commits `eve/code-start-v0` with the
   outer call id, optional name, and step count. A start fact that
   cannot be journaled fails the call without running any step.
3. **Steps.** Steps run sequentially, one at a time. Before each step
   the host resolves references, enforces the argument bound, checks the
   sandbox, and asks the approval gate's prompt peek:
   - a required approval parks the turn on the same existing approval
     prompt (same panel, same `y`/`n`/Esc answers, same supervisor and
     headless paths). Answering `y` re-seeds a one-shot approval for
     that exact step call and dispatches it; `n` dispatches the step
     with a one-shot refusal so the gate records the denial, and the
     script stops; Esc cancels the script;
   - the step then dispatches under its own durable call id
     `<outer-call-id>-s<step>` (1-based, truncated to the 128-byte id
     limit) through the ordinary loop path: gate check, admission,
     `CallAdmitted`, output frame, `CallSettled`, executor arm and hook
     chain, exactly as a direct call. The model is **not** sent a tool
     result for a step — its only tool result is the outer `tool/code`
     call's.
   - the first failed, denied, unknown-tool, sandbox-refused, or
     rejected step stops the script (fail-fast). Later steps never run.
4. **Terminal.** The host appends and commits `eve/code-terminal-v0`
   with the outer call id, outcome word, and executed step count, stages
   the final result for the executor, and dispatches the outer
   `tool/code` call through its ordinary gate/admission/journal path.
   The executor's `tool/code` arm returns the staged result as that
   call's output; the model's follow-up round reads it.

No step bypasses the gate. A step approval, denial, hook receipt,
sandbox check, or journal frame is the same code path a direct model
call takes; the gate audits each step as its own exact call.

## Result shapes

The exact JSON the model reads (the outer call's output):

| status | body |
| --- | --- |
| `ok` | `{"status":"ok","steps":N,"vars":{...}}` |
| `error` | `{"status":"error","reason":"..."}` |
| `step_failed` | `{"status":"step_failed","step":N,"tool":"...","reason":"...","steps":M,"vars":{...}}` |
| `denied` | `{"status":"denied","step":N,"tool":"...","reason":"...","steps":M,"vars":{...}}` |
| `time_bound` | `{"status":"time_bound","step":N,"reason":"...","steps":M,"vars":{...}}` |
| `output_bound` | `{"status":"output_bound","steps":M,"reason":"script result exceeds 16384 bytes"}` |
| `unavailable` | `{"status":"unavailable"}` (direct dispatch with no staged result) |

`steps` (and `steps_executed` in the terminal fact) counts steps that
completed before the status was decided; `step` is the 1-based step that
stopped the script. `name` is included as `"name":"..."` on `ok` and
step outcomes when the request supplied one. `vars` maps each bound
variable to its JSON value (or string). A result over **16384 bytes** is
replaced by the `output_bound` body; the step outputs remain in their
own journal frames.

## Journal facts

Both facts ride the existing `EventKind::Custom` envelope owned by the
loop plugin, so protocol v0 wire identities are untouched:

| schema | body |
| --- | --- |
| `eve/code-start-v0` | JSON `{"call","name","steps"}` (`name` is `null` when absent) |
| `eve/code-terminal-v0` | JSON `{"call","outcome","steps_executed"}` with outcome `ok`, `step_failed`, `denied`, `time_bound`, or `cancelled` |

Each step leaves ordinary call frames under its own call id. A grammar
or request error writes no code fact (only the outer call's frames). A
mid-script approval wait is process-local like every approval prompt;
the steps that already ran and the start/terminal facts are durable.

## Bounds

| bound | value |
| --- | --- |
| script size | 8192 bytes |
| steps per script | 16 |
| step argument JSON | 4096 bytes after reference resolution |
| script result | 16384 bytes (else `output_bound`) |
| per-script time | no new step starts after 120 s from script start; each step's own tool timeout still governs the step |
| concurrency | one: a script is a single session call, steps run sequentially, no parallel steps |

The outer call is also subject to the loop's admission output bound
(256 KiB in the session) and the model-facing result cap (8 KiB).

## Honest limits

- **No durable resume of a mid-script approval.** An approval inside a
  script uses the existing in-memory approval prompt; a process death
  while waiting loses the wait like any other approval prompt (unlike
  `tool/sleep`'s durable timer park). Never-dispatched steps are gone;
  dispatched steps remain journaled.
- **Sequential only.** No parallel steps, no fan-out inside a script,
  no loops over unbounded ranges, no conditionals or expressions.
- **No nested parking tools.** `tool/ask_question`, `tool/sleep`,
  `tool/code` and `eve__tool` are refused as steps and stay direct
  calls.
- **No authority beyond the tools.** A script performs no network,
  filesystem, or process action of its own: every effect is a tool call
  under the same sandbox and ambient user authority as everywhere else.
  It is not a sandbox and adds no isolation.
- **Cancel is per step.** Escape/Ctrl+C and the turn cancel latch stop
  the script at the current step through the ordinary tool cancel
  path; a step already in flight ends as any tool call does, and no
  later step starts.
- **Shape-only outer denials.** A gate decision that can only be made
  at dispatch (a `steered()` denial without a caller) is checked when
  the outer call dispatches after the script completes; the outer call
  is then denied and the model reads the denial.

## Explicitly not shipped

- No JavaScript, no WASM guest, no embedded interpreter, no new runtime
  or crate.
- No `repeat`/`if`/expressions and no parallel or background steps.
- No durable resume of a script paused on an approval prompt.
- No nested script calls, no script-defined tools, no script variables
  persisted across model turns.
- No new CLI command.

## Regression coverage (shipped with the implementation)

- `crates/cli/src/code_mode.rs`: request parsing and bounds, grammar
  parsing (two-step binding, comments, constants), reference matching
  and path resolution, JSON encoding, result shapes and bounds.
- `crates/cli/src/session.rs`: a script calling two tools sequentially
  with a value passed between them (both steps are gated and journaled
  as their own calls); an approval inside a script parks and resumes
  after the answer; a denied step stops and is reported; a syntax error
  is a tool result; too many steps and an oversized script refuse;
  an unknown tool refuses through the gate; the opt-in off path does
  not advertise the tool.
- `crates/cli/src/authority.rs`: `tool/code` is absent from the default
  catalog and present when the built-in is enabled.
- `crates/config` tests: `tools.builtins = code` validates.
