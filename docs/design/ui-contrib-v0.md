# Declarative UI contributions v0 (`frontend::contrib`)

> **Current surface note:** the human frontend has a local browser companion
> opened by bare `wisp`, an explicit **fullscreen terminal surface** opened by
> `wisp tui`, and a **line CLI** for `wisp chat`, pipes, redirects, scripts and
> `wisp exec` — plus headless consumers for automation. This v0 contribution
> contract remains the contract the restored fullscreen renderer draws from,
> while the browser projects the same declarative rows when granted. See
> [`tui-return-v0.md`](tui-return-v0.md) and
> [`web-companion-v0.md`](web-companion-v0.md).

Panels, status items, and prompt widgets contributed by plugins under
host-owned rendering. A contribution is declarative content plus
typed update events — never a draw loop. The host validates schema,
enforces per-plugin item/byte budgets **and** a host-wide item cap
before display, projects every
contribution into each surface mode itself, and disposes contributions
with their owning plugin in reverse registration order
(`disposal_runs_in_reverse_commit_order`).

## Non-goals

- No rendering library, no sockets, no wire bytes. v0 is an
  in-process Rust contract beside `frontend-host-v0.md`; byte
  transports are a later version's job.
- No plugin draw calls. The host owns all pixels; contributions that
  need effects go through the tool/approval contracts, never through
  this one.
- No frontend replacement. Full frontend replacement stays a
  separate, explicitly versioned contract (EVE-46).

## Contribution classes

`UiKind::{Panel, StatusItem, PromptWidget}` with wire tags
`"panel" | "status-item" | "prompt-widget"`. Unknown kind strings
are refused visibly (`UnknownKind`); the tag set is pinned by the
schema test alongside the frontend-host tags.

- `Panel`: titled multi-line block (diagnostics, summaries).
- `StatusItem`: one-line badge (`label: value`), composed into the
  status strip in registration order.
- `PromptWidget`: question with bounded options; the host projects it
  as a dialog request in the compatibility projection or explicit
  absence (headless) — never
  a silent skip.

## Registration and identity

`UiRegistry::register(plugin, name, kind, spec)`:

- `plugin: PluginId` must be a registered plugin (the caller passes
  the id; the host checks it against the plugin registry — an id
  with no committed plugin fails as `UnknownPlugin`, so orphaned
  plugins can never contribute).
- `name` follows the protocol method discipline shared with
  `registry.rs`: 1–128 bytes, printable ASCII minus quote/backslash.
  Violations fail as `InvalidName`. Both ends are measured off the
  exported limits, and the at-cap name is *committed and looked up*
  rather than merely unrejected
  (`registration_bounds_are_inclusive_and_follow_the_exported_limits`)
  — the earlier fixtures crossed with hand-typed `"n".repeat(129)` and
  never submitted a legal 128-byte name, so a cap quietly lowered to 120
  satisfied every assertion in the file.
- One `(plugin, name)` pair commits once: a repeat fails as
  `DuplicateContribution`. Names are per-plugin (two plugins may
  each own `"status"`); cross-plugin collision is impossible by
  construction, and the renderer prefixes every row with the owner.
- `spec: UiSpec { title, body }` is validated before commit:
  title 1–64 chars printable, body at most `MAX_SPEC_BYTES = 4096`.
  Violations fail as `InvalidSpec(&'static str)` with the rule named.
  **The title budget counts characters, and the body budget counts
  bytes** — the two are not interchangeable, and the distinction is
  load-bearing rather than incidental: a 64-character two-byte title is
  128 bytes and is legal here, while the host-log note cap counts bytes
  because its output is sanitised to ASCII. `MAX_SPEC_BYTES` is
  likewise inclusive (`…follow_the_exported_limits`).

Registration order is commit order: a monotonically increasing
sequence per entry. Unregistration disposes in reverse commit order
(mirror of `registry.rs`), each entry exactly once; disposal here is
removal from every host index plus one `UiDisposed { plugin, name }`
notice per entry, in disposal order, so tests observe the order.

## Quotas (checked before display, never after)

