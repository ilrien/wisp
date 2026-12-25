# CLI + web command platform v0

Status: historical design snapshot. The local web workbench stays retired.
The fullscreen terminal client was retired on 2026-10-29 and returned on
2026-11-12 under `docs/design/tui-return-v0.md`, so its interaction
language below is historical design rather than a description of the
current frame. The human frontend now has two surfaces: a bare `wisp` on a
terminal (or `wisp tui`) opens the fullscreen one, and `wisp chat`, a pipe,
a redirect, or a script runs the line CLI, whose contract is
`docs/design/plain-cli-v0.md`. `wisp exec` remains pipe-safe and one-shot.
Active tests pin registry behavior on both sides.

## Status and scope

This document recorded the command-first local harness design. Wisp's
human surface has two forms again: the fullscreen terminal surface
(restored 2026-11-12, `docs/design/tui-return-v0.md`) and the line CLI,
while the web workbench it originally described stays retired. `wisp chat`
and a bare `wisp` without a terminal run the same prompt loop, while `wisp
exec` is pipe-safe and one-shot. The shared runtime remains the existing typed command
registry, `ChatSession`, durable `AgentLoop`, journal/replay path,
approval policy, ABI-v0 plugin catalog, supervisor, and executor. The
runtime has not forked into a second agent, plugin protocol, or
frontend-owned dispatcher.

The implementation is original and offline-first. Interaction patterns
from Pi, DeepSeek Harness, Codex, and xAI/Grok are conceptual references
only; Wisp does not copy upstream source, visual assets, protocol bytes,
or product-specific branding. Public research is context, never a build
or verification prerequisite.

## One command authority

```text
wisp argv / web API ───────────┐
                              ▼
                      CommandRegistry
                    (name + surface only)
                              │ raw argument tail
                              ▼
                      ChatSession dispatch
                              │
                    ┌─────────┴─────────┐
                    ▼                   ▼
              durable AgentLoop       web projection
              policy + journal       transcript/events
                    │
                    ▼
          ToolCatalog → ToolExecutor → Supervisor
                    ▲
                    │
       ABI-v0 default loadout + enabled local plugins
```

`CommandRegistry` is the only vocabulary. It resolves a canonical name or
alias to a stable `CommandId`, records whether argv or an interactive
session may use it, and carries descriptions, compact argument hints,
trust markers, and destructive/mutating markers. The established leaf
parser remains authoritative for the untouched argument tail. Handlers
dispatch on `CommandId`, not an unvalidated string comparison.

`ChatSession` is the single session seam used by CLI and web
frontends. It resolves a slash line, invokes the existing command handler,
and owns any journal, approval, provider, or tool effects. The web
adapter projects the neutral `SessionView` and reads durable replay data;
it does no filesystem, provider, plugin, or rendering work beyond the
local HTTP transport.

### Resolution rules

- A bare `/` resolves to `help`.
- Exact names and aliases beat close-name suggestions.
- Unknown names produce a stable `unknown session command ...` error;
  argv uses its corresponding stable wording — "unknown argv command".
  Only the session sentence was pinned, so nothing stopped the two from
  converging: a message naming the wrong surface tells a user reading an
  argv error that it came from an interactive session. Both are pinned,
  each alongside the other, because a shared assertion cannot tell
  which drifted. The suggestion list is pinned in the same message —
  argv carrying it at all is part of the claim, since a message with a
  typo ranked by distance and one with three fixed names are different
  behaviour. The refused token is quoted, so a name containing a quote
  cannot forge the rest of the sentence
  (`argv_unknown_names_use_the_argv_wording_and_carry_suggestions`).
- A known command used on the wrong surface produces a stable
  `unavailable on argv|session` error and names the other surface.
  Both halves are checked, each in its own words — argv says "use it
  from an interactive session", a session says "run it as an wisp
  subcommand" — because only the argv half had a fixture and the
  notation reads as if one test covered both. The wording is built from
  a surface field at runtime, so the literal appears nowhere in the
  source and nothing else pins it; a regression that had a session
  refusal name argv would be silently correct in shape and wrong in
  fact (`a_wrong_surface_command_names_the_other_surface_on_both_sides`).
  A wrong-surface command offers no close-name suggestions — it is not a
  typo — while a genuine typo still does.
