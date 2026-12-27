# Behavioral evals (v0)

Status: implemented contract. Sibling layer to the recorded-fixture regression
evals (`docs/design/evals-v0.md`): that layer replays a recorded provider
script through the real `AgentLoop` and pins the normalized event sequence;
this layer talks to a **real `wisp serve` session server over its loopback HTTP
API** and checks what a session did. Both layers stay offline and deterministic.
Neither is a quality score.

```
wisp eval run      <fixtures-dir>                 # fixture layer (unchanged, docs/design/evals-v0.md)
wisp eval behavior <cases-dir> --url <url> [--token <token>] [--repeat <n>]
                                 [--max-concurrency <n>] [--json] [--junit <path>]
```

Exit codes: `0` every attempt passed; `1` the run completed and at least one
assertion failed; `2` usage, case-load, connection, HTTP, or stream error (the
run did not complete). A failing assertion is signal, never retried away.

## Where cases live

Behavioral cases are markdown files under a project's `.wisp-chat/evals/`
directory, following the same `---` frontmatter conventions as
`.wisp-chat/schedules/*.md` and `.wisp-chat/hooks/*.md`. `wisp eval behavior`
takes the cases directory explicitly (for the project layout,
`.wisp-chat/evals`).

Discovery rules:

1. Every regular file in `<cases-dir>` whose name ends in `.md` is a case. A
   hidden file (leading `.`), a directory, and any other extension are not
   discovered.
2. A discovered file that fails to parse or fails a field bound is a **load
   error**: the whole run refuses with exit `2` and names the file and reason.
   A broken case is never skipped and never a silent pass.
3. Two files declaring the same `name` are a load error naming both paths.
4. An empty cases directory (no `.md` files) is a load error (exit `2`), never
   a vacuous green run. The fixture layer's lesson holds here too: an absent
   suite is not a healthy suite.
5. At most 256 cases per run; more is refused (exit `2`).

## Case format

```markdown
---
name: demo-echo
send: "hello behavioral evals"
description: "The demo runtime echoes the prompt without a model call."
---

# The body carries setup and assertions; this comment is ignored.

check assistant_contains: "demo: echo: hello behavioral evals (no model called)"
check outcome: completed
check turns: 1
```

### Frontmatter

