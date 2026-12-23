# Independent fixture frontend v0 (`fixturefrontend`)

Proves frontend replacement: a minimal separate frontend consuming
only public contracts — `frontend` (session reads, UI
contributions), `pluginapi` (approval catalog/gate), and
`supervise` (structured cancellation). It names no `core`
module, no frontend-runtime item, and no rendering library; the contract
parameter types it needs (`SessionId`, `Sequence`, `SpineEvent`,
`ResyncReducer`, `PluginId`, …) are re-exported from `frontend`
precisely so an independent frontend depends on the contract crate
alone.

## What the fixture is

`FixtureFrontend`: handshakes as `Rpc` (a different kind than the
`Headless` reference consumer, proving kind-parametric behavior),
drives `info` / `replay` / `catch_up` / `join_live` through its own
transcript reducer, renders UI contributions through the Rpc
projection, answers approval prompts through a scripted `Approver`,
and observes cancellation through `CancelSession::outcome` /
`pending` plus its own `trigger_cancel` passthrough.

It is deliberately not a second frontend renderer: there are no pixels, no event
loop, no input handling. Replacement is proven at the contract
seam — identical observable outcomes from an independent
implementation — not by re-skinning widgets. Scenario 5 is the
contribution half of that claim, and it is the one an independent
frontend most needs: a UI row it renders itself, never a widget handle
the host retained.

## Conformance shape

`tests/conformance.rs` runs five scenarios through a `Driver` trait
implemented once for `HeadlessRunner` (the default reference UI)
and once for `FixtureFrontend`:

1. **Session control**: handshake echo (each driver echoes its own
   kind), `info` high-water, bounded `replay` with `truncated`,
   `catch_up` applied count, one `join_live` batch — identical
   facts on both drivers.
2. **Approval negotiation**: an `Ask`-ruled tool against a scripted
   approver (approve → `AllowedByAsk` + grant; refuse →
   `DeniedByAsk`), plus the headless gate (`ApprovalGate::headless`
   → `DeniedHeadless`). Mode-dependent UI loss is explicit: Rpc
   gets a dialog decision, headless gets a named denial, never a
   silent undefined.
3. **Cancellation**: admit-then-cancel settles the queued unit as
   `CancelledBeforeStart` with `settled_unstarted == 1`; a
   cooperative `cancel-ack` child drains through cancel to the
   cancel error; idle cancel is empty and idempotent; admitting to
   an unknown plugin is refused. Both drivers observe identical
   outcomes and reports.
4. **Lag/resync**: the writer advances while the reader lags; the
   reader's `catch_up` reconstructs the full transcript (the M0
   lag→resync reconstruction check); a gapped live batch surfaces
   the resync refusal identically on both drivers
   (`lag_resync_conformance`).
5. **UI contributions** (`ui_contribution_projection_conformance`): the
   fixture registers a panel as a member plugin and the Rpc projection
   returns it as a row owned by that plugin — rows, never a widget
   handle the host kept. A plugin outside the member set cannot
   contribute, and the refused contribution is absent from the next
   projection. The mode-dependent half is asserted, not assumed: the
   same registry rendered as `Headless` is `ModeView::Null` — explicit
   absence, never an empty row list that reads like "there is nothing
   here" — while `Rpc` gets rows, and both frontends read the same
   schema version. *This scenario was missing for the life of the
   fixture*: the registration and projection path existed and the doc
   claimed it was exercised, but no scenario drove it, so the one
   surface whose whole purpose is *replacement* had no evidence.

Journal setup (segment writers, envelopes) lives in the test file
only — the same scaffolding split `host.rs` already uses. The
fixture library itself never names `core`, and that is not a
convention the suite has to police: `core` is a **dev-dependency**
of this crate, so the library target could not name it even if it
tried. The re-export block exists so the fixture does not have to
reach for the core types the contract needs
(`SessionId`, `Sequence`, `SpineEvent`, `ResyncReducer`, `PluginId`, …).

## Non-goals

- No pixels, no TTY, and no rendering-library dependency: this crate
  proves the contract seam independently of the supported web/RPC and
  headless projections.
- No new protocol: every call the fixture makes already exists in
  the v0/v1 contracts; the only additive change is the
  `frontend` re-export block, which names no new API.
