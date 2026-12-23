# Wisp web execution tasklist

Source: [`web-competitive-audit-2026-12-14.md`](web-competitive-audit-2026-12-14.md)

This is the build queue for the browser companion. Each item has a concrete
deliverable and a check. Work proceeds in order unless a later item removes a
blocker for an earlier one.

## P0 — familiar daily chat

- [x] **WEB-001 Conversation-first shell** — Make the composer visible on first
  load, keep the hero secondary, and make `New chat` the obvious navigation
  action. Check: empty and populated workspaces both show a composer without
  an extra click.
- [x] **WEB-002 Real new chat** — Stop sending a synthetic prompt to create a
  session. The first real prompt should create the session. Check: creating a
  new chat leaves no journal turn until the operator sends a prompt.
- [x] **WEB-003 Composer toolbar** — Add model/provider, attachments, tools,
  context, and send/stop affordances with truthful disabled states. Check:
  every visible control either works or explains why it is unavailable.
- [x] **WEB-004 Composer states** — Idle, sending, running, waiting, failed,
  complete, retry, keyboard submit, multiline draft, and draft restore. Check:
  polling never destroys unsent text or focus.
- [x] **WEB-005 Conversation projection** — Fold durable events into user,
  assistant, system, tool, approval, recovery, and extension rows. Check: a
  prompt/result reads as a conversation and raw facts remain inspectable.
- [x] **WEB-006 Rich transcript** — Markdown, code blocks, copy buttons,
  collapsed long output, turn grouping, timestamps, and advanced raw-event
  disclosure. Check: a code-heavy answer remains readable at 80 columns and on
  desktop.
- [x] **WEB-007 Session rail** — Search, rename, pin, archive, last activity,
  status, model, and high-water. Check: ten sessions can be scanned and one
  can be found without remembering its folder name.
- [x] **WEB-008 Project context** — Root path, trust posture, provider/model,
  instructions, files, and refresh state. Check: the browser answers what Wisp
  can read and change in the selected project.
- [x] **WEB-009 Error and recovery UX** — Offline, invalid token, torn tail,
  process failure, and retry states. Check: no failed request leaves a blank
  pane or an indefinitely disabled composer.
- [x] **WEB-010 Browser verification harness** — Automated local smoke coverage
  for workspace discovery, token rejection, replay, prompt acceptance,
  new-session creation, and reconnect. Check: the browser contract has a
  repeatable local test independent of manual inspection.

## P1 — competitive depth

- [x] **WEB-011 Artifact panel** — Bounded code, Markdown, JSON, image, and
  diff views beside the transcript. Check: a generated artifact is reviewable
  without scrolling through raw tool output.
- [x] **WEB-012 Artifact actions** — Copy, download, open in editor, and
  apply/reject only where the authority contract supports them. Check: every
  action has an auditable result.
- [x] **WEB-013 Approval center** — Scope, command/path, reason, decision,
  and transcript receipt. Check: an approval can be understood and answered
  without a terminal.
- [x] **WEB-014 Tool activity** — Running tools, grouped results, durations,
  failures, and cancellation. Check: long-running tool work is visible and
  interruptible.
- [x] **WEB-015 Project sources** — Saved summaries, instructions, source files,
  provenance, and save-to-context actions. Check: recurring work can start from
  project context.
- [x] **WEB-016 Search and branch** — Global bounded journal search and branch
  from a selected turn. Check: branching leaves the source session unchanged.
- [x] **WEB-017 Route state** — Refresh/back/forward restore project/session
  selection without exposing the token. Check: reloading a selected session
  returns to it.
- [x] **WEB-018 Extension panels** — Safe projection of
  `wisp-frontend::contrib` rows with owner, capability, and unavailable state.
  Check: fixture contributions render deterministically without custom HTML.

## P2 — platform

- [x] **WEB-019 Project management** — Create, rename, icon/color, pin, hide,
  recents, and project settings. Check: multiple projects remain manageable
  without filesystem knowledge.
- [x] **WEB-020 Mobile drawer shell** — Focused transcript, touch-safe controls,
  drawer navigation, and bottom composer. Check: all primary actions work at
  narrow widths.
- [x] **WEB-021 Hosted boundary design** — Separate auth, authority, tenancy,
  secrets, reconnect, and plugin-trust contracts ([`web-hosted-boundary-v0.md`](../design/web-hosted-boundary-v0.md)). Check: no local listener is
  repurposed as a hosted listener.
- [x] **WEB-022 External CLI adapter design** — PTY ownership, normalization,
  cancellation, capability warnings, and authority boundaries for optional
  Pi/Codex/Claude Code/OpenCode/Agy adapters ([`web-external-cli-adapters-v0.md`](../design/web-external-cli-adapters-v0.md)). Check: adapters remain opt-in and
  cannot silently gain authority.
