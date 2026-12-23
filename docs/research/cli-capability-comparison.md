# Wisp vs. the other coding CLIs — a capability comparison

Status: competitor documentation was read on 2026-10-20 to 2026-10-23;
the Wisp column was rechecked against the CLI on 2026-11-14, after the
fullscreen terminal surface returned (`../design/tui-return-v0.md`) and
began drawing its built capabilities back (transcript search, command
palette, shell completion). The
input-experience rows below describe the line CLI, which is unchanged;
the rows that were only ever true of a fullscreen surface are marked as
such rather than as absent. This compares what a person can *do*, not how
the code is arranged; the architecture comparison already exists in
[`harnesses.md`](harnesses.md) and
[`../design/pi-coding-harness-v0.md`](../design/pi-coding-harness-v0.md).

## Scope and evidence standard

Every cell is either checked against a source named here or marked as
not checked. Nothing in the competitor columns is from memory, and no
competitor was installed or run.

- **Wisp** — the shipped binary in this tree and the code behind it.
  The active key set was read from the line editor in
  `crates/cli/src/plain.rs`; the command set is the registry in
  `crates/cli/src/command_registry.rs` (seventy-seven commands in seven
  groups, counted on 2026-11-28). Bare `wisp` opens fullscreen in a
  terminal. The
  provider list from `crates/provider/src/shapes.rs` (twenty-two
  names: openai, anthropic, gemini, deepseek, xai, groq, mistral,
  openrouter, opencode-go, together, fireworks, cerebras, moonshot,
  minimax, minimax-coding-plan, qwen, zai, nvidia, ollama, lmstudio,
  llamacpp, loopback), the
  `@`-mention expansion
  from `crates/cli/src/session.rs` (`expand_mentions`, on the
  submit path), the context documents from
  `crates/config/src/discover.rs` (`AGENTS.md`, `CLAUDE.md`,
  `WISP.md`, loaded read-only), and the sandbox ladder from
  `docs/design/exec-sandbox-v0.md`; the surface behaviour was watched
  on a real pseudo-terminal. The current input-experience rows were read
  against the supported line contract
  ([`../design/plain-cli-v0.md`](../design/plain-cli-v0.md)), not the
  archived fullscreen parity record. Where a
  row here and that record disagree, the code decides and the record
  is corrected.
- **Pi** — the locally installed `@earendil-works/pi-coding-agent`
  package; its `docs/` directory at
  `/home/dev/.npm-global/lib/node_modules/@earendil-works/pi-coding-agent`.
  Pi's `docs/keybindings.md` is a complete default-key table, so the Pi
  column is exact rather than indicative.
- **Claude Code** — `code.claude.com/docs/en/{overview,features-overview,cli-reference,interactive-mode}.md`
  and the index at `.../llms.txt` (accessed 2026-10-20).
- **Codex CLI** — `learn.chatgpt.com/docs/{codex/cli,developer-commands?surface=cli,cli-customization}.md`
  (accessed 2026-10-20).
- **Aider** — `aider.chat/docs/`,
  `aider.chat/docs/usage/commands.html` and
  `aider.chat/docs/usage/tips.html` (accessed 2026-10-20).
- **OpenCode** — `opencode.ai/docs/`, `opencode.ai/docs/commands/` and
  `opencode.ai/docs/keybinds/` (accessed 2026-10-20).
- **Goose** — `goose-docs.ai/llms.txt` and
  `.../guides/goose-cli-commands.md` (accessed 2026-10-20).

Marks: **yes** — documented in the source named above; **partial** —
documented, but narrower than the wording suggests; **no** — absent
from what was read; **—** — not checked in this pass. A "no" means
"not in the documentation that was read", not "impossible": these
projects ship faster than anyone documents them.

What a gate covers and what a person read: the Wisp column's *command*
claims are gate-checked, because a command either resolves in the
registry or it does not
(`crates/cli/tests/comparison_claims.rs`). That gate also reads the
counts this document states - the command count, the group count and
the provider list - and compares them with the code that produces
them, so a number or a provider name that has drifted fails the same
gate. The capability cells were read by hand against the code named
above, and a capability the code already has is backed by the
product's own fixtures — the `@`-mention expansion by the mention tests
in `crates/cli/src/session.rs`, the sandbox ladder by
`docs/design/exec-sandbox-v0.md`. Other capability cells are source-backed
review claims, not automated gates.

