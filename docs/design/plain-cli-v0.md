# Line CLI prompt/result contract

**Run `wisp tui` in a terminal** for the fullscreen interface. A bare `wisp`
on a terminal starts the local browser companion. `wisp chat [session-root]` opens the line prompt
loop explicitly. Pipes, scripts, redirects, `wisp exec`, and `wisp events`
use the line contracts below. [Fullscreen design](tui-return-v0.md)

The supported full-auto and non-terminal surfaces are line-oriented.
`wisp chat` and a bare `wisp` without a terminal run a prompt loop; `wisp exec`
runs one pipe-safe prompt and exits. The fullscreen renderer's source,
tests, captures, and design artifacts remain recorded under
`archive/tui/retirement-20261029/` with the pre-cut revision in
`PROVENANCE.md`; the surface is restored from that tree per
`tui-return-v0.md`, and the archive stays as historical reference.

## Supported interaction

- `wisp chat [session-root]` and a bare `wisp` without a terminal share the
  same session loop. Each ordinary input line submits one prompt; slash
  commands remain session commands; EOF and `/quit` leave cleanly.
  Intermediate model fragments update session state but are not printed.
  The answer and settled tool results print once, with actionable errors
  on refusal or failure. No alternate screen or fullscreen repaint path is
  active on this surface; a bare `wisp` on a terminal starts the browser
  companion, while `wisp tui` is the explicit fullscreen surface.
- An ordinary prompt on this loop needs a provider: with none selected the
  line refuses visibly (`no model selected. Use /model to choose or /login
  to connect`) and leaves the session usable. Local slash and shell
  commands keep working without one, and `wisp exec --demo` stays the
  labeled local echo for scripts that relied on the old unlabeled
  fallback.
- When stdin and stderr are terminals, the prompt has a byte-wise editor
  with Tab completion, bounded history, and the word-wise motions and
  kills an operator's fingers reach for: `Alt-B`/`Alt-F` and
  `Ctrl-Left`/`Ctrl-Right` move by word, `Ctrl-W` and `Alt-Backspace`
  kill the word before the caret, and `Alt-D` kills the word after it.
  Kills feed a kill ring (`Ctrl-Y` yanks, `Alt-Y` cycles after a yank),
  `Ctrl--` undoes the last edit, and `Ctrl-J`/`Alt-Enter` insert
  newlines for multiline drafts that `Enter` submits whole (arrows
  move by row inside one; history recalls multiline drafts with
  newlines escaped). Pastes arrive bracketed and insert as one undo
  unit. Every chord is a named `line.*` action (23 of them) remappable
  through `keybindings.json` beside the config file — one key, a list
  of keys, or `[]` to unbind — with unknown actions, bad keys,
  fixed-key claims (Enter, Ctrl-C, Ctrl-D stay structural), and
  conflicts refusing the file loudly; `/reload` re-reads it and
  `/hotkeys` prints the resolved map. The fullscreen surface reads
  the same file for its own 27 `tui.*` actions — openers, scroll,
  recall, completion, history, caret and word motion, kills, yank,
  undo, attach — with the same conventions, plus Esc among the structural
  keys; conflicts refuse per surface, since one process runs one
  surface, and `/hotkeys` prints both resolved maps. Terminal mode
  is entered only while a line is read and is restored before
  execution. Pipes and scripts
  use plain line discipline and emit no terminal styling. If approval is
  pending, the next input line is consumed as its `y`/`n` answer—not as a
  second prompt—and EOF refuses. On a terminal, settled output may use the
  selected theme; the prompt editor does not turn the session into a
  fullscreen application.
- Typing a `/` prefix paints a titled menu of matching commands under the
  prompt. The menu is a chooser, not decoration: `↑`/`↓` move its pick,
  and Enter on a bare command word takes the picked name instead of
  submitting the fragment. A line with arguments is submitted as typed,
  because there the pick completes only the first word.
- An argument that names a finite set opens the same menu, titled with
  what it lists: `/policy ` shows `policies`, `/trust ` shows `trust`,
  `/goal ` shows `goal verbs`, `/resume ` shows `sessions`, `/fork `
  shows `turns`, and `/login ` shows `providers`. `/model ` shows
  `models`, and `/model <provider> ` shows that provider's catalog. Tab
  still completes every argument; only a source with a list of choices
  takes the screen. A path stays on Tab alone: a prompt that happens to
  contain a path-shaped word is an ordinary prompt, not a chooser.
- The menu's footer says one line about the row the marker is on: the
  command's summary and the argument hint it takes, or a provider's
  login state. So `/login min` says whether `minimax` is already logged
  in instead of leaving the operator to try it.
