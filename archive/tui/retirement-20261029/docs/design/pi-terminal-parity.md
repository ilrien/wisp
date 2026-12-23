# Pi-to-Wisp terminal migration essentials

## Status, scope, and evidence baseline

This is a **comparison and target blueprint, not an implementation claim**.
It covers seven migration-essential workflows, not every Pi feature. Wisp
source baseline: `52172dac` (including the searchable in-session `/model`
picker). Reference: installed `@earendil-works/pi-coding-agent` **1.0.4**,
whose `package.json` and documentation were read locally. Pi behavior below
is **documented behavior**, not a claim that live Pi interactions were tested.
Wisp observations are source-backed, not a new interactive acceptance test.

Product decisions from the user:

- Preserve **Pi habits**, not pixel-perfect appearance or TypeScript internals.
- Wisp is a Rust plugin platform. The host supplies mechanisms; the default
  loadout supplies capabilities. Today's built-in handlers are not proof that
  this architectural target has already been reached.
- Cut `wisp web` and the browser workbench. They **still existed at the
  source baseline above**; removal has since **shipped** per
  `docs/design/web-retirement.md` (argv notice in `c47375e2`, crate and
  adapter removal in `ecdff597`). Browser automation may remain a plugin
  capability; it does not require a browser-based Wisp UI. Nothing else
  in this map changed: the seven verdicts below are parity work that
  remains, independent of the shipped retirement.
- Preserve the frozen subprocess ABI v0, durable journal, offline-first local
  builds, explicit trust/allowlisting, and honest ambient-authority wording.
  No in-process TypeScript compatibility layer, hosted distribution, network
  plugin registry, or automatic import/rewrite of Pi user data is proposed.

### Source key

Pi references resolve under the installed package documentation root:
`/home/dev/.npm-global/lib/node_modules/@earendil-works/pi-coding-agent/docs`.
Section names below make the references usable without that machine path.
No upstream source or assets were copied.

| Key | Pi documentation and relevant sections |
|---|---|
| P1 | `usage.md`: Enter a prompt; Change direction; Change the model or settings; Continue or start over |
| P2 | `models.md`: Authenticate; Select a model; Troubleshooting |
| P3 | `keybindings.md`: Input and selection; Application; Sessions; Models and Thinking; Display and Message Queue |
| P4 | `slash-commands.md`: Models and settings; Sessions and context; Commands added by resources |
| P5 | `sessions.md`: Continue or switch sessions; Choose how to branch; Control session storage |
| P6 | `extensions.md`: Choose an integration point; Respect the runtime lifecycle; UI and modes; Errors and cleanup |
| P7 | `packages.md`: Install and manage packages; Select package resources; Understand scope and identity |
| P8 | `skills.md`: Understand how skills load; Add it to Pi |

Wisp path/line anchors below refer to the stated baseline; named functions and
sections remain the lookup authority if later edits move line numbers.

## Seven-workflow migration map

Verdicts: **partial** means useful functionality exists but established Pi
habits fail; **different** means a similarly named feature has materially
different semantics. None of these verdicts means a proposed fix has shipped.