- Per-spec bytes: `body.len() <= MAX_SPEC_BYTES` (4096)
  (`invalid_specs_rejected`).
- Per-plugin items: `MAX_ITEMS_PER_PLUGIN = 16` contributions
  (`duplicate_and_per_plugin_quota`).
- Host-wide items: `MAX_CONTRIBUTIONS = 128` contributions
  (`the_host_wide_contribution_cap_holds_and_changes_nothing_on_refusal`).
  This is the only bound that protects the *host* rather than one
  plugin, and it is checked independently: the fixture registers across
  nine plugins so the per-plugin cap is never the binding one, and
  requires the refusal to name the host limit, to leave the committed
  set at exactly the cap, and to leave every already-committed entry
  still projectable and still updatable.
- Past any cap the register/update fails as `QuotaExceeded { what,
  limit }` — the committed set never changes on a refused call.

## Typed updates

`UiRegistry::update(plugin, name, update)`:

- `UiUpdate::{SetBody(Vec<u8>), SetTitle(String), SetBadge(String)}`
  — `SetBadge` only for `StatusItem`, `SetTitle` only for
  `Panel`/`PromptWidget`; a mistyped update fails as
  `MistypedUpdate { kind, update }`, never a silent no-op
  (`mistyped_updates_refused`).
- Updates re-run the byte quota (`SetBody` past 4096 fails
  `QuotaExceeded`); the old content is kept on refusal.
- Updates to unknown `(plugin, name)` fail as
  `UnknownContribution { plugin, name }` — orphaned updates are
  refused visibly, never buffered for a future registration
  (`orphaned_updates_refused_and_state_kept`).

## Mode representations (host-owned projection)

`UiRegistry::render(kind: FrontendKind) -> ModeView`:

- `ModeView::Rows(Vec<UiRow>)` for RPC and the compatibility-only TUI
  kind. `UiRow { owner, name, kind: &'static str, title, body }` —
  plain data, no widget handles. RPC serialization and the TUI kind's
  row projection remain frozen for compatibility fixtures. The TUI tag
  still projects the same rows as RPC byte-for-byte, but no active
  terminal or web renderer consumes them. `mode_behavior` and
  `ui_contribution_projection_conformance` pin this schema behavior via
  fixture frontends, not a shipped terminal peer. The fixture projects
  for the kind it negotiated rather than a hardcoded one
  (`FixtureFrontend::contrib_view`).
- `ModeView::Null` for headless: explicit absence, never silent.
  Headless callers see `Null`, not an empty row list that could be
  mistaken for "no contributions" (`mode_behavior`; the same rule is
  pinned from a frontend's own side in
  `ui_contribution_projection_conformance`). That holds **even when
  nothing is committed**, which is the case the sentence is about and the
  one the existing fixture did not reach — it rendered headless from a
  registry holding two contributions, where `Null` and an empty list are
  obviously different. A projection that returned `Rows(vec![])` for an
  empty headless view passed the whole suite
  (`headless_absence_survives_an_empty_registry`, which also records the
  asymmetry instead of hiding it: headless is absence unconditionally,
  while RPC and the frozen TUI compatibility kind project rows and an
  empty registry there is honestly an empty row list; `mode_behavior`
  pins TUI/RPC byte equality and reserves `Null` for `Headless`).
- Rendering never fails: rows are projections of already-validated
  state, so `render` returns no `Result`.

## Compatibility promise

`UI_SCHEMA_VERSION: u32 = 1`, echoed in every `UiRow` set via
`ModeView::version()`. A future version bumps the constant, keeps
v1 tags frozen, and negotiates — same rule as `CONTRACT_VERSION`.
The schema test pins every wire tag byte-for-byte: the three UI kind
tags and the three frontend-kind tags. **It does not pin a `Null` marker,
because there is no such byte** — `ModeView::Null` is a projection
variant, not a serialised tag, and what the suite pins is that headless
projects it. An earlier draft of this line claimed the marker was pinned
byte-for-byte, which described a wire form that does not exist and would
have made a reader hunt for a byte that was never there.