## The input experience

This is the part an operator feels first. Wisp has two surfaces: the
fullscreen terminal surface and the supported line CLI; the rows below
distinguish the two where their input behavior differs.

| | Wisp | Pi | Claude Code | Codex CLI | Aider | OpenCode | Goose |
|---|---|---|---|---|---|---|---|
| Terminal TUI | yes (bare `wisp` on a terminal) | yes | yes | yes | no | yes | yes |
| Alternate-screen (whole-window) UI | yes (fullscreen surface) | yes | yes | — | no | — | — |
| Completion list under the caret | yes (fullscreen surface); line CLI shows slash suggestions under the prompt | yes | — | yes | — | — | — |
| Completion is fuzzy, not prefix-only | yes (Tab) | — | — | — | — | — | — |
| Completion says what each candidate is | yes (fullscreen surface) | — | — | — | — | — | — |
| Completion offers file paths | yes (Tab) | — | — | — | — | — | — |
| Command entry on `/` | yes | yes | yes | yes | — | — | — |
| Multi-line input | yes (`shift+enter`) | yes | yes | — | yes | yes (`shift+enter`) | yes (`ctrl+j`) |
| External editor | yes (line CLI, `$VISUAL`/`$EDITOR`) | yes (`ctrl+g`) | — | yes (`ctrl+g`) | yes (`/editor`) | — | yes (`GOOSE_PROMPT_EDITOR`) |
| Word-wise motion and kill | yes (both surfaces) | yes | yes | partial (`/vim`) | — | no | no |
| Kill-ring, yank, undo | yes (both surfaces) | yes | yes | — | — | partial (a prompt stash) | — |
| History recall | yes | yes | yes | — | — | — | yes (`ctrl+r`) |
| Remappable keys | yes (both surfaces) | yes | yes | yes (`/keymap`) | — | yes (`tui.json`) | partial (the newline key) |
| `@`-file mentions | yes (`@path` expands on submit, with a picker on both surfaces) | yes (`@file` as an argument) | yes | yes (`/mention`) | — | — | — |
| Image input | no | — | yes (`ctrl+v`) | — | yes (`/paste`) | — | — |
| Shell escapes (`!`) | yes (cataloged; `policy.deny_tools` can refuse a name) | — | yes | yes | yes (`/run`) | — | — |
| Tool output in the transcript, collapsed with a key to expand it | yes (fullscreen surface) | yes (`ctrl+o`) | — | — | — | — | — |
| Transcript search | yes (line search; fullscreen Ctrl+Shift+F) | yes (`ctrl+shift+f`) | — | — | — | — | — |
| Queued follow-up while a turn runs | yes (line queue; fullscreen queue row, `Alt+Up` recall) | yes (`alt+enter`) | — | yes (`tab`) | — | — | — |
| Shortcut help in the app | yes (`/hotkeys`) | yes (`/hotkeys`) | yes (`?`) | — | — | — | — |

Wisp's default on a terminal is the returned fullscreen surface; the
line CLI remains the contract for pipes, redirects, scripts and `wisp
chat`. The line editor provides fuzzy Tab completion, bounded history,
word-wise motion, a kill ring, undo, an external editor
(`$VISUAL`/`$EDITOR`), remappable keys, and a short slash-command
suggestion block below the prompt. The fullscreen surface puts the
completion list under the caret and says what each candidate is. What
Wisp still lacks against Pi and Claude Code is images and a fullscreen
external editor; `@`-paths have a picker menu on both surfaces,
transcript search has a fullscreen chord, and both composers move by
word with a kill ring and undo.

The line editor's Tab candidates come from the registry's commands and
contributed commands, providers, model ids, session ids, named
checkpoints, theme names, connected MCP servers, and file paths
(`crates/cli/src/complete.rs`).

## The agent and extension model