| Workflow | Pi habit (evidence) | Wisp shipped behavior (evidence) | Verdict / migration gap | Target interaction |
|---|---|---|---|---|
| Startup | Run `pi` in the project; project context and sessions are scoped by working directory. Provider login and model selection are available in-session (P1, P2, P5). | Bare `wisp` enters `run_tui`; default session root is `.wisp-chat`. `discover_live` selects exactly one configured provider and refuses ambiguity/partial failure. `apply_startup_model` recalls a project model and sometimes prompts before the TUI; first startup silently remembers the first cached model. See `crates/cli/src/main.rs:1901` (`select_live_provider`), `:1940` (`apply_startup_model`), `:1990` (`discover_live`), `:2078` (`run_tui`). | **Partial.** Familiar terminal entry exists, but multiple configured providers can prevent entry; the pre-TUI typed-ID prompt is not a unified picker. Credential resolution can refresh expired OAuth, so startup as a whole must not be described as network-free. | Enter the terminal with explicit provider/loadout/session status. Reuse one model-selection interaction; do not require deleting another provider's configuration to enter. Keep cached selection usable without catalog refresh. Handle unavailable credentials visibly, never silently switch to an unrelated provider or echo. |
| Provider/model picking | `/model` or Ctrl+L searches models with usable provider auth. Ctrl+P cycles; Ctrl+S explicitly saves a startup default. Session model changes do not rewrite new-session defaults (P2, P3). `/login` is in-session (P4). | `/model` (and the Ctrl+L chord) opens a searchable arrow/Enter/Esc picker over every provider whose credentials **resolve** plus the live provider's cached catalog, current pair first (T07, `547f366c`): a (provider, id) pair is the row's identity, a typed token that names the selected row dispatches that row's provider, an unusable credential takes its provider out of the picker, a missing cache posts guidance instead of an empty picker, and discovery reads only cache files. It marks the current model, preserves explicit `/model <id>`, and switching also updates project startup memory. `tui_input_key` maps Ctrl+L to the picker's chord (T06, `87a020a0`), which opens the same picker the bare `/model` opens from one shared `open_model_picker`; Ctrl+P/S remain unmapped. `login`/`logout` are argv-only in `command_registry.rs`. See `crates/cli/src/session.rs:6266` (`cmd_model`), `crates/frontend/src/view.rs` (`open_models`), `crates/cli/src/main.rs` (`tui_input_key`). | **Partial.** A real picker shipped, Ctrl+L reaches it, and the catalog is auth-aware across providers; atomic switch semantics, cancel/failure preservation of the old pair, the remaining shortcuts, explicit save-versus-session semantics, and in-session auth remain gaps. | One auth-aware cached provider/model catalog; `/model` and Ctrl+L open the same picker. Cancel changes nothing. Distinguish current-session selection from explicit default saving. Provider contributions supply auth/catalog capabilities; the host owns focus, selection state, validation, and lifecycle. |
| Composer/shortcuts | Enter submits; Shift+Enter adds a line; Ctrl+G external editor; Tab completes; Up/Down edit/history; Ctrl+C first clears and only then exits. Scoped selector keys take precedence (P1, P3). | Character insertion, UTF-8 caret movement, and backspace exist. `tui_input_key` maps a shifted Enter to the named `InputKey::ShiftEnter` before the plain-Enter branch, and `SessionView::handle_key` inserts the newline at the caret (T05, `231d0ff3`); Tab maps to the completion key (`crates/cli/src/tui.rs`) and the session accepts the candidate the popup picked (T15, `39013fc4`); Ctrl+G remains unmapped. Up/Down now browse a bounded composer history with a stashed draft and no longer scroll the transcript — `kk`/`jj`/`gg`/`GG`, PageUp/PageDown, Home/End and the wheel do — and Home/End are transcript boundaries, not composer edges. `ChatSession::handle_key` treats Ctrl+C/D as quit, and Escape is routed by active-turn/modal/idle state (T04, `dff74d49`). See `main.rs` (`tui_input_key`, `tui_step`), `wisp-frontend/src/view.rs` (`handle_key`, `insert_newline`, `recall_up`/`recall_down`), `session.rs` (`handle_input_with_pump`, `push_history` call site). | **Partial.** Shift+Enter newlines, Up/Down history-recall and Tab completion are shipped; Ctrl+G external editing is not. Double-letter transcript navigation shares the composer, and muscle-memory keys that remain unmapped still fall through to the transcript. | Named, configurable actions with context precedence: approval/modal > editor/application; Shift+Enter newline, history navigation, Tab completion, and external-editor support. Ctrl+C must not unexpectedly exit with a nonempty draft. Preserve drafts when overlays close. |
| Command discovery | `/` searches built-ins plus extension, prompt-template, and skill commands; menu reflects loaded resources. `/reload` updates resource discovery (P1, P4, P6, P8). | An empty-composer `/` opens a command palette from `CommandRegistry`. Filtering/dispatch use typed built-in metadata. `ChatSession::open` projects the registry's session-visible surface into `PaletteCommand` records via `session_specs()` (`crates/cli/src/command_registry.rs`); the help overlay reads `help_entries()` separately. `wisp-commands` is an ordinary `[dependencies]` entry of `wisp-cli` (`crates/cli/Cargo.toml`) and is imported by production code (`crates/cli/src/command_contrib.rs`), so the parser is linked; what is missing is a reachable contribution path, not a manifest dependency. See `command_registry.rs` (`resolve_session`, `session_specs`, `help_entries`), `wisp-frontend/src/view.rs:125` (`filtered`). | **Partial.** Built-in discovery works; plugin/resource-contributed command discovery and reload parity are not established. | A single discoverable vocabulary for enabled loadout contributions and minimal host control commands; stable collision diagnostics, hints, and trust markers. Resource discovery is read-only; never execute project content just to list it. Any reload capability needs a lifecycle design, not an assumed ABI-v0 feature. |
| Streaming/cancel | Streaming transcript remains interactive; Escape aborts. Enter steers after the current response/tool batch, Alt+Enter queues follow-up, and queued messages can return to the editor (P1, P3). | `submit` streams fragments and redraws via a callback (`crates/cli/src/turn.rs`, `stream_turn_with_tools`). The terminal calls it synchronously through `handle_key`; `run_tui` returns to `event::read` only after that call. Transport cancellation tokens exist, but that does not prove terminal Escape can reach them during a blocked submit. Idle Escape outside a modal exits (`crates/cli/src/main.rs`, `tui_step`). | **Partial, high-impact.** Streaming output works; concurrent terminal input/abort and steering/follow-up habits do not follow from a transport cancel API. | Separate input/render processing from turn execution while keeping one durable runtime writer. Escape cancels active work, Esc in a modal closes it, and idle exit is explicit. Queue steering/follow-up with deterministic consumption and recoverable drafts. Settle cancellation once without replaying unknown side effects. |
| Session resume | `/resume` searches and switches saved sessions; `pi --continue` resumes the latest for the directory; `/new`, `/name`, `/session` orient the user. Tree/fork are distinct from resume (P4, P5). | `cmd_resume` clears/rebuilds **the current root's** view from its journal, resets pending chain state, and reports recovered records (`session.rs:5159`). Dispatch does not open another-session picker. Reopen restores durable state, and argv `list`/`resume --headless` exist; these are not interactive session switching. | **Different.** `/resume` has a familiar name but different meaning. Durability is valuable, yet switching sessions is missing from that handler. | `/resume` opens a project-scoped searchable session picker; cancel preserves the active session. Switching replaces session-bound resources safely. Give journal reconciliation a distinct explicit operation. Add continuation/name/session-info habits in bounded follow-ups; branch navigation is a separate optional design. |
| Plugin/loadout discovery | User/project extensions can register tools, commands, providers, shortcuts, and UI; skills advertise metadata lazily. Packages group resources; trust precedes project loading (P6–P8). | Default/coding activate the same six-member bundle; local plugins require installed + enabled + user-allowlisted static ABI-v0 descriptors, with preflight and rollback. See `crates/cli/src/loadout.rs:335` (`preflight`), `:689` (`activate_with_local_plugins`), `session.rs:2239`, `dist/loadout/default.json`, and `docs/design/plugin-loadout-v0.md` (Key Decisions). Runtime capabilities compose, but many operator handlers still live in `ChatSession`. No hot reload is promised by v0. | **Partial, intentional execution difference.** Subprocess loadouts are not Pi's in-process extension API; tools alone do not supply command/shortcut/provider/UI contribution parity. | Show the active loadout, enabled/disabled resources, provenance and refusals at startup and discovery. Use host-owned rendering/input/lifecycle mechanisms for contributed features. Preserve subprocess ABI and ambient-authority honesty; plan any new contribution mechanism separately before migration. No npm/git fetching or TypeScript auto-loading for familiarity alone. |

