# Wisp web companion competitive audit

Date: 2026-12-14
Scope: local browser companion, first-run shell, project/session workflow, and
the path to a familiar ChatGPT/Gemini/Claude-class experience.

## Product decision

Wisp should feel immediately legible to someone who already uses ChatGPT,
Gemini, or Claude. The first screen should teach the standard conversation
model in seconds. Wisp's difference should appear in the depth behind that
model — local projects, durable replay, tool evidence, approvals, diffs, and
CLI parity.

The browser should be opinionated and small. It should ship a strong default
workflow instead of exposing every capability in the first viewport.

## Reference patterns

The reference products converge on a few expectations.

| Expectation | ChatGPT | Gemini | Claude | Wisp today |
|---|---|---|---|---|
| Projects keep chats and context together | Projects group chats, files, instructions, and reusable context | Workspace and Canvas flows keep a task together | Projects provide knowledge, instructions, and chat activity | Projects and sessions are discovered from journal folders |
| New conversation is obvious | New project and new chat actions live in the navigation | New chat starts from a prominent composer | New chats sit beside project activity | New session exists, but only for sibling `.wisp-chat*` roots |
| Composer is the primary action | Composer has attachments and tool/model affordances | Composer can add files and Canvas | Composer leads into conversation and artifacts | Composer appears only after a session is selected |
| Rich outputs have a dedicated workspace | Canvas for editable documents and code | Canvas for docs, apps, slides, and code with export/share | Artifacts open beside the conversation with previews | Events render as bounded cards |
| Context is visible and editable | Project sources and project instructions are discoverable | Files and Canvas inputs are visible in the flow | Project knowledge and instructions are explicit | Model/high-water metadata is visible, project context is not |
| History is easy to scan | Recent chats, project grouping, search, pin/move flows | Chat history plus Canvas outputs | Project activity and chat history | Session list with title, model, and high-water only |
| Work state is understandable | Running tasks, approvals, and results have clear states | Canvas and response states are visible | Artifact generation and editing have clear states | Polling status is mostly in a footer line |