- Close-name suggestions are distance-ranked, then lexical, capped at
  three, and therefore deterministic. All three halves are measured
  (`suggestions_are_distance_ranked_capped_at_three_and_deterministic`);
  only the first had a fixture, and it checked merely that a suggestion
  *appears*. The ranking is what makes the list usable — alphabetically
  first candidates would be noise — and the cap is what stops a distant
  token burying the good ones. An exact token is distance zero and
  therefore leads, the same ordering that makes exact names beat close
  names everywhere else in resolution.
- The first whitespace-delimited token selects the command. The remaining
  tail is preserved for legacy leaf parsing, including argument values
  that happen to resemble another command.

  That "including" clause is the whole rule and had no fixture: every
  existing case passed ordinary arguments like `check openai`, which
  resolve identically under either reading. The failure it rules out is
  specific — a resolver that scanned the line for a command name would
  turn `/policy /login` into a request to *run* `/login`, so a user
  writing a path, a query, or any literal command name as an argument
  would have it silently executed instead
  (`the_first_token_selects_the_command_and_command_like_arguments_stay_arguments`).
  The slash is part of the argument and is not stripped, an absolute
  path survives whole, and the tail still splits on whitespace —
  preserved, not treated as one blob.
- The registry's trust and destructive markers are discoverability
  metadata. They never replace the executable `ApprovalPolicy` or
  `ToolExecutor` checks.

## Command taxonomy

The table pins the current built-in contract. `both` means argv and an
interactive session. Argument hints are compact presentation hints;
the code remains the final syntax authority.

| ID / command | Category | Surface | Aliases | Argument hint | Trust | May mutate/destroy |
|---|---|---|---|---|---|---|
| `chat` | session | argv | — | `[session-root]` | builtin | no |
| `exec` | session | both | — | `[session-root]` | builtin | no |
| `usage` | session | argv | — | `[session-root]` | builtin | no |
| `replay` | session | argv | — | `<segments-dir> <session-id>` | builtin | no |
| `run` | session | argv | — | `--headless [session-root] [session-id]` | builtin | no |
| `list` | session | argv | — | `[session-root]` | builtin | no |
| `resume` | session | both | `continue` | `[session-id]` | builtin | no |
| `version` | session | argv | — | — | builtin | no |
| `status` (`state`) | session | session | `state` | — | builtin | no |
| `report` | session | session | — | — | builtin | no |
| `login` | provider | argv | — | `<provider> [base-url]` | builtin | no |
| `auth` | provider | argv | — | `check [provider]` | builtin | no |
| `logout` | provider | argv | — | `<provider>` | builtin | no |
| `models` | provider | argv | — | `<provider> [--refresh]` | builtin | no |
| `model` | provider | session | — | `[id]` | builtin | no |
| `skills` | loadout | argv | — | `<list|install|run>` | builtin | no |

**Historical surface analysis (not current behavior).** This table and
its test names record the earlier CLI/web/TUI taxonomy. At that point,
`chat` was treated as an argv compatibility shim and `wisp chat` pointed
to the then-shipped fullscreen `wisp tui`; both claims are superseded by
the line-first cut. Today, `wisp chat` and bare `wisp` on a terminal
open the line prompt loop and fullscreen surface respectively;
`wisp tui` opens the fullscreen surface by name and is an argv-only
command. The active
contract and negative controls are documented in
`docs/design/plain-cli-v0.md` and `crates/cli/tests/`. The registry's
current count is gated separately against the comparison document.

The trust column is equally load-bearing and was pinned the same way:
the listing fixture checked only that every entry carries a `trust=`
marker, so the *level* was free — a command dropped from `approval` to
`builtin` keeps its marker and the palette then tells an operator that
`/edit` needs no approval when the gate still asks. Exactly seven
commands are not `builtin`, at exactly these levels:
`compact`, `plugin`, `policy`, `restore` and `edit` are `approval`;
`docs` and `trust` are `project`
(`the_trust_levels_the_table_lists_are_assigned_to_the_right_commands`,
read from the rendered listing, so the fixture fails on a downgrade *and*
on a wrong level — collapsing `approval` into `project` misdescribes the
blast radius of three commands).

