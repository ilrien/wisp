# Wisp external CLI adapter design v0

Status: design contract only. Controlling external coding CLIs (Pi, Codex CLI,
Claude Code, OpenCode, Agy) is excluded from local `wisp web` v0
(`docs/design/web-companion-v0.md`) and requires all contracts below before any
adapter ships.

## Core rule

**External CLI adapters are strictly opt-in and can never silently gain
authority.**

Wisp's native runtime (`ChatSession`, `AgentLoop`, ABI-v0 plugins) records every
prompt, tool call, approval, spend figure, and edit recovery receipt in its
durable journal. External agent CLIs have their own tool loops, permission
models, config files, and terminal UIs. Wrapping one inside `wisp web` without an
explicit adapter boundary would turn an interactive child process into an
unbounded privilege-escalation and terminal-injection path.

## 1. Explicit opt-in and registration

- **No silent discovery:** `wisp web` never probes `$PATH` to expose external
  CLIs automatically, and never falls back to another agent CLI when a native
  provider is unconfigured.
- **Declared adapter manifest:** each adapter must be explicitly registered by
  the operator with its exact executable path, supported version range, declared
  capabilities, and non-Wisp authority warnings.
- **Clear UI separation:** sessions backed by an external CLI adapter are
  visibly labeled with the adapter name (e.g. `Adapter · codex`) and never
  masquerade as native Wisp `ChatSession` journals with `/recover` or spend
  admission guarantees.

## 2. PTY ownership and lifecycle

- **Dedicated PTY pair:** the host allocates one isolated PTY (`openpty` /
  process group) owned by a bounded supervisor task — never sharing `wisp web`'s
  controlling terminal.
- **Bounded capture:** raw PTY output is drained into bounded ring buffers
  (never unbounded memory growth), with explicit resize (`TIOCSWINSZ`)
  handling and idle/wall-clock limits.
- **Clean teardown:** closing a session or stopping the server reaps the adapter
  process group so orphaned background agent processes cannot outlive the run.

## 3. Output normalization and DOM safety

- **No raw terminal escape pass-through:** ANSI cursor control, OSC sequences,
  and raw terminal frames are stripped or parsed server-side into structured,
  plain-text transcript chunks.
- **Projection over `eve/session-events-v0`:** normalized adapter output,
  prompts sent to the PTY, exit statuses, and explicit adapter warnings are
  recorded as typed, bounded events rather than arbitrary HTML or raw ANSI blobs.
- **Honest fidelity:** when an external CLI renders a full-screen TUI or
  unparseable progress animation, the normalizer emits plain bounded snapshots
  or status updates instead of claiming structured tool-call parity.

## 4. Cancellation

- **Process-group interrupt:** clicking Stop sends `SIGINT` to the adapter's
  process group, waits a bounded grace period, and escalates to `SIGTERM` /
  `SIGKILL` if the child does not exit.
- **Durable cancellation record:** cancellation records an explicit interrupted
  status with unknown side-effects warning, matching Wisp's native shell
  cancellation honesty (`docs/design/plain-cli-v0.md`).

## 5. Authority boundaries and capability warnings

Before launching an external CLI adapter — and persistently in the session
header — the browser MUST display a clear capability warning stating which Wisp
guarantees do **not** apply:

- **Tool policy & deny-list:** Wisp's `/policy ask`, `policy.deny_tools`, and
  `--sandbox read-only|workspace` do NOT govern tools executed internally by
  Pi, Codex CLI, Claude Code, OpenCode, or Agy unless that CLI natively enforces
  its own equivalent and the adapter configures it explicitly.
- **No implicit credential sharing:** Wisp does not export its own `credentials.env`
  entries into an external CLI's environment unless explicitly configured by the
  operator for that adapter.
- **No selective `/recover` or spend caps:** edits performed inside an
  external CLI bypass Wisp's `fs/edit` recovery receipts and `--max-budget-usd`
  admission accounting.
- **Approval separation:** if an external CLI prompts on its PTY for permission,
  that prompt is surfaced only as an explicit adapter PTY interaction — never
  confused with Wisp's native `eve/run-fact-v0` approval gate.