| field | required | rule |
| --- | --- | --- |
| `name` | yes | 1..=64 bytes of `[A-Za-z0-9._-]`, unique in the run |
| `send` | yes | the message sent to the session for the checked turn; trimmed, non-empty, at most 8192 bytes, no NUL byte, and it must not start with `/` or `!` (the session API's own message rule) |
| `description` | no | one line, bounded at 200 bytes, for the operator |
| frontmatter | | any other field is refused |

Values follow the repo's frontmatter quote rules: a double-quoted value is a
JSON string literal (so `\n`, `\"`, `\\` decode as JSON); a single-quoted value
is literal with `''` for a quote; a bare value is the trimmed text.

### Body directives

One directive per line; blank lines and lines whose first non-space character
is `#` are ignored. Any other line that is not one of the three directives
below is a load error, so a typo in a check name cannot become a silent pass.

| directive | count | rule |
| --- | --- | --- |
| `history: <text>` | zero or more, at most 16 | a prior user message replayed before `send` (same text rule as `send`) |
| `stub <tool>: <text>` | zero or more, at most 32 | declares a stub tool return; `<tool>` is `[A-Za-z0-9._/-]`, 1..=128 bytes, no duplicate tool in one case; `<text>` is the verbatim output bytes (at most 16384 bytes each, at most 32768 bytes total per case) |
| `check <kind>: <value>` | one or more, at most 32 | one assertion from the closed vocabulary below; a case with zero checks is refused |

Directive values use the same quote rule as frontmatter values: a
double-quoted value is a JSON string literal (preserving exact whitespace and
`\n` escapes), and a bare value is the trimmed text up to end of line. For
`stub` and `check`, the first `:` ends the name or kind (neither contains `:`,
so values may contain colons freely).

### Checks (closed vocabulary)

The runner evaluates every check against the **checked segment**: the session
stream events with sequence greater than the cursor recorded after history
setup, produced by the case's `send` up to and including the terminal session
phase (`eve/session-phase-v0` `DONE` or `FAILED`) that settles it. History
turns are setup and never enter the checked segment. A turn marker does not
settle a send: one send can journal several (the opening model round, a tool
dispatch, a follow-up round), and the terminal session phase is written after
all of them finish.

Stream facts are the NDJSON lines of `GET /eve/v1/session/:id/stream`
(`docs/design/session-http-api-v0.md`); lines without
`schema == "eve/session-events-v0"` (control lines) are ignored.

| kind | value | passes when |
| --- | --- | --- |
| `assistant_contains` | text | the assistant text in the checked segment contains the value |
| `assistant_equals` | text | the assistant text in the checked segment equals the value exactly |
| `tool_called` | tool name | at least one `call-admitted` event in the checked segment names the tool (`tool=<name>` on the payload's first line) |
| `tool_output_contains` | text | at least one tool-output `message` event (event `kind == "message"` with a non-null `call`) in the checked segment contains the value |
| `outcome` | `completed`, `failed`, `cancelled`, `output-bound`, or `quota-halted` | the last turn marker (`eve/loop-turn-v0`) in the checked segment carries that `outcome=` word; no turn marker fails the check |
| `turns` | non-negative integer | the checked segment contains exactly that many turn markers (`eve/loop-turn-v0`) |

Semantics pinned by that table:

- **Assistant text** is the concatenation, in sequence order, of every
  `message` event with a null `call` in the checked segment, with no separator
  and no normalization. A provider chunk boundary is not part of the text;
  whitespace is.
- **Tool output** is a `message` event carrying the call id; the tool's
  admitted name is read from the `call-admitted` event (`tool=<name>` on the
  first payload line). Stub returns appear here exactly as real tool returns
  do.
- **`turns` counts loop turn markers**, the same unit as the fixture layer's
  `Counts.turns`: one marker per committed loop run. A demo echo send journals
  one marker. A send whose model calls a tool journals additional markers for
  the tool dispatch and the follow-up round, so `turns` is a structural
  journal count, not a count of user messages; a case asserting a tool-using
  send should pin the tool and text checks rather than assume a user-turn
  count.
- **`outcome` is the last turn marker's outcome word**, not a session phase
  word. A failed provider stream journals a `failed` marker; a cancellation
  journals `cancelled`; output-cap closure journals `output-bound`; a quota
  halt writes a `quota-halted` marker. The session's `eve/session-phase-v0`
  record (`DONE` / `FAILED`) is a separate fact and is not asserted in v0.
- **No check sees text quality.** There is no judge, no model scoring, and no
  semantic matching: only exact/substring bytes and durable stream facts.

## Fixed-history cases

A case that needs prior conversation state declares `history:` lines. The
runner creates one fresh session for the attempt, sends each history entry in
order as its own turn, and waits for that turn's marker before sending the
next message. The cursor recorded after the last history turn is the start of
the checked segment, so:

- history turns are real turns in the session journal (the model sees them,
  the turn numbers advance, the server's provider is the same one the case's
  turn uses), and
- assertions apply only to `send`'s resulting stream, so `turns: 1` still
  holds for a single-turn probe after two history turns.

This is the fixed-history form in v0: the history input is fixed and the
session state is built through the same API the case is testing, with no
separate history-seeding route and no direct journal writes. History is
bounded at 16 entries.

## Tool stubs

A case can make a model's tool call deterministic and side-effect-free by
declaring a stub:

```markdown
---
name: stubbed-read
send: "read the readme"
---

stub fs/read: "STUBBED FILE CONTENT\n"

check tool_called: fs/read
check tool_output_contains: "STUBBED FILE CONTENT"
check outcome: completed
```

Mechanism:

1. After creating the attempt's session and before sending any message, the
   runner installs the case's stubs with `POST /eve/v1/session/:id/stubs`.
2. The server keeps stubs per session in process memory (it owns no second
   durable record). When it spawns a turn child (`wisp exec`), it passes that
   session's stubs to the child in the `WISP_SESSION_STUBS` environment
   variable; controls (`compact` / `clear`) receive none.
3. The child's tool executor checks the stub table before any dispatch arm.
   An admitted call naming a stubbed tool returns the declared output bytes
   verbatim: the real tool (loadout plugin, MCP server, shell, edit) is never
   invoked, and the returned bytes are stashed as the call's output just like
   a real result.
4. The loop journals the call normally: `call-admitted`, the tool-output
   `message` with the stub bytes, and `call-settled`. The stream therefore
   shows a stubbed tool return as an ordinary successful tool result; there is
   no separate stub marker event in v0.
5. A stub applies to every call naming that tool during that session (all
   rounds and turns); stubs are matched by tool name only, never by arguments.
   Installing replaces the session's stub set wholesale; an empty list clears
   it.

Rules and bounds:

- A stub shadows only a tool the session's catalog already advertises. The
  loop's approval gate runs before the executor, so a model call naming an
  uncataloged or denied tool still journals nothing and fails the
  `tool_called` check for that name.
- Approval and hook admission are unchanged: a stubbed call still passes the
  session's policy gate and pre-tool hooks before reaching the executor.
- Stubs can be installed only on an active, idle session: an unknown session
  is `404 session_not_found`, a retired session is `409 session_not_active`,
  and a session with a running or queued turn is `409 session_busy`.
- `POST` body: `{"stubs":[{"tool":"<name>","output":"<string>"}]}`. Unknown
  top-level fields (accepted: `stubs`) and unknown stub fields (accepted:
  `tool`, `output`) are refused `400 invalid_request`; `stubs` is required and
  must be an array; at most 32 stubs, each output at most 16384 bytes, total
  outputs at most 32768 bytes, duplicate tool names refused.
- `GET /eve/v1/session/:id/stubs` returns the installed stubs in the same
  shape; `failures` stays an empty array because v0 ships no stub-failure
  rules.
- `WISP_SESSION_STUBS` is a launch seam like `WISP_SESSION_ID`, not a durable
  contract: it carries a JSON array of `{"tool","output"}` objects from server
  to turn child. A malformed value fails the session open rather than silently
  running the real tool.

## The runner

`wisp eval behavior` drives a real loopback `wisp serve` process over
`127.0.0.1` using only the v0 session routes and the NDJSON stream:

- `--url <url>` is required. The accepted form is
  `http://127.0.0.1:<port>` (optionally with a trailing `/` and a `#<token>`
  fragment, as in the startup line `Wisp serve listening at
  http://127.0.0.1:<port>/#<token>`). A non-loopback host, `https`, a path
  other than `/`, or a port of `0` is refused with exit `2`: v0 is a loopback
  runner and does not speak TLS.
- `--token <token>` supplies the bearer token when the URL carries no
  fragment. If neither supplies a non-empty token, the run refuses (exit `2`).
  If both are present, `--token` wins.
- Preflight: `GET /eve/v1/health` must answer `200` with `"ok":true`, then
  `GET /eve/v1/info` with the bearer token must answer `200` with
  `"agent":"wisp"` and `infoVersion` 1. A refused connection, non-wisp
  server, or bad token is exit `2` before any case runs.
- Per attempt: `POST /eve/v1/session` with `{}` creates a fresh session
  (sibling-session project roots only; a direct-journal project root answers
  `409 session_create_unsupported`, which is exit `2`); install stubs if any;
  replay history; send `send`; poll the bounded stream
  `GET /eve/v1/session/:id/stream?after=<cursor>&follow=false` until the
  send's terminal session phase (`DONE` or `FAILED`) settles it, bounded at 60
  seconds per turn. A timeout, unexpected HTTP error, or malformed stream line
  is a connection/stream error (exit `2`), never an assertion verdict.
- The runner never retires or deletes sessions; the journal stays the record
  (the server's `end` is not called).
- `--repeat <n>` (1..=100, default 1) runs every case `n` times, each attempt
  in a fresh session. A case passes only if every attempt passes; there are
  `cases × repeat` attempts and the total is capped at 512 (exit `2` beyond
  that).
- `--max-concurrency <n>` (1..=16, default 4) bounds how many attempts are in
  flight. Results are reported in discovery order and attempt order regardless
  of completion order. Each attempt uses its own session and its own
  connections.
- Attempt labels are `name` when repeat is 1 and `name#<attempt>` (1-based)
  when repeat is greater than 1.
- `--json` prints one JSON object to stdout:

```json
{
  "ok": true,
  "summary": {"cases": 1, "attempts": 1, "passed": 1, "failed": 0},
  "results": [
    {
      "name": "demo-echo",
      "passed": true,
      "attempts": [
        {
          "attempt": 1,
          "session": "chat",
          "passed": true,
          "checks": [
            {"kind": "assistant_contains", "expected": "demo: echo:", "passed": true}
          ]
        }
      ]
    }
  ]
}
```

  `expected` is the check's value as a string (the integer for `turns`).
  A failed check also carries `"observed"`: the bounded observed value
  (assistant text, tool outputs, last outcome word, turn count, or
  `"no turn marker"`), at most 512 bytes with a `\n…[truncated]` suffix when
  longer. `ok` is true only when `failed == 0`.
- `--junit <path>` writes JUnit XML when the run completes (pass or assertion
  failure; not on exit `2`):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="wisp-eval" tests="1" failures="0" errors="0">
  <testsuite name="wisp-behavioral-evals" tests="1" failures="0" errors="0">
    <testcase classname="wisp.eval" name="demo-echo"/>
  </testsuite>
</testsuites>
```

  Each attempt is one `<testcase>` named by its attempt label; `tests` is the
  attempt count. A failed attempt carries one `<failure message="...">` whose
  message names the first failed check and whose body lists every failed check
  as `<kind> expected=<json string> observed=<json string>`. `errors` is
  always `0` in a written report because a run with an infrastructure error
  exits `2` and writes no report. XML attributes and text escape `&`, `<`,
  `>`, and (attributes) `"`.
- Text output (without `--json`): `PASS <label>` or `FAIL <label>` followed by
  indented failed-check lines, then one summary line
  `eval behavior: <passed> passed, <failed> failed (<cases> cases, <attempts> attempts)`.
- `--help` prints the usage line and exits `0`. Unknown flags, missing values,
  out-of-range numbers, extra positional arguments, and a missing cases
  directory exit `2`.

## Honest bounds and what is NOT shipped in v0

Behavioral evals are a **loopback, judge-free smoke layer**. They run against a
server the operator started (`wisp serve --demo`, or `wisp serve` configured
with a loopback mock provider); the runner itself makes no provider call, holds
no API key, and refuses non-loopback URLs. The server's turns still run as the
local OS user's subprocesses with that user's ambient authority — this layer
adds no sandbox, no containment, and no hosted-runner claim.

Explicitly not shipped in v0:

- **No LLM-as-judge** (`t.judge`-style scoring) and no text-quality grading.
- **No external reporters** (Braintrust and friends); output is text, JSON,
  and JUnit only.
- **No datasets, matrix expansion, or case id filtering**: one `send` per
  case, fixed `history` setup, and every discovered case runs.
- **No live model calls** in the behavioral runner or its gates. A live
  provider smoke stays a separate opt-in workflow; a behavioral case against a
  live server is unsupported by the offline runner contract.
- **No `setup` / `teardown` hooks** shared across cases, no `mockModel`
  scripted-model layer (the server's `--demo` runtime or an operator-supplied
  loopback mock provider is the deterministic seam), and no `--strict` mode.
- **No stub failure injection, no argument matching, and no stub `failures`
  rules** (`failures` is always an empty array).
- **No history seeding route**: fixed history is replayed through real turns,
  not written directly into a journal.
- **No flake retries** and no automatic re-run: repeat exists to measure
  repeatability, not to hide non-determinism.

## Proves it shipped

- `crates/cli/src/eval_cli.rs` implements the case loader, the closed check
  vocabulary, the loopback HTTP client, the bounded worker pool, and the
  text / JSON / JUnit renderers; module tests pin the parser and renderers.
- `crates/cli/src/serve.rs` gains the per-session stub store, the `POST`
  `/eve/v1/session/:id/stubs` route (the `GET` route now reports installed
  stubs instead of a hard-coded empty list), and the `WISP_SESSION_STUBS`
  launch seam on turn children; `session.rs` parses the seam and the
  executor returns stubbed outputs before any dispatch arm.
  `crates/cli/tests/serve.rs` pins the route contract.
- `crates/eval/cases/demo-echo.md` is the committed example case and
  `crates/cli/tests/eval_behavioral.rs` drives it (and failing, usage,
  connection, fixed-history, repeat, JSON/JUnit, and stubbed-tool cases)
  against a real loopback `wisp serve` with a loopback mock provider for the
  tool-stub path.
- `crates/cli/src/argv_spec.rs` lists the `behavior` verb and its flags for
  completion; `usage` and `docs/design/session-http-api-v0.md` describe the
  surface; README and `docs/roadmap.md` state the two-layer eval story and
  its offline bounds.
