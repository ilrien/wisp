# Host RPC coverage (C9)

Pi's operator surface for driving a live session is a 33-command
JSON-lines RPC over the session's stdin
(`docs/rpc-commands.md` in `@earendil-works/pi-coding-agent`
1.4.0, the pinned baseline). Wisp's answer is not a protocol: it is
files in the session root — offline, local, readable with `cat`,
with no wire format to keep in step with anything. The four file
channels are:

- `wisp events` — read the journal as NDJSON (`--after` cursors,
  `--follow` tails).
- `wisp steer` — write a prompt into the session's inbox.
- `wisp cmd` — write a command into the session's command inbox,
  dispatched through the same handler a typed line goes through.
- `wisp usage` / `wisp state` / `wisp list` / `wisp models` — read
  settled facts without joining the session.

This doc enumerates all 33 RPC commands against those channels.
Each row is covered, partial, or declined-with-cause. A declined
row is a decision, not a gap: the cause names the file shape that
replaces it, the contract that forbids it, or the architecture
that has no room for it.

## Coverage

| # | RPC command | Verdict | Wisp shape |
|---|-------------|---------|-----------|
| 1 | `prompt` | partial | `wisp steer` feeds the live session's next model request (mid-turn) or next turn (idle-taken). Starting a run in an idle session from outside has no equivalent: nothing wakes a blocked line reader. New headless runs are `wisp exec`. Steer carries text only — no image parts in the inbox schema. |
| 2 | `steer` | covered | `wisp steer` (`docs/design/steer-inbox-v0.md`). |
| 3 | `follow_up` | partial | One inbox, one delivery semantic (next model request). No after-finish-only queue; a supervisor that needs deferral polls `wisp events` for idle first. |
| 4 | `abort` | declined | No turn-abort command. The supervisor owns the process it spawned: SIGINT/SIGTERM to the `wisp` process is the abort. (`/cancel` is fanout-only.) |
| 5 | `clear_queue` | declined | The steer inbox is append-only by contract; a clear verb would break it, and messages already taken into `steer.queued` live in memory no file command can reach. |
| 6 | `new_session` | covered | `wisp cmd /new`, or `wisp chat <new-root>` for a headless fresh session. |
| 7 | `get_state` | covered | `wisp state` (this doc, below). |
| 8 | `get_messages` | covered | `wisp events` — the transcript projection, payloads base64. |
| 9 | `set_model` | covered | `wisp cmd "/model <provider> <id>"`. |
| 10 | `cycle_model` | declined | No headless cycle; the picker is interactive. A supervisor sets explicitly — deterministic beats cycling for machines. |
| 11 | `get_available_models` | covered | `wisp models [provider]`. |
| 12 | `set_thinking_level` | covered | `wisp cmd "/thinking <level>"`. |
| 13 | `cycle_thinking_level` | covered | `wisp cmd /thinking` — bare cycles. |
| 14 | `get_available_thinking_levels` | declined | Fixed vocabulary (`off`/`minimal`/`low`/`medium`/`high`/`xhigh`/`max`); support is the static family table. No verb needed: set and read the refusal. |
| 15 | `set_steering_mode` | declined | One delivery semantic, no modes to set. |
| 16 | `set_follow_up_mode` | declined | One delivery semantic, no modes to set. |
| 17 | `compact` | covered | `wisp cmd /compact`. No `customInstructions`: Wisp's summary prompt is fixed. |
| 18 | `set_auto_compaction` | declined | Compaction when turns stop fitting is automatic and unconditional — there is no knob because there is no second behavior. |
| 19 | `set_auto_retry` | declined | Fixed `MAX_ATTEMPTS = 3` on retryable errors, no toggle. |
| 20 | `abort_retry` | declined | No retry handle outside the turn; subsumed by the `abort` decision (process signal). |
| 21 | `bash` | partial | No shell proxy: the supervisor runs its own shell (Wisp is local-first; proxying `sh` through the agent adds nothing) and feeds output back with `wisp steer`. Model-mediated shell is `wisp exec` with a turn that calls it. |
| 22 | `abort_bash` | declined | Subsumed: the supervisor owns the process it spawned. |
| 23 | `get_session_stats` | covered | `wisp usage` (turns, tokens, cache split, cost, latency) plus `wisp state` for the context fill. |
| 24 | `export_html` | declined | C7 chose Markdown (`wisp cmd "/export file.md"`). No HTML renderer ships. |
| 25 | `switch_session` | declined | Sessions are directories owned by their processes; switching is opening another root (`wisp chat`, `wisp resume`). No in-process switch exists to expose. |
| 26 | `fork` | covered | `wisp cmd "/fork <turn>"`. |
| 27 | `clone` | covered | `wisp cmd "/clone <path>"` — session-surface with a wired handler, dispatched exactly as a typed line. |
| 28 | `get_fork_messages` | partial | Fork points are the journal's user turns; `wisp events` plus a `jq` filter over the `USER_NOTE_SCHEMA` payload prefix finds them. Clunky, real, documented here instead of papered with a verb. |
| 29 | `get_entries` | covered | `wisp events --after <sequence>` — append order plus a durable cursor. Note: the projection carries no parent ids or branch field, so entry linkage is sequence order only. |
| 30 | `get_tree` | partial | `/tree` is session-only (`wisp cmd` runs it, but receipts carry the outcome, not the output). Parent linkage is absent from the events projection, so no headless tree composes today. Branch work (C10) owns any follow-up. |
| 31 | `get_last_assistant_text` | partial | `wisp events` plus `jq` over the last `message` payload. File-equivalent, client-side. |
| 32 | `set_session_name` | covered | `wisp cmd "/name <name>"`. |
| 33 | `get_commands` | partial | Three surfaces, no merged namespace: `wisp skills` (shell), `wisp plugin list`, and the registry's `wisp help`. A supervisor reads all three. |

Score: 14 covered, 9 partial, 10 declined.

## `wisp state`

`get_state` had no file answer: the live pair, the spend, and the
context fill lived in three places, and the thinking level lives in
session memory only. `wisp state [session-root]` reads the settled
facts without joining the session:

- `session:` the live session id in the root.
- `live:` the recalled `provider/model` pair, or `none`.
- `billed turns:`, `prompt tokens:`, `cache read/write tokens:`,
  `completion tokens:`, `total tokens:`, `estimated cost:` — the
  usage ledger, same sums as `wisp usage`.
- `context:` the last turn's fill against the live model's window
  (`72.4% of 200000 window`), printed only when the window is
  known; an unknown window is a missing fact, not a guess.

What it does not report, on purpose: the thinking level (session
memory, unjournaled), and whether the session is streaming (no
file answers that — a lock says open, not working). A supervisor
that needs liveness watches `wisp events --follow`.