## Architectural interpretation (not the ownership design)

[The loadout direction](plugin-loadout-v0.md) already supports the user's
platform intent. This map does **not** conclude that Wisp currently has no
built-ins: registry entries, provider discovery, and feature handlers are
compiled into `wisp-cli`. The next ownership-blueprint item must classify them
before deciding what moves to plugins. A shared renderer or cancel controller
is a host mechanism; a shell/browser tool or provider adapter is a capability.
Familiar command names do not authorize changing the ABI or bypassing policy.

The [older command platform](pi-command-platform-v0.md) and [roadmap](../roadmap.md)
used to contain web-support language; both were reconciled as historical
in the shipped web-retirement pass. Current code determines the shipped
column above. The retirement itself is done (`docs/design/web-retirement.md`);
this map tracks only the remaining parity work.

## Prioritized, bounded follow-ups

These are proposals, **not automatically enqueued implementation work**. Each
row is one seam-sized task with its own acceptance test. Large rows should be
split further after the ownership design, not implemented as a wrapper goal.

| Priority / ID | Focused task | Acceptance evidence / dependency |
|---|---|---|
| P0 / T01 | Classify host mechanisms versus loadout capabilities. | Ownership document maps all seven workflows and names compiled-in responsibilities; preserve ABI v0. Already a separate confirmed design item. |
| P0 / T02 | ~~Inventory and stage web-workbench retirement.~~ **Shipped.** | Source-backed retained/removed inventory, gate-green removal sequence, browser automation distinguished from UI. Landed as `c47375e2` (steps 1–2) and `ecdff597` (steps 3–7) per `docs/design/web-retirement.md`. |
| P0 / T03 | Add terminal turn-execution/input separation. | Deterministic fake blocked-stream test proves input reaches cancellation while fragments render; one terminal settlement and no replay. Build on the existing cancel seam; do not create a second agent runtime. |
| P0 / T04 | Route Escape by active-turn/modal/idle state. | Key-event fixtures prove active-turn cancel, modal close, and non-accidental idle exit; depends on T03 for live abort. |
| P1 / T05 | ~~Normalize composer newline/history key actions.~~ **Shipped.** | Landed as `231d0ff3`: `shift_enter_inserts_a_newline_and_never_submits` (driven through `tui_step` with a real shifted-Enter `KeyEvent`), `up_and_down_browse_history_without_scrolling_the_transcript`, and `a_draft_survives_closing_the_palette_with_escape` prove the three clauses; `a_shift_enter_newline_draws_on_its_own_composer_row` and `a_clipped_multiline_draft_keeps_its_line_breaks` pin the frame, and `/hotkeys` names the new bindings. Named actions (`InputKey::ShiftEnter`, history recall) introduced without migrating the remaining shortcuts. |
| P1 / T06 | ~~Bind Ctrl+L to the existing model picker.~~ **Shipped.** | Landed as `87a020a0`: `ctrl_l_reaches_the_identical_picker_state_as_the_slash_line` drives a real `KeyEvent(Char('l'), CONTROL)` through `tui_step` and compares the picker field for field (entries, order, selection, empty query) against the `/model`-opened one, then selects a row through the same resolver; `cancelling_the_chord_opened_picker_changes_nothing` asserts Escape leaves the transcript byte-identical with the live pair, remembered default, and draft untouched. Both paths share one `open_model_picker`, so the states cannot drift. |
| P1 / T07 | ~~Expose an auth-aware multi-provider cached selection model.~~ **Shipped.** | Landed as `547f366c`: `duplicate_model_ids_dispatch_the_row_under_the_caret` (same id on two providers is two rows; the row under the caret dispatches, failing against the old bare-id dispatch), `an_unusable_credential_keeps_its_provider_out_of_the_catalog` (blank-key provider drops out; typed form still refuses with `wisp login`), `a_missing_cache_guides_instead_of_opening_an_empty_picker`, and `discovery_reads_the_cache_and_fetches_nothing` (live provider points at a listener that fails if anything connects). Ownership stays host-side: no plugin-supplied catalog path. |
| P1 / T08 | Apply provider/model switching through the durable session seam. | Switching changes the next request's provider and model; cancel/failure leaves the old pair intact; resume restores recorded choice. Depends on T07. |
| P1 / T09 | Separate session choice from saved model default. | Session-only switching does not alter a new session's default; explicit save does; stale/missing defaults are visible. Follow Pi's explicit-save habit rather than automatic overwrite. |
| P1 / T10 | Inventory saved project sessions for a picker. | Read-only scratch fixtures expose stable IDs, paths and names without opening writable journals. No picker UI yet. |
| P1 / T11 | Implement interactive resume picking and safe replacement. | Search/select/cancel fixture; cancellation preserves active session; chosen session owns its resources; failures retain a usable old session. Depends on T10 and ownership lifecycle design. |
| P2 / T12 | Define dynamic command-contribution discovery contract. | Design specifies namespace/collision/surface/trust/disable semantics and ABI compatibility; no hidden assumption that unused `wisp-commands` is wired. Ownership design first. |
| P2 / T13 | Add startup resource/loadout diagnostics. | Deterministic startup projection lists enabled resources and explains unavailable ones without executing inert discoveries or exposing secrets. |
| P2 / T14 | Add steering/follow-up queue state. | **Shipped.** The draft is separated from the execution: what the operator types while a run works is visible in the composer while they type it, and `Enter` hands it to a bounded queue. The queue refuses a message past its bound and hands the draft back, and a cancelled turn hands the queued messages back to the composer, joined with a blank line and ahead of what is already there. **A message written during a run belongs to that run**: when the turn can carry it — a follow-up chain is alive, so the turn still has a model request to come — the message rides that request and the model sees it mid-turn, which is steering; the message is journalled as the user note it is, so the transcript, the journal and the provider's conversation agree. A turn that ends without carrying it leaves the message queued for the next turn, which is the follow-up. **The recall** (`Alt+Up`, the reference implementation's `app.message.dequeue`) hands the queued messages back to the composer so they can be edited and sent again, and it does *not* stop the run: cancelling is `Esc`'s job, and a chord that quietly ended the work would be a worse surprise than the one it replaces. The queue's line names the chord, because the moment the operator needs it is the moment they queued something. The state fixtures are `what_the_operator_types_during_a_run_is_in_the_composer`, `a_message_written_during_a_run_waits_for_it_and_runs_after`, `a_message_written_during_a_run_reaches_the_running_turn`, `the_queue_is_bounded_and_a_refused_message_comes_back`, `a_cancelled_turn_hands_the_queued_messages_back` and `the_recall_chord_hands_the_queued_messages_back_without_stopping_the_run`. **The queue is visible too.** The fullscreen surface carries a row above the composer for the messages waiting for the turn: how many, the chord that takes them back, and the newest one's first line. The row is **view state, not journal state** — the journal records what was said, not what is pending — and it is **terminal-only**, because the line surface's piped bytes are a contract and a queue is not part of the conversation. The frame is `crates/tuilib/tests/golden/queued.snap`, the layout's own fixture is `the_queued_row_sits_directly_above_the_composer`, and the session's is `the_queued_messages_are_visible_in_the_view`. |
| P2 / T15 | ~~Add Tab completion through a read-only resolver.~~ **Shipped.** | Landed as `39013fc4`: the fullscreen surface's completion list under the caret, plus the plain surface's path completion, backed by a read-only resolver (`crates/cli/src/complete.rs`) that ranks candidates by fit, says what each candidate is, and reads a directory and the registry's command names without running a provider or a tool. The resolver's own fixtures cover the ranking, the per-candidate detail and the empty result; `crates/frontend/tests/completion_popup.rs` pins the popup's shape and the draft span it replaces. |
| P2 / T16 | Add external-editor roundtrip. | Injected editor fixture proves changed text returns to draft, failure preserves draft, and terminal restoration; no editor launch in unit tests. |
| P3 / T17 | ~~Make the run's live state visible on the fullscreen surface.~~ **Shipped.** | Landed as the live line, the tool rows' subjects and the refusal reasons: the frame carries one live line above the composer (the phase, and what it acts on) that exists only while a run is live; a tool row reads `name  subject  status` and a failed one carries the executor's own reason; the approval question reads in words rather than JSON and wraps instead of being clipped before its risk marker. The record is `docs/design/tui-revival-v0.md` ("The run's live state", "What each call acted on", "The approval question") and the review is `docs/reviews/tui-visibility-review.md`. The view model's facts are asserted in `crates/frontend/tests/activity.rs`, the drawn frame in `crates/tuilib/tests/golden/activity.snap` and `tool.snap`, and the session's end of it in `crates/cli/src/session.rs`. The line surface's bytes are untouched: its progress is still a contract, not a feature. |