- `/login` completes the provider names, so the operator never has to
  know one exactly: `/login min` offers the providers that match, the
  menu says which are already logged in, and Enter takes the pick and
  opens that provider's masked key prompt. A bare `/login` lists every
  provider the same way.
- Every offered verb is one the session answers. `/styles` lists `show`,
  `reload`, `list` and the theme names; it no longer offers `reset`,
  which had no handler and answered "no theme named reset".
- Typing `@` opens a picker over the project's files, and Enter takes
  the pick as a mention: `@src/ma` offers `@src/main.rs`, and the
  inserted text is a mention, so the resolver inlines the file on
  submit. The `@` is only a mention at the start of a word, exactly as
  the resolver reads it, so the `@` in an email address opens no
  picker.
- The picker offers only names that submit. Everything the resolver
  refuses on submit is absent from the list: secret-shaped basenames
  (`.env`, `id_rsa`, `credentials`, `*.pem`, `*.key`, …), binary files,
  and any path outside the project root — `@/etc/passwd`, `@../x` and
  `@~/x` are never suggested, because the resolver refuses them as
  escapes. A picker that recommends a name the resolver then rejects
  costs the operator the pick, the submit, and their trust in the
  list, so the rules live in one place and the picker asks them.
  Git ignore rules (`.gitignore`, `.git/info/exclude`, and configured
  global excludes) also hide ignored files and directories before
  ranking; a refresh checks up to 256 candidates in one
  `git check-ignore --stdin` process rather than spawning one process
  per file, so a large directory does not turn a keystroke into dozens
  of Git startups.
- Only a regular file is inlined, and both the picker and the resolver
  check for one *positively*, before opening anything. Opening a named
  pipe blocks in the kernel until a writer appears, so a project holding
  a FIFO used to freeze the keystroke that typed `@` — no menu, no
  error, no timeout — and `@pipe` submitted directly hung the turn the
  same way. A FIFO, socket, or device now refuses by name
  (`not a regular file, so it cannot be inlined`) and is never offered.
- File completion ranks exact names and filename prefixes first, then
  matches shorthand within the named directory. An adjacent-letter
  swap is tried when the query returns nothing. The scan reads up to
  8,192 directory entries and returns up to 64 suggestions.
- A directory is a move, not an answer: Enter on `@src/` walks into it
  and leaves the line open, so the next menu is that directory's
  contents. Every other pick is submitted.
- A user-typed `!command` maps to the exact `tool/shell` name, which the
  gate treats like any cataloged tool. `tool/shell` and `bash/run` carry
  no built-in hard denial. The default `Allow` policy runs tools without prompts.
  `/policy ask` requests permission for one call at a time. `policy.deny_tools` can deny either name.
  A nonzero child exit or timeout records a failed call with its bounded
  output. The line interface and text-mode exec print the failed result
  to stderr and exit with status 1. JSON-mode exec sends journal events
  to stdout, with diagnostics on stderr and the same failure exit.
  In fullscreen, Escape stops a running shell call and its process group.
  The journal records cancellation with unknown working-tree effects.
  Subprocess plugins and shell calls run with ambient user
  authority, so run untrusted repositories in a container or VM. The
  posture change is specified in [`safety-yolo-v0.md`](safety-yolo-v0.md).
- `wisp exec [--session-root <path>] [--sandbox LEVEL] [--] <prompt...>`
  runs one pipe-safe turn. Without a separator, all positional words
  belong to the prompt. The legacy `wisp exec ROOT -- PROMPT` syntax is
  accepted. Use the named flag when updating scripts that used a root
  without the separator.
- A prompt with no selected provider returns exit 1 and an actionable
  diagnostic. With `--format json`, the receipt contains a failed phase
  and no assistant message. Add `--demo` to run a local echo explicitly.
  Its text and journal message identify it as a demo. Demo accepts a
  prompt and skips provider discovery, queued control commands, and
  steering. Local slash and shell commands on regular exec still work
  without a model. Exec never reads piped lines as approval answers.
- The legacy argv spelling `wisp tui [session-root]` still resolves for
  existing scripts. It is omitted from help and completion. Without a
  terminal it exits 2 before opening the session root.

## Fullscreen first connection

Run bare `wisp`, open `/login`, and choose a provider. A provider that
requires an API key opens a masked prompt. A keyless provider with no
configured URL opens a server URL field. Use the provider's API base URL,
for example `http://127.0.0.1:8080/v1`. A successful catalog response
opens model selection. Escape returns to the composer with its draft
intact. An unreachable server or invalid URL keeps the field available
for correction. Starting Wisp and opening the provider list work offline.