| | Wisp | Pi | Claude Code | Codex CLI | Aider | OpenCode | Goose |
|---|---|---|---|---|---|---|---|
| Slash commands | one registry | yes, extensible | yes | yes | yes | yes | yes |
| Commands a user can add | a prompt-asset directory, a skill directory, or a local plugin | extensions, skills, templates | skills, plugins, subagents | skills, plugins, subagents | — | markdown command files | recipes, extensions |
| Project instruction files | `AGENTS.md`, `CLAUDE.md`, `WISP.md` (read-only) | context files | `CLAUDE.md` | `AGENTS.md` | conventions files | `AGENTS.md`, rules | `.goosehints`, `AGENT.md` |
| Skills | yes | yes (Agent Skills spec) | yes | yes | — | yes | — |
| MCP | yes (client) | yes | yes | yes | — | yes | yes (extensions *are* MCP) |
| Hooks | no (the `wisp-hooks` and `wisp-tasks` crates exist; the shipped binary dispatches no plugin or lifecycle hook) | — | yes | yes | — | — | — |
| Subagents / parallel agents | yes (bounded fan-out) | no, by design | yes | yes | — | yes | — |
| Plan mode | no | no, by design | yes | yes | — | — | — |
| Permission prompts | yes (allow/ask/deny) | — | yes | yes | — | yes | — |
| Sandboxing | partial (`wisp exec --sandbox off\|workspace\|read-only`; the interactive session is `off`) | — | yes | yes | — | — | — |

Pi's position is deliberate and worth naming: its README states that it
"skips features like sub-agents and plan mode" and asks the user to
build what they want. Wisp took the opposite position — the sub-agent
fan-out, the goal ledger and the skills live in the core, and the
hook crates are in the tree though the shipped binary dispatches no
plugin or lifecycle hook — and that is why Wisp's command surface is
larger than Pi's.

## Durability, review and operations