Priority rationale: eliminate accidental exit and inability to cancel before
adding more pickers; then restore the model/editor/resume habits used every
day; finally widen contributed discovery and queued-work ergonomics. The
web-retirement sequence shipped independently of these proposed UX
changes; the shared non-UI mechanisms it had to retain (pending-approval
refusal in `submit`/`run_slash`, fan-out stop/projection, projection-parity
tests in `wisp-frontend`) are in place.

## Verification and limitations

- Seven rows above each carry Pi evidence, Wisp evidence, a verdict, and target
  interaction. Verify function references at the source baseline; no live
  credentials or network calls are needed to audit this document.
- The change for this item is this document only; it does not claim any new
  shortcut, session picker, or contribution ABI is implemented. Web removal,
  by contrast, has shipped since (see T02 above) and is no longer claimed
  here as future work.
- Suggested behavioral fixtures are follow-up acceptance criteria, not tests
  run for this documentation item. No performance or pixel-parity claim is made.
- An installed Wisp binary may lag repository source. This map deliberately
  compares source behavior; it does not certify the user's installed executable.
- Pi-specific tree sessions, remote package distribution, every extension API,
  media workflows, and full command-for-command parity are outside this
  migration-essentials map. Intentional constraints must be explained to a
  migrating user rather than silently mimicked.