When a catalog refresh fails, Wisp keeps the last usable list and
reports its age. If a refreshed list omits the selected model, Wisp
asks for a replacement and retains the composer draft. Selecting a
keyed provider after its active connection returns HTTP 401 or 403
opens the masked key prompt again. Reconnecting preserves the stored
endpoint and keeps the current model when it is still in the catalog.

## Working-tree review

`/changes` shows the Git branch and status. `/changes staged` compares
the index to HEAD. `/changes unstaged` compares the working tree to
the index. Add a literal path after the view name to focus the review,
including spaces in the path. These commands show rename, conflict,
and binary markers produced by Git. Git review does not update the
index. The fullscreen panel scrolls with the arrow and page keys,
and Escape closes it. Large output has a truncation marker.
`/diff` still opens session edit previews and compares the transcript
to the journal. `wisp changes [status|staged|unstaged] [path]` prints
the same views outside a session, and `wisp review [path]` prints
unstaged changes. In a session, `/changes` marks paths and files that
have a verified recovery receipt in the current session with
`[agent-edit] <call-id>`, and says whether the recorded lines still
match the current file. Unrecorded edits, shell side effects, and
other tools remain unlabelled.

`wisp review --model [staged|unstaged] [path]` and
`/review --model [staged|unstaged] [path]` send the selected diff to the
active model, defaulting to unstaged changes. The request contains the
review prompt and patch, with tools disabled and no prior conversation.
Wisp rejects truncated diffs and findings that refer to locations outside
the selected hunks. Findings are shown as `path:line: message` and
recorded in the session.

## Repository content search

`/find --files <phrase>` searches the current Git directory for a
case-sensitive literal phrase. Results include the path, line number,
and a short excerpt. Wisp searches current working-tree contents in
tracked files and non-ignored untracked files. It skips binary and
non-UTF-8 files, symlinks, common build directories, and secret-shaped
paths. The command caps results at 200 matching lines and reports
when the file, output, or byte limit cuts a search short. Git's local
and global exclude files apply to untracked files along with
`.gitignore`. Press Escape while a fullscreen search is running to
cancel it. The measured 6,000-file fixture, declared thresholds, and
reproducible quiet-host probe are recorded in
[responsiveness budgets](responsiveness-budget-v0.md).

The default coding session offers the same search to the model as
`tool/search` with a required `query` string and a smaller result byte
limit. Tool policy and cancellation apply to model calls.

## Selective file recovery

`/recover` lists up to 32 recorded edits in the current session.
`/recover preview <call-id>` displays the inverse patch.
`/recover apply <call-id>` sends the replacement through the
first-party `fs/edit` approval policy. Wisp applies it only where the
recorded post-edit lines still have one unambiguous match. Other
lines in the working copy, the Git index, and other files remain
as they were. Overlap opens the recorded preview and blocks the write.
With Ask policy, the approval panel shows the inverse before dispatch.
Escape cancels the proposal. A headless call that needs approval exits
with an error.

Recovery receipts are recorded for verified first-party model edits and
`/edit` changes to in-project UTF-8 text, with up to 4 KiB of before and
after context. `/undo` removes a transcript exchange from the view.
Existing journal entries without a receipt are excluded. Shell side
effects, binary files, whole-file deletions without an anchor, and
other mutating tools are outside this recovery path. `/checkpoint`
and `/restore` operate on the journal and leave working-tree changes
in place.

## Offline startup diagnostics

`wisp doctor` works before opening a session. It checks the user and
project config, credential presence, executable paths for Git and the
coding tools, and live writer locks for the session and goal journals.
`--session-root <path>` selects a root. The default is `.wisp-chat`.
The checks leave the session and its lock owner records untouched.
Tool checks inspect executable paths. Authentication can be checked
separately with `wisp auth check`.

`--format json` returns an `eve/doctor-v0` object with `ok` and
`checks`. Each check contains an ID, a status, a path or null, and
a diagnostic. A blocking check exits 1. Invalid arguments exit 2.
Missing credentials are a note. Use `--require-terminal` if an
unavailable fullscreen session should fail the command.

## Headless spend controls

Spend controls apply to Wisp's provider requests and use the session's
journaled usage across invocations. The flags are mutually exclusive
and accept non-negative dollar amounts with up to six decimal places.

