# Pi-gap work queue (triaged 2026-11-02)

Ranked work items from [pi-gap-tasklist.md](pi-gap-tasklist.md), rechecked
against the tree at the TUI-cut landing. Status of all seventeen gaps
first, then queue items for the open ones. Each item carries the same
contract shape as the source doc: objective + what proves it shipped.

> **Recheck (2026-11-16, against `fd46e183` + F1–F3):** the table
> below is current; each queue item carries its status. Shipped
> since the triage: fullscreen word motion, kills, kill ring and
> undo (F1–F2), the fullscreen keymap (F3), the mention picker on
> both surfaces, transcript search on both surfaces, export
> formats, and `/settings`.

## Status of G1–G17

| Gap | Status | Evidence |
| --- | ------ | -------- |
| G1 composer is a line editor | DONE | line editor: word motion/kill, ring, undo, `$VISUAL`/`$EDITOR`, multiline; fullscreen: word motion (F1), kills/ring/undo (F2), multiline via Shift+Enter |
| G2 key set is fixed | DONE | 23 `line.*` + 27 `tui.*` actions in one `keybindings.json`; `/reload`, `/hotkeys` prints both maps |
| G3 masked prompt on wrong surface | OPEN | fullscreen returned; `/login` opens the picker but key entry stays in shell `wisp login` (F5) |
| G4 untypeable commands | DONE | 69 commands, decisions pinned (`pi_gap_claims.rs` gate) |
| G5 compaction elides history | DONE | model-written summaries (`ModelPolicy`) |
| G6 steering / follow-up / recall | DONE | `steer_running_turn`, follow-up chain, `recall_pending_messages` |
| G7 mention picker | DONE | `@` picker on both surfaces with refusal parity |
| G8 session branch | DONE | `/tree`, `/fork`, `/clone` over journal parent pointers |
| G9 transcript search | DONE | `/find` on the line CLI, Ctrl+Shift+F on the fullscreen surface |
| G10 event stream | DONE | `wisp events` + `session-phase-v0` facts |
| G10 host RPC | MOOT | answered by `steer`/`cmd` file inboxes, not wire RPC (deliberate; no wire protocol planned) |
| G11 images | SHIPPED ON LINUX | File attachment and fullscreen PNG clipboard paste feed the provider. Kitty and WezTerm display inline PNG; other terminals can render the text row. |
| G12 thinking levels | DONE | `/thinking` + per-shape wire params + status readout |
| G13 external editor | DONE | Both composers use `$VISUAL` or `$EDITOR`. Fullscreen Ctrl+G restores the terminal for the editor and returns an undoable draft. |
| G14 export formats | DONE | `/export` follows the extension: JSONL, Markdown, HTML |
| G15 settings surface | DONE | `/settings` shows effective settings; switches theme, policy, trust views |
| G16 provider without code change | DONE | contributed `PluginProvider` in the live path |
| G17 gauge colour | DONE | The fullscreen footer uses theme colours at the same thresholds as `/usage`. |

## Queue (ranked)

### Q1. External editor (G13) — DONE

Ctrl+G opens the external editor from either composer. The fullscreen
PTY fixture checks cooked-mode input, a multiline rewrite, undo,
failure preservation and terminal restoration on exit.

### Q2. Transcript search (G9) — DONE

Objective: search session history from the CLI surface.
Proves it shipped: a fixture with a known multi-turn journal runs the
search and asserts the matching turn's text is returned with its
position; no match reports cleanly. Shipped on both surfaces
(`/find`, Ctrl+Shift+F).

### Q3. Remappable keys (G2) — DONE

Objective: operator-configurable key set for the line editor.
Proves it shipped: a fixture binds an alternate gesture, drives it,
and asserts the action fires; an unbound gesture is refused loudly.
Shipped on both surfaces (23 `line.*` + 27 `tui.*` actions).

### Q4. Multiline composer (G1) — DONE

Objective: compose multi-line prompts without leaving the loop.
Proves it shipped: a fixture submits a three-line prompt and asserts
all three lines reach the turn verbatim. Shipped on both surfaces
(Alt-Enter, Shift+Enter).

### Q5. Image input (G11) — VERIFIED ON LINUX

File attachments and clipboard PNGs reach vision-capable models as
image parts. Submitted images are bounded and recorded in the session
journal. Kitty and WezTerm render PNGs inline, and xterm displays
the attachment label. The clipboard gesture was verified on X11 and
Wayland. [Fullscreen contract](../design/tui-return-v0.md#image-attachment-and-clipboard)

### Q6. Host RPC (G10) — MOOT

Objective: drive Wisp over RPC the way Pi extensions do.
Proves it shipped: a client over the RPC surface runs a turn and
reads events; the contract pins methods, errors, and versioning.
Closed by design: `steer`/`cmd` file inboxes are Wisp's answer,
not a wire protocol.

### Q7. Export formats (G14) — DONE

Objective: export transcripts beyond JSONL (Markdown at least).
Proves it shipped: a fixture exports a known session and asserts
the Markdown carries every turn in order. Shipped: JSONL,
Markdown, and HTML by extension.

### Q8. Settings surface (G15) — DONE

Objective: inspect and change settings without editing files.
Proves it shipped: a fixture sets a value through the surface and
asserts it persists and takes effect; secrets never echo. Shipped
as `/settings` (effective settings, theme, policy and trust
views).

## Notes

- Queue order here is operator impact; the source doc's scale-first
  ranking may reorder Q6 (RPC) ahead once integration work starts —
  moot while the file inboxes stand.
