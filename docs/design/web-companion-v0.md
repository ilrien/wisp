# Wisp web companion v0

Status: active product direction. This document supersedes the product
direction in `docs/design/web-retirement.md` and `docs/design/web-depth-v0.md`.
Those files remain historical records of the removed workbench and are not
implementation requirements.

## Product decision

Wisp has two first-class human surfaces. The CLI remains dependable for pipes,
scripts, SSH and terminal operators. `wisp web` opens a local browser companion
for a visual workspace with several projects and sessions in one place.

The browser is a projection over the same session journal and frontend view
model used by the CLI. It does not create a second transcript, event format or
agent runtime. The first release is local-only and loopback-bound. Hosted mode
is a later product with separate authentication, authority, secret handling,
reconnect, tenancy and plugin-trust contracts.

New profiles open a one-time tool-mode wizard before the first live chat. The
power-user YOLO mode is selected initially for fast local work. Ask and Deny
remain explicit choices, and the wizard states that these modes control
approval only. They do not sandbox subprocesses or reduce the account
authority available to an approved tool. The choice is stored with the
profile, while existing sessions retain their own policy.

## v0 workspace

`wisp web [workspace-root]` serves a browser shell and discovers projects below
the selected root. A project is a named directory containing Wisp session
storage. A session card shows its project, title, model and journal high-water.
Projects backed by sibling `.wisp-chat*` roots can create another session from
the browser. A direct journal root remains a single-session project, so the
browser disables that action instead of implying that it can split the journal.

The browser layout has four stable regions. A project rail switches projects
without losing the current session. A session list shows running, waiting,
completed and failed states. A transcript separates assistant text, prompts,
tool calls, results, diffs and approvals. A composer submits a prompt to the
selected session and shows its request state while durable events catch up.

When the transcript overflows, the right edge shows one marker per prompt.
Click a marker or use the arrow keys and Enter to jump to a prompt. Latest
resumes following the run. Teal marks ordinary turns, blue indicates work in
progress, amber flags pending approval or partial output, and red signals
failure. Each marker also names its state and previews the prompt.

The composer keeps the plus menu, model picker and send or stop button
visible. The plus menu offers text attachments and a shortcut to Settings.
The full-page Settings view groups profiles, tools and approvals, project
context, extensions and activity. The transcript scrollbar stays teal across
run states. Status colors belong to the numbered prompt markers.

New profiles default to the Prism emblem. The built-in Reviewer uses Quiet.
The New chat artwork picker preserves each profile’s choice of Prism, Dusk,
Sunset, Eclipse, Orbit or Quiet across restarts. Artwork stays outside the session protocol.

## Transport and truth

The browser uses a local HTTP server. Wisp prints a private loopback URL with a
per-process token in its fragment. API requests require that token, reject
unexpected Host values, refuse transfer-encoding requests, and enforce short
read/write deadlines. Read routes expose project and session summaries, replay
bounded history, and follow the event stream. Reconnect sends
the last sequence and receives only missing events. A torn journal tail returns
a visible recovery state and never a guessed prefix.

The wire event is `eve/session-events-v0` from `frontend::events_json`.
The journal remains authoritative. The server only serializes the existing
projection and does not write browser-specific records.

The first write capability is prompt submission for the selected `chat`
session. `POST /api/v0/prompt?project=<id>&key=<folder>&session=chat` accepts a bounded
plain-text prompt and starts the same `wisp exec` runtime that the CLI uses.
The response acknowledges submission. The event route supplies durable text and
tool evidence. The run route adds process-local outcome, safe error category
and event range from `eve/final-result-v0`. The pipe reader keeps at most
2 MiB plus one overflow byte and drains the rest. Missing or invalid results
fail closed. Raw errors and replies stay out of run receipts. A browser
reload can recover these receipts while the companion is still running.
Restarting the server leaves only the durable journal.

Settings shows the project, trust and active tool policy. Activity shows
failed run details and can restore the last prompt into an empty draft. Approval cards
show the working directory. During a run, changing to Ask or Deny interrupts
the owned child. The current policy remains visible until that child exits
and the server saves the next policy. Stopping cannot reverse prior effects.
Selecting YOLO at an approval answers the current request and queues YOLO
for the next turn. A pending choice lives in the server process until
settlement. A save error is reported explicitly. A one-time answer leaves
the session policy unchanged.

Polling validates the selected project and journal independently of sibling
sessions. A complete replay without recovery notices can populate a bounded
cache of file metadata for the last cursor. A changed segment, different
cursor or unstable scan requires replay. Workspace discovery still enumerates
all projects and sessions.

The browser uses `FrontendKind::Rpc` at v0. The kind is a transport contract,
not a renderer name, so adding a `Web` tag would create needless compatibility
work. A browser-specific grant must be a versioned capability with conformance
coverage.

## Extensions

Extensions contribute typed panels and actions through the existing frontend
contribution metadata. A contribution declares a stable id, title, required
capability and bounded payload. The browser renders a panel only after the
host grants that capability. Unknown contributions remain visible as labelled
unavailable items instead of being executed or silently discarded.

The first extension panels are tool activity, diffs and approvals. Arbitrary
custom HTML, JavaScript injection and remote extension downloads are outside
v0.

## CLI parity and future adapters

Every browser operation has a CLI equivalent or a durable journal fact. The
CLI is never a fallback that loses information. `wisp events`, `wisp replay`,
`wisp steer` and `wisp fleet status` remain useful when the browser is closed.

Controlling another agent CLI such as Pi, Codex, OpenCode or Agy is a later
adapter feature. It would require a process/PTY reader, output normalization,
capability warnings and an authority boundary. It is excluded from the web
foundation so an external process cannot become an accidental privilege
escalation path.

## Delivery slices

1. Static local shell with project rail, session list, responsive full-width transcript, composer and an honest empty state. **Shipped in the local companion.**
2. Read-only project/session discovery and bounded replay. **Shipped in the local companion.**
3. Live follow with sequence-based reconnect and torn-tail reporting. **Shipped as bounded polling with cursor resumption.**
4. Prompt submission with an explicit local write route. **Shipped for the `chat` session.**
5. Approval, diff and tool panels from the shared projection. **Shipped in the local companion (including browser-owned approval prompts via `ui.outbox`/`ui.inbox`).**
6. Extension contribution panels with deterministic fixture coverage. **Shipped in the local companion.**

Hosted mode and external CLI adapters remain design-only contracts in
[`web-hosted-boundary-v0.md`](web-hosted-boundary-v0.md) and
[`web-external-cli-adapters-v0.md`](web-external-cli-adapters-v0.md). Each
shipped slice keeps the line CLI and fullscreen terminal surface unchanged and
passes the normal offline gates. No cloud listener, registry, remote plugin
distribution or external CLI adapter ships in local `wisp web`.