- `--max-budget-usd` admits local activity such as an explicit demo.
  Provider requests are admitted only when strict admission can reserve
  a bounded canonical Anthropic API-key route: the canonical Anthropic
  Messages endpoint and shape, text/tool/thinking requests without
  images, a Wisp API key, a positive fresh tariff snapshot, and the fixed
  4096-token output bound. Admission records the tariff snapshot and
  request ceiling before dispatch and settlement uses that snapshot.
  Other routes, plans, credentials, endpoint overrides, images, and
  unknown or stale tariffs fail before model dispatch. [Paid
  reservations](paid-reservations-v0.md)
- `--stop-after-budget-usd` admits priced routes while recorded estimated
  spend is below the threshold. One request can exceed it. If settled
  spend exceeds the threshold, the run exits with an error and retains
  the billed usage. A request that settles exactly at the threshold
  can finish, and subsequent paid requests refuse.

Capped requests disable transport retries and automatic model
compaction. Explicit compaction, image generation, and fan-out are
refused in capped exec until those paths support admission. With
`--format json`, a rejected prompt still emits the journal's running and
failed phase events. The reason is printed on standard error. A receipt
reads through the last sequence captured under the invocation's writer
lock. Events from a subsequent writer are outside that range.

`--format final-json` emits one `eve/final-result-v0` object. Its
`outcome` is `completed`, `failed`, `partial`, or `cancelled`.
The `demo` boolean identifies explicit demo runs. A completed run
carries `reply`. If the provider reaches its output limit, the typed
result carries the committed reply, reports `partial`, and exits 1.
An interrupted stream reports `cancelled`, exits 1, and discards
uncommitted text. Both outcomes use the existing failed journal phase.
A failed or cancelled run carries `error`. The `provider` and `model`
fields identify the physical route resolved for the turn when known.
The event range uses the previous high-water mark
as its exclusive start and the captured high-water mark as its
inclusive end. When the run appends events, `run_id` joins the session
ID and the first sequence in that range. An early startup failure can
have null session and event fields. Invalid invocation syntax still
exits 2. The additive `result` and `usage` fields preserve every
existing field and are ignored by older readers.

The `usage` object aggregates the run's own event range: `complete`
(false when any usage record was unreported or corrupt), `rounds`,
`reported_rounds`, `incomplete_rounds`, `skipped_corrupt`,
`prompt_tokens`, `completion_tokens`, `total_tokens`,
`cache_read_tokens`, `cache_write_tokens`, `unpriced_rounds`, and
`cost_usd_micro`. A round whose provider stream was interrupted,
refused without usage, or otherwise never reported usage journals an
explicit `reported: false` record with empty counters and no cost;
it is not counted as a zero-billed turn. `cost_usd_micro` is null
whenever the run's usage is incomplete or carries an unpriced round,
and `0` when every round had a known zero cost or the run made no
provider call. The object agrees with `wisp usage`, `/usage`,
`wisp state`, and the report spend facts.

`--output-schema <path>` is accepted with `--format final-json`. The
schema file is read and structurally checked before the session root
is created or a provider is called: unreadable, oversized (over 1
MiB), malformed, or unsupported schemas exit 2 with empty stdout.
The bounded JSON Schema subset supports boolean schemas; `type`,
`enum`, `const`, `required`, `properties`, `additionalProperties`,
`items`, `minItems`, `maxItems`, `minProperties`, `maxProperties`,
`minLength`, `maxLength`, `minimum`, `maximum`, `allOf`, `anyOf`,
`oneOf`, and `not`; annotations (`$schema`, `$id`, `title`,
`description`, `default`, `examples`, `$comment`) are ignored and an
unknown keyword is refused rather than silently weakened. A completed
reply is parsed as one JSON value and validated against the schema
before exit 0. On success the parsed value is emitted as `result`.
On a parse or validation mismatch the object reports `failed`, keeps
the rejected raw `reply` and a diagnostic `error`, emits the same
diagnostic on stderr, sets `result` to null, and exits 1. Partial,
cancelled, and failed runs are not schema-validated: their `result`
stays null and their exit status already reflects the interruption.

Wisp commits an attempt marker before making an estimated-spend request.
After a provider reports usage and the usage is committed, Wisp commits
a settlement marker. An interrupted or unmetered request can leave its
attempt outstanding. Reopening that session refuses further capped
requests while usage is unknown. An uncapped request cannot clear this
marker. Use a separate session if you need to run under a new budget.

Supported strict paid requests commit `eve/paid-reservation-v0` records:
a `reserved` fact with the recorded tariff snapshot and bounded request
ceiling before dispatch, and a `settled` fact priced from that snapshot
after reported usage is committed. An unsettled reservation, a settled
overrun, or malformed or mismatched reservation history blocks further
capped requests. An uncapped request cannot clear these markers; use a
separate session for new capped work. [Paid reservations](paid-reservations-v0.md)