Sources: [ChatGPT Projects](https://help.openai.com/en/articles/10169521-projects-in-chatgpt),
[ChatGPT capabilities](https://help.openai.com/en/articles/9260256-chatgpt-capabilities-overview),
[Gemini Canvas](https://support.google.com/gemini/answer/16047321?co=GENIE.Platform%3DDesktop&hl=en),
and [Claude Projects and Artifacts](https://www.anthropic.com/news/projects).

## Current Wisp audit

### What is already strong

- Bare `wisp` starts a local browser companion on an ephemeral loopback port.
- The URL uses a per-process token in the fragment and API requests enforce the
  token and loopback Host contract.
- Project and session discovery reads the existing journal rather than creating
  a browser-only transcript.
- Replay uses the shared `eve/session-events-v0` projection with sequence
  cursors and recovery reporting.
- Prompt submission launches the same `wisp exec` runtime as the CLI.
- The browser has a project rail, session rail, responsive layout, generated
  Wisp artwork, a composer, new-session handling, event cards, and draft
  preservation during polling.
- The CLI remains available through `wisp chat`, `wisp exec`, and explicit
  `wisp tui`.

### What currently feels unlike the expected products

1. The first viewport is a branded landing page rather than a conversation
   surface. The artwork is strong, but it delays the action users came for.
2. The composer has no attachment affordance, model selector, tool menu,
   stop control, retry control, or context summary.
3. The transcript is a sequence of generic event cards. It does not yet read
   as user messages, assistant messages, tool work, approvals, and artifacts.
4. Sessions have no visible rename, archive, search, pin, duplicate, or branch
   actions.
5. Projects have no visible files, instructions, trust state, or active model
   settings.
6. There is no dedicated artifact or diff workspace. Wide code and document
   output is forced into the event timeline.
7. Work state is hidden in a footer status line. A user cannot quickly tell
   whether Wisp is thinking, running a tool, waiting for approval, reconnecting,
   or finished.
8. The new-session route starts a synthetic prompt. That is useful for the
   current runtime but is not the mental model users expect from New chat.
9. The browser has no first-run explanation of the local-only authority model,
   the active project root, or the current provider/model.
10. The shell is visually expressive, but the navigation still resembles a
    prototype because project/session controls lack menus, counts, timestamps,
    and consistent iconography.

## Prioritized task list

### P0 — make the default chat feel familiar

#### WEB-P0-01 Conversation-first first viewport

- Replace the landing hero after workspace discovery with an empty conversation
  view when a project has no selected session.
- Keep the artwork as a compact side panel or first-run welcome card, not the
  main interaction barrier.
- Put the composer at the bottom of the main pane on every session state.
- Add a clear `New chat` action at the top of the session rail.
- Acceptance: a new user can open Wisp, choose a project, and see where to type
  without reading the page copy.

#### WEB-P0-02 Familiar composer

- Add model/provider selector with the current choice visible.
- Add a compact tool/context menu with files, project context, and future
  capability slots. Disabled items must explain why they are unavailable.
- Add attachment affordance for local files, with bounded upload/read rules
  before enabling it.
- Add stop/cancel while a prompt is running.
- Add `Ctrl/Cmd+Enter`, multiline input, draft persistence, and a visible
  send-state transition.
- Acceptance: composer states are idle, sending, running, waiting, failed, and
  complete, each with a visible action.

#### WEB-P0-03 Conversation transcript projection

- Fold durable events into conversation rows with explicit user, assistant,
  system, tool, approval, and recovery treatments.
- Render Markdown, code blocks, copy buttons, collapsed long tool output, and
  timestamps/high-water markers.
- Group adjacent events belonging to one turn.
- Keep raw event inspection available behind an advanced disclosure.
- Acceptance: a normal prompt/result reads like a conversation without knowing
  the journal schema.

#### WEB-P0-04 Session history ergonomics

- Add session title editing, archive/delete semantics where the journal
  contract permits them, and a searchable session list.
- Show last activity, status, model, and event count.
- Add overflow actions for rename, duplicate/branch, copy link, and reveal in
  terminal where those operations are implemented.
- Acceptance: ten sessions remain scannable and a user can return to yesterday's
  work without remembering a folder name.

#### WEB-P0-05 Explicit local context

- Add a project header menu with root path, trust/authority posture, active
  provider/model, and refresh state.
- Add a project context drawer with `AGENTS.md`/project instructions and a
  bounded file list.
- Make the local-only boundary visible at first run and in the project menu.
- Acceptance: users can answer “what can Wisp read and change here?” from the
  browser without consulting the CLI.

### P1 — match the strongest differentiators

#### WEB-P1-01 Artifact workspace

- Add a right-side artifact/diff panel that can open beside the transcript.
- Support code, Markdown, JSON, image, and unified diff views using bounded
  payloads.
- Add copy, download, open-in-editor, and apply/reject actions only where the
  existing authority contract supports them.
- Acceptance: a generated file or diff is reviewable without scrolling through
  tool output.

#### WEB-P1-02 Approval and tool center

- Add a compact activity strip for running tools and pending approvals.
- Put approval scope, command/path, reason, and decision controls in one card.
- Show the same decision in the transcript and the project activity view.
- Add cancellation with a durable result and visible failure state.
- Acceptance: a user can understand and answer an approval without opening a
  terminal or parsing event payloads.

#### WEB-P1-03 Project sources and memory

- Add source files, saved summaries, and project instructions as first-class
  panels backed by explicit local records.
- Add “save to project context” for durable assistant results.
- Keep project context separate from the session journal and show provenance.
- Acceptance: recurring work can start from a project context instead of a
  blank prompt.

#### WEB-P1-04 Search, branch, and navigation

- Add global project/session search over bounded journal text.
- Add branch/remix from a selected turn without mutating the source session.
- Preserve the current project/session in the URL fragment or a versioned route
  while keeping the auth token private.
- Acceptance: refresh, back/forward, and reconnect return to the same place.

#### WEB-P1-05 Extension panels

- Project existing `wisp-frontend::contrib` rows into a safe panel/status area.
- Show owner, capability, title, body, and unavailable state.
- Keep arbitrary HTML/JavaScript and remote downloads out of the first release.
- Acceptance: a fixture contribution appears identically in browser and other
  supported frontend projections.

### P2 — platform and scale

#### WEB-P2-01 Multi-project workspace management

- Add explicit project creation, rename, icon/color, pin, hide, and recent
  project ordering.
- Add project-level settings and a workspace switcher modeled on common chat
  products.

#### WEB-P2-02 Responsive/mobile shell

- Preserve the composer and transcript on narrow screens.
- Replace the three-column layout with drawer navigation and a single focused
  pane.
- Add touch-safe action sizes and a bottom composer mode.

#### WEB-P2-03 Hosted-ready boundary

- Keep hosted mode separate from loopback mode with new auth, authority,
  tenancy, reconnect, secret, and plugin-trust contracts.
- Do not expose a cloud listener as a shortcut for the local browser.

#### WEB-P2-04 External CLI adapters

- Only after the local web foundation is stable, add optional PTY adapters for
  Pi, Codex, Claude Code, OpenCode, and Agy.
- Each adapter needs process ownership, output normalization, capability
  warnings, cancellation, and an authority boundary.

## Recommended build order

1. WEB-P0-01 conversation-first shell
2. WEB-P0-02 composer states and model/tool affordances
3. WEB-P0-03 transcript projection
4. WEB-P0-04 session history
5. WEB-P0-05 project context and authority explanation
6. WEB-P1-02 approvals/tools
7. WEB-P1-01 artifacts/diffs
8. WEB-P1-03 project sources and memory
9. WEB-P1-04 search/branch/navigation
10. WEB-P1-05 extensions

This sequence gives Wisp the expected interaction model early, then adds the
features that make the local journal and web/CLI pairing meaningfully better.