The last column is not decoration, and its membership is pinned: the
warned-about set is exactly the seven commands marked `yes` — `compact`,
`edit`, `plugin`, `policy`, `restore`, `trust`, `undo` — and no others
(`only_the_table_destructive_commands_are_warned_about`, which reads the
set out of the *rendered* listing rather than the registry's flags). The
listing fixture above only counted that the marker appears on *some*
entries, so downgrading `/edit` or `/undo` would have left every assertion
satisfied while the palette and `/help` stopped warning an operator about
a command that asks approval or rewrites a file. Membership is compared
as a set: the listing is grouped by category, so its order is
presentation, not contract.

The alias column is not decorative either, and the row for
`` `status` (`state`) `` is the one fixture never resolved: only `/h` was
pinned as an alias. `state` resolves on the **session** surface and is
**refused on argv** — a session command reached from a shell has no
session — and the refusal is a property of the surface rather than of the
alias, since `/status` is refused there too
(`the_state_alias_resolves_on_the_session_surface_only`).
| `plugin` | loadout | argv | — | `<action>` | approval | yes |
| `loadout` | loadout | session | — | `[default|coding]` | builtin | no |
| `tools` | tools | session | — | — | builtin | no |
| `help` (`h`) | navigation | both | `h` | — | builtin | no |
| `checkpoint` | navigation | session | — | `[name]` | builtin | no |
| `restore` | navigation | session | — | `<name>` | approval | yes |
| `compact` | navigation | session | — | — | approval | yes |
| `diff` | navigation | session | — | — | builtin | no |
| `undo` | navigation | session | — | — | builtin | yes |

`undo` reverts the view to before the last **user** line, view-only, with the
journal left as append-only truth. It is an index operation, so the one
existing `/undo` fixture used a single exchange and could not see a
misplaced cut: one line short and a dangling assistant reply survives with no
question to answer it, one line long and an earlier exchange is destroyed
with it, and both look like a working undo in a single-turn session. Three
exchanges are used instead, and the cut point is required to be the last
*user* line rather than the last line, so a system banner above the exchange
survives (`undo_removes_only_the_last_exchange`).
| `policy` | trust/policy | session | — | `[allow|ask|deny]` | approval | yes |
| `trust` | trust/policy | session | — | `[always|never|forget]` | project | yes |
| `docs` | coding | session | — | — | project | no |
| `edit` | coding | session | — | `<path> :: <old> :: <new>` | approval | yes |

`/edit` previews through `render_unified_diff`, the shared transport-neutral
formatter, which carries the change into an approval prompt and then into the
transcript — so an unbounded diff is an unbounded approval surface. It is
therefore capped at 200 body lines with three lines of context either side,
and a truncated diff says so rather than leaving a silently partial hunk
(`the_unified_diff_is_bounded_and_frames_the_change`, which also pins the
identical-input case and the common head/tail framing). Note the two
truncation notices use different units: this renderer counts **lines**, and
the CLI appends its own byte-count notice on top of the rendered text.

`/help` renders this same metadata, grouped by category, including the
argument hint, description, surface, trust marker, and destructive marker.
The palette is a compact projection of the session-visible subset.

## Command-palette state model

Typing `/` in an ordinary composer opens the palette — and only on an
**empty** composer, which is the half that was unasserted. The two fixtures
that type `/` submit a *line*, so they take the Enter branch and never
reach the keypress path that implements the rule; an implementation that
inserted the slash as text would have passed both. A `/` typed after text
is composer text — part of a path or a sentence — and the trigger reads
the composer rather than latching, so backspacing to empty re-arms it
(`a_slash_opens_the_palette_only_on_an_empty_composer`). The rule is
implemented in two places, the terminal session and `eve_web`'s
`SessionView::handle_key`; this fixture covers the shipped one, and the
web copy has no fixture of its own — worth knowing before that copy is
changed or deleted.

A pending tool approval owns the keyboard first, so `/` and other keys
cannot leak into palette filtering while an operator must answer `y` or
`n`. **The two copies of the rule disagreed on this half, and the library
one did not implement it at all.** `eve_web`'s `SessionView::handle_key`
checked the palette and the composer and nothing else, so a slash typed
while an approval was pending opened the palette and started filtering the
command being approved. The shipped terminal never showed it — the session
layer consumes the key first — so this was a trap in public API rather
than a live defect; the library now swallows keys while an approval is
pending, which is the view's share of the rule (what `y` and `n` mean
stays the session's business)
(`a_slash_opens_the_palette_only_when_no_approval_owns_the_keyboard`,
which also pins the trigger itself on this side).

Palette state is deliberately small and deterministic:

- **catalog:** an immutable, canonically ordered projection of commands
  available in the current session; argv-only commands are absent. The
  ordering is load-bearing rather than cosmetic: the palette filters this
  list without reordering it and `Up`/`Down` walk the filtered rows by
  index, so without the canonical sort the row under a given key press
  depends on spec-map iteration order and the same session could present
  its commands differently between opens. Membership was asserted; the
  order was not, so removing the sort passed every fixture
  (`the_session_catalog_is_in_canonical_order`);
- **open:** closed by default; opening clears query and selection. A
  closed palette ignores every key, so nothing accumulates in a query
  nobody can see — which is why the `open` check gates all of
  `handle_key` rather than each arm. Escape clears without dispatching
  and leaves nothing stale for the next open
  (`a_closed_palette_swallows_keys_and_opening_clears_what_was_there`); the
  two together mean a palette is either closed-and-inert or open-and-empty,
  with no third state carrying text across.
- **query:** ordinary UTF-8 text owned by the palette while open;
- **selection:** a bounded index into the current filtered projection, or
  no selection when no row matches;
- **dispatch result:** `Updated`, `Ignored`, `Close`, or a slash line for
  the existing `ChatSession` resolver.

Filtering is case-insensitive. The first query token is matched against
the command name, summary, and category. An exact command-name token wins
before substring matching, so `/trust never` cannot drift to a row merely
because another row mentions trust in its summary.

`filtered` had no caller in any fixture in the workspace, so all of this
was unenforced; the query also reaches it only through `handle_key`,
since it is not settable, and the fixture types it in rather than poking
the field (`palette_filter_is_case_insensitive_and_an_exact_name_outranks_a_mention`).
The precedence rule is the one with teeth — the failure is a row that merely
*mentions* the word outranking the command actually named, and Enter then
dispatches somewhere the operator did not ask for — so the decoy is built to
lose on every axis but one: it shares the real command's `trust/policy`
category *and* mentions trust in its summary, leaving the exact name as the
only thing that can separate them. Case-insensitivity and the first-token rule
are pinned alongside it, including that a no-match query selects nothing, so
Enter cannot dispatch a guess and the stable unknown error still reaches the
host resolver.

Which line reaches the resolver is the palette's whole contract, and none of
it had a fixture (`enter_preserves_or_canonicalizes_by_whats_typed_and_selection_wraps`).
The two branches are wrong in opposite directions, which is why both are
pinned: always preserving sends `/pol` to the resolver, which reports an
unknown command for the row the operator had actually highlighted; always
canonicalizing silently drops the arguments, so `/policy always` runs
`/policy` with no argument. The no-match branch is what keeps the stable
unknown error reachable at all. Wrapping is checked with a two-row
projection and four presses, because clamping would stop on the last row
and wrapping returns to the first.

- `Up` and `Down` wrap within the filtered rows and never index past the
  current projection.
- `Enter` dispatches one line and closes the palette.
- `Escape` closes and clears without dispatching.
- Backspace edits the query and resets selection to the first row.
- Control/Alt chords and keys not claimed by the palette are ignored by
  it and remain available to the host.

The composer remains visible under the palette. The selected row exposes
its argument hint, category, surface, trust marker, and destructive marker
so an argument-taking, cross-surface, or potentially destructive command is
informative before execution. Markers do not auto-approve or auto-deny:
the existing approval policy remains authoritative.

## Web workbench state model (retired)

Historical: the web client was a projection, not a second dispatcher, until
the workbench retirement removed it (`docs/design/web-retirement.md`).
The daemon owned
one `ChatSession` per local session root and serializes commands onto it.
The session list reads four fields per session *without* building the
transcript and tool projections — the list route used to clone every line
of every session on every poll to read an id and a status. A session a turn
owns is reported as `busy` rather than read or hidden: omitted from the
list it is indistinguishable from data loss, while failing the whole call
would make one running turn erase every other session from the tab bar. Busy
says only what is knowable, so it carries no high-water mark — reading one
needs the lock the turn holds — and a poisoned lock is a defect that must
not degrade into a plausible-looking busy row
(`the_list_reports_a_busy_session_without_hiding_it`).
The browser receives bounded JSON projections for session state, replay
events, approvals, and tool status. The `/diff` report is bounded too: it carries at most the first two
divergent pairs, while `view_lines` and `journal_turns` keep the true totals
so a client still learns the scale of a divergence it is not shown in full
(`a_diff_reports_at_most_two_divergent_pairs` — the bound was unenforced
before, because every existing fixture diverges at most once, which is
inside any cap). The pairs are the *first* two in index order rather than a
sample, so a run of divergence is cut short rather than thinned.

Session state is bounded: the transcript
is the *tail* of the view's lines, at most `MAX_TRANSCRIPT_LINES`, with a
flag saying when it is a window, because the view grows without limit and the
page used to clone and re-serialize all of it on every poll. Keeping the
oldest lines and dropping the newest would leave a client looking at a window
that still claims to be current, so the fixture asserts the boundary against
the view itself rather than against a count of what it pushed
(`the_transcript_window_keeps_the_tail_and_says_so`). `GET /api/v1/events` reads the
canonical journal through `frontend`; it never synthesizes a second
event log. Two route contracts are pinned that a sweep of the route table
showed nothing was requesting
(`health_needs_no_session_and_cancel_is_accepted_asynchronously`):
`/api/v1/health` is the only route that answers without touching session
state, so it is what a supervisor's liveness probe depends on — and it is
also the route a refactor is most likely to drop or shadow, because nothing
called it. `POST /api/v1/cancel` answers **202**, not 200: the cancellation is
accepted and in flight, and the stream settles later, so a 200 would tell a
client the turn was already over. The local HTTP listener binds only to `127.0.0.1`, caps
request bodies, and returns explicit JSON errors.

The caps are measured per-source, not just asserted, because they fail in
two different shapes and a fixture that expects only one misses the other
(`an_oversized_request_line_is_refused_and_a_normal_request_still_answers`).
An unbounded *read* — a peer still streaming a huge request line — is
refused by resetting the connection rather than drained, because the
server is single-threaded and one peer reading to EOF would occupy the
only worker while every other local client waits. A header block past the
32-line cap, or a body past 64 KiB by declared length, arrives complete
and is answered with a status instead. The ordinary request still answers
on the same listener, so the caps bound hostile input without breaking
normal use.

The bind address was asserted rather than assumed (historical test
`the_workbench_listener_binds_loopback_only`, retired with the workbench).
It read `local_addr` off the listener the workbench returned, so it
observed the socket that would actually serve instead of trusting a
constant. Binding `0.0.0.0` would expose every local session root and the
daemon's whole command surface to the network, and from inside the process
that is invisible. The port the workbench reported was checked against the
one bound, since the caller kept the listener and a mismatch would point a
browser at a socket nothing was serving. Browser state had to
converge after reload because the journal and session watermark remain
authoritative.

Convergence is measured through the transport rather than assumed
(`replay_forwards_the_cursor_and_the_watermark_so_a_reload_converges`):
a service records the cursor it is handed. A cursorless reload must reach
it as *no cursor at all*, so the journal replays from the beginning —
a transport that fabricated one would return a page missing exactly the
history a reload is asking for. A real cursor must arrive as that number,
not as `None`, or a resume becomes a disguised full replay. And a bad
cursor is refused with a 400 rather than laundered: the source records
that this once happened, which both hid a client typo and returned a
page nobody asked for. The page carries `high_water`, so a client
resumes from where the journal ends rather than from what it rendered.

A turn may be delivered as it happens: `POST /api/v1/prompt` with
`Accept: text/event-stream` answers the same write as an event
stream, and every other client still gets the bounded JSON receipt.
The stream carries the session view's projection — the journal is
still the only authoritative record, and the stream's terminal frame
names the durable mark — so this adds a delivery mode, not a second
source of truth. Framing, bounds, and the refusals that keep their
ordinary status codes are in `docs/design/web-depth-v0.md` (clause
2c).

The first web slice is intentionally small: a session list, live
transcript projection, prompt submission, approval/cancel actions, and
replay pagination. PTY/command attachment and multi-session mission
control are follow-up work over the same service contract, not a parallel
runtime.

## Transport contract and deterministic evidence

### Reading the supplied reference

The supplied screenshot is a wide, dark terminal running Wisp. Its useful
interaction ideas are structural rather than cosmetic: conversation stays
in one chronological transcript; system notices use quiet role labels;
provider failure is explicit and recoverable; trust, loadout, provider,
policy, and phase remain visible in one dense status line — absent
fields are *absent*, not rendered as `provider=` with nothing after it,
and the hints ride at the end behind one `·`, with no leading separator
when there is nothing in front of them; the composer
stays anchored at the bottom; and terminal chrome remains outside Wisp's
own drawing. Its large empty middle, undifferentiated text rhythm, and
bottom-edge crowding are reference weaknesses, not targets.

Wisp borrows the information hierarchy only. The shipped design adds a
bounded activity strip, explicit command/help surfaces, bordered palette,
diff, and composer regions, and a recoverable-error banner so state is
scannable without treating the screenshot as an asset. No pixels,
trademark, proprietary glyph set, or copied source are reproduced.

### Wisp's original visual language

Wisp uses a compact terminal language: plain role-tagged transcript lines,
a bounded tool-activity strip, a bordered diff, a single explicit approval
question, recoverable error/cancellation banners, a persistent
loadout/provider/model/trust/policy/phase status line, and a persistent
composer. That status line is rendered by one method used by the page, both
web projections and `/status`, and **it had no fixture at all** — every
status assertion in the tree read the fields off the snapshot, so the
rendering was untested. Dropping the empty-field filter would have put
`provider= model=` into all four surfaces with nothing failing, which is
the opposite of dense
(`the_status_line_is_dense_and_puts_hints_last`, which pins the rendered
string — the order is part of the claim, since anything scraping the line
reads it as a sequence). State arrives through `ChatView`'s existing plain view-model
methods; styling and layout do not create a second event path.

Deterministic web/headless tests cover the same state transitions:
empty, streaming, tool, approval, recoverable error, help, diff, replay
pagination, and approval actions. Keyboard-oriented tests remain as
compatibility coverage while the former TUI is removed, but they are not a
supported product gate. The web crate's JSON escaping, request bounds,
loopback binding, and durable replay tests are the current frontend
contract. No timing, terminal probing, network provider, or user-file
input is involved.

## Default coding loadout and local plugin lifecycle

### Default loadout

`default` and `coding` are aliases of the existing
`dist/loadout/default.json` ABI-v0 bundle. The curated runtime members
are `core`, `provider`, `skills`, `fs`, `bash`, and `git`; the terminal
surface is not a loadout member, because it draws through `cli`
rather than a bundle member. Together
they expose the dependable local primitives for session/provider work,
project documents, filesystem read/write/edit, shell, and git. Optional
plugins are not part of this curated bundle and remain off unless the
operator explicitly enables and allows them.

The bundle is strictly preflighted: exact bundle/ABI, exact expected
members, linked-crate identity, tool descriptors, contribution names,
absolute executable paths, and checksums are known before the first
child starts. Activation uses the existing `Registry`, `ToolCatalog`,
`Supervisor`, provider schema adapter, `ToolExecutor`, and approval policy.
There is no plugin-specific runtime path.

### Local catalog versus runtime activation

The command catalog and `pluginapi::registry::Registry` have
different jobs. The former describes operator-facing commands. The latter
owns runtime plugin IDs and tool/provider/hook contributions. The local
plugin lifecycle bridges them without merging their contracts.

For a user-configured local plugin directory:

```text
discover manifests (read-only)
          │
          ▼
 list/status installed + enabled + ABI/static descriptor facts
          │
 explicit enable ── checks user allowlist before state mutation
          │
          ▼
 startup: installed + enabled + user-allowlisted + static ABI-v0
          │
          ▼
 complete registry/catalog preflight before first subprocess
          │
          ▼
 transactional activation; reverse-order rollback on any failure
```

Discovery is inert: missing directories stay missing, invalid or legacy
metadata remains listable with a diagnostic status, and list/status never
execute plugin code. A normal empty allowlist is the off state. The
`plugin enable` CLI checks that the target is user-allowlisted before it
edits lifecycle state. Project/session configuration cannot grant this
user-layer permission.

A discovered manifest becomes eligible only when it is installed, enabled,
present in the user allowlist, and carries the existing static ABI-v0
runtime contract (protocol, contributions, tool descriptors, and bounded
arguments). Startup converts those descriptors into the existing
`PluginManifest` and `ToolCatalog`; it does not add a protocol version or
wire shape. All bundled and local members are preflighted together, so
cross-member ID or contribution collisions fail before the first spawn.
Activation then commits through the existing registry/supervisor. A later
stage, activation, or catalog failure unregisters committed IDs in reverse
order, reports the members it rolled back, and shuts down every spawned
child. Enable/disable changes apply to the next session; there is no hot
reload in v0.

Lifecycle diagnostics name the member and the lifecycle stage
(`local plugin "<member>" stage=<stage>: …`) across store verbs, crash
recovery, contribution discovery, transactional activation, supervised
calls, and the supervision restart budget. A failed handshake or call
carries the bounded stderr tail excerpt (the newest 512 bytes of the
64 KiB ring, flattened to one line), and a failed supervised call
journals the same diagnostic as its settle reason, so replay, export,
and follow-up model requests agree with the operator's error. Fixture
plugins cover install, approval, contribution discovery, crash, restart,
update, rollback, removal, and failed handshake while supervision bounds
and local-only distribution stay unchanged. [Lifecycle diagnostics](plugin-loadout-v0.md#lifecycle-diagnostics-as-shipped)

Project trust and plugin allowlisting are separate controls. Project trust
is about repository-local content; the user plugin allowlist authorizes a
particular installed copy to start. Neither is containment.

The effective-composition view and local profiles sit on top of that
bridge without adding a protocol path. `wisp plugin loadout` reports
source, trust, capabilities, compatibility, excluded reasons, and
deterministic conflicts for the selected members; `/loadout` carries the
same explanation lines into the session. `wisp plugin loadout preview
<file>` and `activate <file>` select a subset of the bundled members and
a sorted list of local plugins from a bounded JSON profile file, refuse
any conflict or trust gap before disk mutation, and commit the candidate
with an exclusive temp file, `0600` creation, sync, and atomic rename.
No child starts during report, preview, or activation; the next session
runs the existing all-in-memory preflight and transactional activation.
The active catalog survives a refused update, and the journal format is
untouched so earlier journals replay unchanged. [Effective loadout and
local profiles](plugin-loadout-v0.md#effective-loadout-and-local-profiles-as-shipped)

## Safety boundary

**A subprocess plugin runs with ambient user authority. It is not sandboxed.**
It inherits the user's environment, filesystem, network
reachability, and user id. Manifest checksums establish copy integrity;
ABI descriptors and conformance establish protocol behavior. None of
those facts establishes safety, certification, or isolation.

The command platform adds visibility and lifecycle checks, not a new
security boundary. Trust/destructive labels are explanatory. Tool
execution still passes through the existing durable approval policy,
session grants, executor, supervisor, and journal. `--sandbox` options
govern Wisp's own configured tool operations where supported; they do not
confine plugin subprocesses. Run untrusted plugins or repositories in an
external container, VM, or equivalent operating-system boundary.

## Conceptual comparison: Pi, Codex, and Grok

This comparison records interaction ideas, not copied implementation:

| Reference | Pattern considered | What Wisp borrows | What Wisp does differently |
|---|---|---|---|
| Pi | command-first discoverability, small trusted core, explicit project trust, composable primitives | `/` as an entry point, a compact command vocabulary, and project-trust composition | Wisp keeps a frozen subprocess ABI-v0, durable journal/replay, typed command IDs, and a session-owned web/RPC projection; it does not add in-process extension loading |
| Codex | dense terminal status, slash-command discoverability, streamed activity, diff and approval presentation | legible metadata, bounded activity/status regions, and approval-first interaction | Wisp keeps its own transcript/event/journal semantics and executable policy; visual treatment and state transitions are independently designed and golden-tested |
| xAI/Grok harnesses | provider interchangeability and model-centric command/status presentation | the idea that provider choice is configuration rather than a separate product runtime | Wisp's command vocabulary is vendor-neutral and routes effects through its existing provider matrix, durable loop, and tool catalog; no model-specific command protocol is added |

The design is based on interaction concepts and verified local behavior.
No proprietary code or asset is vendored, transcribed, or required at
runtime. Wisp's license decision (roadmap EVE-81) must be settled before
copying upstream implementation beyond ideas; it is not a prerequisite for
this original design.

## Remote marketplace follow-up boundary

The current product is local-only. A future remote marketplace is a
possible later design direction, not a promised roadmap row and not
current functionality. Any eventual proposal would require separate owner
authorization and a new threat/provenance/licensing design before code.
At minimum it would need signed immutable artifacts, explicit source
provenance, operator-controlled trust and version policy, revocation and
rollback semantics, availability/offline behavior, supply-chain response,
and an explicit opt-in boundary.

Until that separate design is approved, Wisp ships no hosted registry,
central index, upload service, silent auto-update, remote execution, or
network distribution. Explicitly requested local paths and bundles remain
operator-controlled installation inputs, not marketplace services. The
local manifest catalog is the only discovery mechanism in this slice.

## Contract-to-evidence map

| Contract | Executable or documentary evidence |
|---|---|
| One typed argv/session vocabulary and stable errors | `crates/cli/tests/command_registry.rs`; unit tests in `crates/cli/src/command_registry.rs` |
| Session/headless help metadata parity | `headless_and_palette_help_share_typed_metadata` in `crates/cli/src/session.rs` |
| Palette state and exact-first-token filtering | `crates/frontend/src/view.rs` and CLI/session tests |
| Approval owns keyboard priority | `pending_approval_keeps_keyboard_priority_over_an_open_palette` in `crates/cli/src/session.rs` |
| Projection parity and durable replay (the retired web half moved to frontend) | `crates/frontend/tests/projection_parity.rs` and `crates/frontend/tests/palette.rs`; the `crates/wisp-web` tests and `crates/cli` web adapter were retired per `docs/design/web-retirement.md` |
| Inert discovery, allowlisting, ABI-v0 validation, shared activation, rollback | `crates/cli/tests/local_plugins.rs` and `crates/install/tests/install.rs` |
| Effective loadout explanation, deterministic conflicts, local profile preview/atomic activation, replay after update | `crates/cli/tests/local_plugins.rs` and `crates/cli/src/loadout.rs` unit tests |
| Default six-member loadout through the production path | `crates/m0/tests/loadout_gate.rs`, `crates/cli/tests/coding_session.rs`, and `dist/loadout/default.json` |
| Exact community facts and honest safety wording | `crates/community/tests/guide.rs` and `docs/community/plugin-guide.md` |
| Workspace quality, negative gates, and MSRV | `scripts/verify.sh` and `scripts/test-gates.sh` |