Older journals can contain `eve/spend-reservation-v0` facts from
earlier strict paid admission. Replay still reads them as outstanding
reservations until settled, and an unrelated uncapped request cannot
settle them.

## Project memory and named agents

`/remember <fact>` records one project fact. `/memory` lists active
facts with stable IDs, and `/memory forget <id>` stops offering that fact
as memory on future turns. Wisp refreshes memory from disk for each listing and
before building provider context. Two sessions share the same IDs
and committed changes. If a writer is busy, retry the command.

`/remember` and `/memory` name the resolved log path in their replies,
including when `WISP_CHAT_MEMORY_DIR` moves it. `/memory` prints the
source after the active facts, and `/memory forget <id>` reports the
tombstone in that source and says later turns no longer receive the
fact while earlier add records stay in the log.

The project log is `.wisp-chat/memory/facts.log`. It retains complete
add records and tombstones, so forgotten text remains in earlier log
records. Each transaction atomically extends the committed prefix and
discards an incomplete final record left by an older writer. The log
allows 512 live facts, 2,048 bytes per fact, and 8 MiB total. The add
limit reserves space to forget existing facts. Archive a full log
with all project sessions closed before starting a new one.

Projects marked `never` leave memory, named agent briefs, and remote agent
declarations unopened, including when their directories are set through
`WISP_CHAT_MEMORY_DIR` or `WISP_CHAT_AGENTS_DIR`. Selecting `/trust never`
clears any selected agent. Changing trust back makes the resources available
for selection.

A named agent can restrict its tools with a header directive in its
`.wisp-chat/agents/<name>.md` brief.

```markdown
# reviewer
> Reviews the proposed change.
> @tools: ["fs/read"]
---
Check the proposed change against the task.
```

The directive takes one JSON array of exact names in the active tool
catalog. `[]` disables cataloged calls and omitting the directive
inherits the session's tools. Selection rejects malformed, duplicate
and unknown names. Offers to the provider and dispatch through the
session's approval gate both enforce the restriction. Session grants,
operator policy and sandbox checks still apply. The directive does
not change subprocess privileges.

A header-only asset with a `> @remote: {...}` line is a remote agent
declaration instead of a brief: it lists in `/agents` marked `[remote]`, is
not selectable as a session brief, and exposes a `<name>__remote` catalog
tool through the ordinary approval gate. The declaration JSON requires
`url` and `description` and optionally carries `auth_env` (an environment
variable read at call time, never a credential value), `timeout_ms`, and
`path`; a local brief body, extra header line, or duplicate/conflicting
directive is refused. The remote tool speaks `wisp serve`'s session HTTP API
v0, returns the remote final assistant text, and inherits the remote host's
authority rather than the local session's tools or approvals. See
[`remote-agents-v0.md`](remote-agents-v0.md) for the wire and honest limits.

`/init` scaffolds the default project surfaces without overwriting
anything: it writes `AGENTS.md` and `.wisp-chat/agents/reviewer.md`
with exclusive create, reports each file written or kept (existing
files stay byte-identical), and reloads project resources so `/agents`
lists the reviewer and `/agents reviewer` selects it in the same
session.

The selected profile lives in the active session. `/agents off`, a
new or resumed session, or `/trust never` clears it. Catalog refresh
and checkpoint restoration within the active session reapply it. A
settled turn marker names its agent and, when restricted, points to
an `eve/agent-tool-scope-v0` custom event with the exact allowlist.
After the schema line the event payload starts with `agent=<name>`,
followed by one tool name per line in sorted order. An empty allowlist
has only the agent line. The marker's `scope` field encodes the event's
sequence in hexadecimal. Old markers and unrestricted agents omit it.


## Usable defaults

A fresh checkout has working defaults without extra setup:

- `wisp skills list` with no explicit root uses `.wisp-chat/skills`; on
  a fresh project where that directory does not exist it prints a hint
  naming the default root and `wisp skills install <local-dir>`, exits
  0, and creates nothing. An explicitly named missing root still fails
  discovery.
- `/loadout` names the active local profile, its source, excluded
  members, and per-member explanations; the status strip, `/doctor`,
  `/session`, and capability state use the same profile label.
- `/init` scaffolds `AGENTS.md` and the reviewer agent once and reloads
  project resources so `/agents` sees them immediately; `/memory` and
  `/remember` name the resolved facts log and `/memory forget`
  tombstones without rewriting earlier records. The default
  `.wisp-chat` session root shares its directory with the project's
  `agents/`, `memory/`, and `skills/` resources; session-root accounting
  skips those three top-level directories only when the root is named
  `.wisp-chat`, so the defaults do not make the next open refuse a
  foreign file.