| | Wisp | Pi | Claude Code | Codex CLI | Aider | OpenCode | Goose |
|---|---|---|---|---|---|---|---|
| Sessions persist | yes | yes | yes | yes | — | yes | — |
| Resume a session | yes | yes | yes | yes | — | yes | — |
| Fork / branch a session | yes (`/tree`, `/fork`) | yes (`/tree`, `/fork`) | yes (`--fork-session`) | yes (`/fork`) | — | yes | — |
| Command a session that is already running | yes (`wisp cmd`: the session's own command language, sent into a running session) | yes (RPC) | — | — | — | — | — |
| Export a transcript | yes (JSONL) | yes (HTML, JSONL) | yes | yes | — | — | — |
| Hosted sharing | no, by policy | yes (`/share`) | yes | yes | — | — | — |
| Checkpoints | yes (named, durable) | — | yes (git) | yes (git) | yes (git commits) | — | — |
| Undo of a change | yes (`/undo`, `/restore`) | — | yes | yes | yes (`/undo`) | yes (`/undo`) | — |
| Diff review in the terminal | yes | — | yes | yes (`/diff`) | yes (`/diff`) | — | — |
| Journal of every turn | yes | — | — | — | — | — | — |
| Replay a past session | yes | — | — | — | — | — | — |
| Usage and cost reporting | yes | yes | yes (`--max-budget-usd`) | yes (`/usage`) | yes (`/tokens`) | — | — |
| Non-interactive mode | `wisp exec`, `wisp queue run` | `--print`, `--mode json` | `-p`, `--output-format json` | `codex exec` | — | CLI | — |
| Embeddable protocol | no | RPC, TypeScript SDK | Agent SDK | app-server | — | server, SDK | — |
| Shell completion script | yes (`wisp completion` for bash, zsh, fish; `/completion` in-session) | — | — | yes | — | — | yes |
| Model/provider breadth | 22 named providers | many, plus custom providers | Anthropic-first, third-party on the terminal | OpenAI-first, configurable | many | many | many |

The **journal** row is the one that is Wisp's alone. Every other tool
keeps a transcript; Wisp keeps an append-only journal of turns, tool
calls, approvals and outcomes, and can replay a session, export it,
resume it, or audit it. Codex checkpoints the *working tree* with git;
Wisp records what the agent *did*. Neither replaces the other, and the
difference is that for the competitors the transcript is the source of
truth while in Wisp it is a view over the journal.

## Where Wisp is ahead

1. **The journal under everything.** Replay, resume, export, audit and
   the cost ledger all read the same record. A competitor's transcript
   is a byproduct of the conversation; in Wisp it is the substrate.
2. **One command registry for both surfaces.** `wisp --help` and the
   session's completion list read the same names and the same
   summaries, because the completion list asks the registry rather
   than carrying a second list of its own; a second list would drift,
   and a drifted description is a list that lies about what a command
   does.
3. **A conformance culture the others do not have.** The plugin ABI is
   frozen and versioned, there is a conformance runner with fixture
   frontends, and the gates include negative fixtures. The competitors
   have extension points; Wisp has a contract for them.
4. **Offline-first and no distribution.** No central registry, no
   upload, no telemetry, no model catalog fetched from the network. The
   credential store is 0600 and atomic, and secrets never reach a log.
5. **Honesty about the edges.** The first paint says the interactive
   session is not a sandbox, and the docs say the same; `wisp exec`
   has a ladder (`off`, `workspace`, `read-only`), but the default
   session has none and the loadout subprocesses stay ambient even
   under `workspace`. A tool that says exactly where its isolation
   stops is more useful than one that implies isolation it does not
   have.

## Where Wisp is behind, ranked

The ranking is by how often an operator meets the gap in a normal
coding session, weighted by how cheap the fix is.

1. **The composer is a line editor (nearly closed).** Word-wise
   motion, word kill, the kill ring, and undo ship on both surfaces
   now; the external editor is still line-CLI-only
   (`$VISUAL`/`$EDITOR`), and pastes arrive unmarked on the
   fullscreen surface. Pi has all of these and documents them;
   Claude Code has the whole emacs set (`ctrl+a/e/k/u/w/y`,
   `alt+b/f/d`, `ctrl+_`); Codex has the external editor and a vim
   mode; Goose has the external editor. *Remainder:* the fullscreen
   composer's editor escape and paste markers.
2. **Rebindable keys (landed).** One `keybindings.json` beside the
   config file now names 23 `line.*` actions and 27 `tui.*` actions
   with Pi's conventions — `[]` disables, `/reload` re-reads,
   conflicts refuse loudly — and `/hotkeys` prints both resolved
   maps. The fixed set is Enter, Ctrl-C, Ctrl-D and Esc.
3. **No images.** Wisp
   expands `@path` on submit, names what it included, and offers a
   picker for paths under `@` on both surfaces; image input is still
   missing. Transcript search is
   no longer missing: `/find` searches the journal in the line CLI and
   `Ctrl+Shift+F` searches the fullscreen transcript.
   Input typed while a turn runs is held by the terminal line discipline
   and becomes the next prompt after the turn; there is no visible queue
   or mid-turn handoff. Each missing item is a feature rather than a fix.
4. **No hosted surfaces.** No web, desktop, IDE or cloud. That is the
   offline-first thesis and a deliberate non-goal, but it costs reach:
   Claude Code's users work from a phone and a browser, and Codex's
   users work from an IDE.
5. **A new provider is a code change.** Wisp names twenty-two
   providers, and a custom OpenAI-compatible endpoint is a login
   argument (`wisp login <provider> [base-url]`), but a provider that
   needs its own request shape — Anthropic's and Gemini's are code —
   is a change to `crates/provider`. The roadmap wants a provider
   swap to be a config change rather than a migration (EVE-54), and
   today it is a config change for the OpenAI-compatible family and a
   code change for the rest. The model catalog is cached and refreshed
   on request (`wisp models <provider> --refresh`), never fetched
   behind the operator's back.

## The ranked next moves

1. **Editor depth, fullscreen half** — word-wise motion and kill, a
   kill ring, undo, and multiline insert ship on both surfaces; what
   remains is the external editor outside the line CLI and marked
   pastes.
2. **Images.**

The old fullscreen-only masked-key prompt and visible mid-turn queue
are not current gaps: the supported line CLI masks login input, and
terminal input typed during a turn becomes the next prompt after it
settles. The former session-forking item has landed
(`docs/design/session-branch-v0.md`). The separate Pi 1.4.0 tasklist
remains a historical capability record; its G4 command inventory was
rechecked after the line-first cut in
[`../reviews/pi-gap-tasklist.md`](../reviews/pi-gap-tasklist.md).

### Record corrections (Pi 1.4.0, 2026-10-23)

This document's own rule is that *"where a row here and that record
disagree, the code decides and the record is corrected"*, so the
corrections are listed rather than folded into the rows above. These
2026-10-23 corrections were all about Pi's side; Wisp's later line-first
status update is recorded above.

1. **MCP is in Pi, and the "no built-in MCP" reading is retracted.**
   The Pi column's "yes" is right, but for a newer reason than this
   document gives: against **1.4.0**, MCP ships as a bundled,
   replaceable built-in extension (`src/extensions/index.ts:13`,
   `src/extensions/mcp/index.ts:1260`), configured from
   `~/.pi/agent/mcp.json` and a trusted `.pi/mcp.json`
   (`docs/mcp.md:32`). The phrase *"intentionally does not include"*
   appears in neither 1.4.0's `docs/usage.md` nor anywhere in its
   `docs/` tree. Wisp's `wisp-mcp` and `/mcp` are therefore **parity**,
   not an advantage — and the older reading of Pi as MCP-free is
   withdrawn.
2. **The rebindable-action count is 90, not 72.** 1.4.0 registers 47
   `tui.*` actions (`pi-tui src/keybindings.ts:71-210`) and 43 `app.*`
   (`src/core/keybindings.ts:25-171`), merged at
   `src/core/keybindings.ts:180-199`. The keybinding gap is **wider**
   than this document's ranking says, not narrower.
3. **Pi's slash-command count has three defensible answers** — 24
   built-ins in code (`src/core/slash-commands.ts:19-44`), 25
   documented (the extra is `/llama`, from the bundled extension,
   `src/extensions/llama/index.ts:183`), and 27 handled by the
   interactive mode if the three undocumented commands count
   (`src/modes/interactive/interactive-mode.ts:3277-3291`). Any cell
   that says "Pi has N commands" must say which.
4. **Pi 1.4.0 has transcript search**, bound to `ctrl+shift+f`
   ("Find in transcript", `pi-tui src/alt-screen-search.ts:197-201`,
   `src/tui-alt-screen.ts:741-757`). The alt-screen is the **default**
   renderer (`src/core/settings-defaults.ts:62`), so this is the
   ordinary way an operator searches a conversation. The transcript
   search gap below stands, and the field's other members should be
   re-read for the same feature before this row is trusted.
5. **A gap this comparison missed entirely: compaction — now closed.**
   Wisp compacts and Pi compacts, so the row looks like parity — but
   Wisp's policy *used to* make no model call and elide the covered
   prefix's payload, so the model was left knowing only how many bytes
   it can no longer read, while Pi's summary names the goal, the
   decisions and the next steps
   (`src/core/compaction/compaction.ts:507-538`). That was the one gap
   in the field comparison that could lose a session's meaning rather
   than its convenience, and it is G5 in the tasklist. It is closed: the
   summary is written by the model against the same six headings
   (`crates/cli/src/summary.rs`), it carries the one before it
   forward, and the model is given the account *instead of* the turns it
   covers (`docs/design/model-context-v0.md`). The budget is closed with
   it: the session summarises when the conversation it measured does not
   fit the model's window, the bound names the range it could not hold,
   and that range is what the summary covers — so the schedule follows
   the model rather than a fixed byte count over the journal.

## What this comparison is not

It is not a claim that Wisp should become Claude Code. Claude Code's
breadth — a desktop app, a browser, a phone, an IDE, a cloud, a
marketplace — belongs to a different company with a different
business. Wisp's thesis is the durable journal, the conformance
contract and the offline-first build; this comparison exists to say
where that thesis costs an operator something in daily use, and the
answer is: the composer, the fixed key set, and the masked prompt.

It is also not a benchmark. Nothing here measures latency, cost or
model quality, and no competitor was installed or run in this pass:
only their documentation was read.