- A fan-out worker inherits the parent's environment, credentials,
  active profile selection, and loadout tools, gets a fresh brief in its
  own session root, and never inherits the parent transcript, selected
  agent, or parent memory. With `--worktrees` it works in a clean
  checkout of committed files on its own branch; ignored `.wisp-chat`
  memory and agents are not copied there.

Subprocess members and workers still run with the user's ambient
authority: defaults choose a usable composition and clear reporting,
not a sandbox. The worker boundary and the isolated review fan-out
walkthrough are specified in
[`subagent-fanout-v0.md`](subagent-fanout-v0.md#what-a-worker-inherits-as-shipped)
and [`worktree-v0.md`](worktree-v0.md#where-the-session-comes-in).

## Optional built-ins (RD-38)

Optional built-ins are opt-in host capabilities outside the six-member
default bundle. The shipped optional built-ins are bounded local
diagnostics/code navigation, the interactive `ask_question` tool, the
guarded web tools `web_fetch` and `web_search`, and the dynamic schedule
creator `schedule`, enabled only in the user layer:

```text
tools.builtins = diagnostics,ask_question,web_fetch,web_search,schedule
```

Leaving the key unset (or setting it empty) keeps the capability off: no
optional tool schema is sent, and a direct call returns Unavailable.
An unknown, empty-entry, or duplicate value disables optional built-ins
with one session notice instead of blocking startup; a project-layer
`tools.builtins` value is ignored with a notice and cannot enable
anything.

When enabled, the host contributes one in-process, read-only tool,
`tool/diagnostics`, to the session's merged catalog:

- `status` reports the resolved setting, honest authority wording, and the
  per-call index summary.
- `outline` with a relative `path` lists top-level symbols for a supported
  file (`.rs`, `.py`, `.js`/`.mjs`/`.cjs`/`.jsx`, `.ts`/`.tsx`, `.go`,
  `.json`).
- `find` with a `query` returns matching definitions before references,
  with bounded excerpts.
- `check` (alias `diagnostics`) performs bounded structural checks
  (delimiter balance, JSON syntax, Git conflict markers) and says plainly
  that it is not a compiler or language server.

Initialization and restart are stateless: each call walks the project from
disk and builds one bounded index in-process (no daemon, background scan,
or persistent cache), so a new process sees edits and no stale symbols
survive a restart. The walk skips `.git`, `.wisp-chat` and
`.wisp-chat-*`, `target/`, `node_modules/`, symlinks, and secret-shaped
file names; reads are capped
at 2048 files, 16 MiB total indexed bytes, 256 KiB per file, 6 KiB result,
100 outline symbols, 80 find hits, and 80 findings (8 per file). Paths are
root-confined, and secret-shaped or symlinked paths are refused before a
read.

The capability is not a sandbox and not an LSP/DAP client. It runs inside
the Wisp process with the user's ambient authority and passes through the
same catalog, exact hard-denial, Ask/Allow approval, hook, executor, and
journal path as every host tool. When enabled it adds one compact tool
descriptor to each request (bounded under 640 wire bytes, pinned by unit
and shipped-binary tests); disabled costs zero and leaves the default
loadout unchanged. Unsupported projects degrade gracefully: `check`
returns an unavailable fallback pointing at `tool/search` or `tool/shell`,
and missing, unsupported, or out-of-index outlines explain the fallback
instead of failing the session. LSP/DAP tools and additional provider
integrations remain deferred (EVE-86); this built-in does not claim
compiler or language-server parity.

When `ask_question` is enabled the host adds one in-process,
read-only tool, `tool/ask_question`: the model asks one question with
optional two or three label/description choices (`ParamKind::Json` for
`options`), and the call passes the same catalog, exact hard-denial,
approval shape/base policy, journal, and executor path as every host
tool. An interactive surface prompts the operator (plain line prompt or
fullscreen question prompt); a headless surface with no caller and no
answer wait returns `{"status":"unavailable"}` immediately. A bounded
wait (`WISP_WEB_UI_APPROVAL=1` + `WISP_UI_ANSWER_WAIT_SECS`) parks the
question on `ui.outbox` under the `question` method and settles from a
text line in `ui.inbox` (`wisp answer --text <answer>`); a dismissal or
cancellation returns `{"interrupted":true}`. The tool is absent from the
default loadout and costs zero when disabled. See
[`tool-approval-shapes-v0.md`](tool-approval-shapes-v0.md#ask_question-opt-in-built-in).

Two further optional built-ins provide guarded web access, both off by
default and enabled only in the user layer (`tools.builtins = web_fetch`
and/or `web_search`; a project-layer value is ignored with a notice):

- `tool/web_fetch` fetches one `http://`/`https://` URL through an
  in-process, text-only HTTP client. Every hop is parsed under a strict
  URL allowlist and resolved through the system resolver, and the tool
  dials only the checked public addresses (loopback, private, link-local,
  metadata, and mapped addresses are refused before any socket opens).
  It follows up to 10 redirects with a fresh guard on each hop, uses one
  overall 15-second deadline, caps headers at 16 KiB, raw body at 256 KiB,
  and extracted text at 64 KiB, converts HTML to deterministic text, and
  refuses compressed bodies, non-UTF-8 charsets, and binary content types.
  Optional user-layer `web.url_policy = seen-only` admits only canonical
  URLs seen in direct user messages or successful `web_search` results;
  `web.url_policy = any` (the default) skips only that extra admission
  check. It sends no credentials, cookies, or proxy headers.
- `tool/web_search` queries the operator-configured user-layer
  `web.search_endpoint` (an absolute HTTP(S) URL; loopback is allowed
  because the operator chose it) with `POST` JSON
  `{"query":"…","limit":N}`. With no endpoint set it refuses cleanly
  naming `web.search_endpoint`; when `web.search_api_key_env` names an
  environment variable, its value is read at call time and sent only as a
  `Bearer` header to that endpoint. Redirects are not followed, responses
  are bounded, and results are shaped to a bounded JSON object
  (`title`, `url`, `snippet`; URL validated and canonicalized).
- Both pass the same catalog, exact hard-deny, approval shape/base
  policy, hook, executor, and journal path as every host tool, and each
  descriptor uses the default 20,000-byte offload shaping. Wisp ships no
  bundled search vendor, default endpoint, remote fetch backend, or live
  or paid calls in its gates. The SSRF and seen-URL guards cover only
  `tool/web_fetch`'s own requests and are defense-in-depth, not a sandbox;
  shell, plugins, and MCP servers keep ambient user authority. The full
  contract and not-shipped list are in
  [`web-tools-v0.md`](web-tools-v0.md).

When `schedule` is enabled the host offers `tool/schedule`, which creates,
lists, shows, updates, enables, disables, and removes dynamic
creator-owned schedules in the project's `eve/schedule-dynamic-v0` journal
under `.wisp-chat/schedules/dynamic/`. It records the project owner as
creator, validates bounded strict-JSON payloads, refuses when the project
trust standing is `never` or unreadable, and passes the same catalog,
exact hard-deny, approval shape/base policy, hook, executor, and journal
path as every host tool. It costs zero bytes when disabled, is off by
default, and is user-layer only. Fires run only in the foreground `wisp
schedules run` runner with the operator's ambient authority, re-check the
project trust standing before each fire, and journal the check outcome as
a fact; there is no hosted scheduler, distributed lock, cross-project
sharing, or per-caller principal model. The full contract is in
[`dynamic-schedules-v0.md`](dynamic-schedules-v0.md).

## Resumed context and capability state

The `/resume` picker reports each saved session's id, display name,
current marker, last recorded run outcome, saved project folder and Git
branch, and activity age. `session.cache` records the project folder
and branch, and the outcome is read from the newest matching segment
backwards, so long sessions and older sessions beyond the former
picker replay budget keep their latest phase.

After a session resumes, switches through `/resume`, forks, or
compacts, the next provider request opens with a current Wisp
capability system message naming the effective tool policy, the exact
tool names offered this turn, and active context sources: project
instructions, memory fact count, selected agent, and loadout.
`/docs`, `/memory`, `/agents`, and `/loadout` report the same sources
on demand, and included `@` attachments are reported per turn. A fresh
session with no restored history carries no capability preamble. A
compaction that fails leaves the prior context usable and does not
claim a new capability state.

## Theme

The shipped default theme (`dist/themes/default.toml`) is a **dark
semantic theme with a teal primary accent**: the terminal's own dark ground
is the canvas, teal marks what is interactive (the operator's words, a call
in flight, the start card's brand and field names), green is success,
yellow is attention, red is danger, grey is context, and white is content.

A theme colour is either one of the terminal's palette slots (`white`,
`gray`, `lightred`, `teal`, …) or an exact `#rrggbb` colour, which is
painted as a 24-bit colour and is therefore the colour the theme named on
every terminal that can show it. The default's teal is exact for that
reason: a palette slot is the terminal's business — on the Rose Pine
ground the cyan slot is a rose — so a theme that means teal asks for teal.

`/styles <name>` switches the active theme (`~/.config/wisp/styles.toml`);
the other shipped themes are `solarized`, `github-dark` (GitHub's blue
accent), `high-contrast`, and `mono`.

## Approval and execution boundary

Fresh sessions run allowed tools without prompts. With `/policy ask`,
each affirmative answer applies to one call and headless `wisp exec`
fails if a call requires approval. To enable unattended execution on an
existing root, run `wisp exec --session-root <path> -- /policy allow`.
Configured exact-name denials take precedence.
[Tool approval contract](safety-yolo-v0.md)

`--sandbox off|workspace|read-only|docker` retains its existing
fail-closed scoping for supported tools. The opt-in `docker` level runs
host shell calls in a per-session container with `--network none`, the
project bound at `/workspace`, and a minimal environment
(`docs/design/docker-sandbox-v0.md`); the default remains `off`. It does
not override a hard denial and does not sandbox subprocess plugins.
Plugins run with ambient user authority; Wisp does not claim isolation or
certification. Run untrusted repositories and plugins in a container or
VM. Project trust and tool authorization are separate decisions.

## Developer utilities (not session UX)

- `wisp plugin dev [dir]` builds a scaffolded plugin directory once, prints
  one conformance report, and exits with the report's status. It never
  opens a session or watches files.
- `wisp plugin dev [dir] --watch` is opt-in and reruns the report on file
  changes until interrupted. The prompt loop has no watch mode.

## Migration seams and verification

`ChatSession` remains the execution owner. The line adapter submits through
the existing turn and approval path; a pending question is exposed to the
line reader, not a screen event loop. Result selection is scoped to the
current invocation so a failing or empty turn cannot reprint an earlier
answer. `wisp exec` shares that execution path but has no interactive
approver.

The renderer crate, TUI driver, goldens, and captures were archived, not
deleted, and are restored under `tui-return-v0.md`; their parity and
boundary fixtures come back with them. Line CLI, approval, journal,
event, frontend v2, plugin ABI-v0, and negative-gate checks remain
active throughout. Vendored sources remain offline build inputs even when
no active crate depends on them.

The supported-surface contract is checked by the command registry fixtures
for both openers, the CLI prompt/exec tests, the event-reader fixtures, the
restored golden frames and terminal-boundary gate (`tui-return-v0.md`), and
the existing `frontend` compatibility suite. Run the bounded workspace
quality gate and negative controls after changes: `bash scripts/verify.sh`
and `bash scripts/test-gates.sh`.

## Session seams (RD-37)

The session module is split into five focused seams with executable
tests, without changing journal bytes or CLI surfaces:

- Provider selection — `crates/cli/src/provider_selection.rs` owns
  discovery (`discover_live`, `discover_explicit_live`), OAuth refresh
  (`resolve_live`), and the one-provider decision (`select_live_provider`
  with `PreferredModel`): saved-default tie-break, ambiguity refusal,
  and surfaced partial failures.
- Authority — `crates/cli/src/authority.rs` owns project-trust resolution
  (`resolve_project_trust` / `TrustDecision`), configured exact deny
  loading, offered-schema filtering (`provider_tools` / `chat_catalog`),
  the one-shot `Approver`, approval/trust/posture wording, the
  destructive badge classifier, and the workspace sandbox verdict.
- Context building — `crates/cli/src/context.rs` owns project doc loading
  and prefixes, memory prefixes with their byte caps, turn context
  composition, and the capability preamble (`CapabilityView`,
  `MemorySource`) plus context prepending order.
- Terminal projection — `crates/cli/src/projection.rs` owns
  `rebuild_view_from_journal`, `RebuildStats`, `SessionUsage`, replay
  admission/settle/usage reconstruction, and echo-envelope stripping into
  the shared presentation-neutral view used by terminal, line, web, and
  report surfaces.
- Headless outcomes — `crates/cli/src/headless.rs` owns `ExecOutcome`,
  `resolve_outcome`, schema validation for `--output-schema`,
  `eve/final-result-v0` rendering (`FinalResult`), and `RunUsage` /
  `summarize_run_usage` for the run's event range.

Each seam has module unit tests pinning its contract; the existing
binary-level fixtures (`exec.rs`, `authority_matrix.rs`,
`policy_trust_matrix.rs`, `coding_session.rs`, `pty_surface.rs`,
`auth.rs`, `provider_failures.rs`) keep pinning journal and CLI
compatibility end to end. Subprocess plugins still run with ambient user
authority; these seams are organization and testability boundaries, not a
sandbox claim.
