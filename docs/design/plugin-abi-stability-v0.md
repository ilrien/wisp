# Plugin ABI stability policy (protocol v0)

## Status

Protocol v0 (wire label `"0.1.0"`, normatively specified in
`docs/design/plugin-protocol-v0.md`, implemented in
`crates/pluginapi`) is **frozen** as Wisp's stable plugin ABI.
Protocol v1 (`"1.0.0"`) is the same framing declared stable (see
`docs/design/compat-matrix-v0.md`); the host offers v0 and accepts
either label. The host's acceptance path is pinned by
`the_host_handshake_accepts_both_labels_and_no_others`: the
handshake request advertises `PROTOCOL_VERSION` (v0), both labels
complete the handshake, and a label outside `{v0, v1}` is refused at
frame construction so it can never become a response at all.

## What "frozen" means

- The v0 wire bytes never change incompatibly: one LF-terminated UTF-8
  JSON object per line, the `eve/handshake` shape, `tool/*` /
  `provider/*` / `wisp/*` method envelopes, canonical member order on
  encode, and the 1 MiB frame cap are fixed. **The two frozen scalars
  are gated across every carrier, not asserted here**: the protocol
  label and the frame cap each live in several hand-written literals —
  the SDK crate is dependency-free, so it cannot import the API's, and
  each template carries its own `MAX_LINE` — and no gate compared them
  until `wisp-conformance` did
  (`every_starter_template_bounds_a_line_at_the_frozen_frame_cap`
  alongside the three label and handshake checks below).
- Evolution happens in SDKs, not on the wire. `crates/pluginsdk`
  (Rust; Python/TypeScript to follow) absorbs convenience and
  hardening; plugins written against the SDK keep working across SDK
  releases without re-negotiation.
- Additive host capabilities (new methods, new notifications) are
  allowed only when old plugins ignore them safely: unknown methods
  already answer `-32601`, unknown notifications are already ignored.
  **"Ignore them safely" is the load-bearing half, and it is pinned by
  `an_unknown_method_or_notification_leaves_the_peer_usable`**: an
  unknown method gets a correlated `-32601` without invoking the
  handler, an unknown notification gets no reply at all, and an
  *old* method still works after each — the refusal must not close the
  peer. Anything that breaks those two rules is a new protocol
  version, not a v0 change.

## Versioning and migration

- v0 → v1 migration follows EVE-39 (stabilization and migration
  matrix): both versions pass parameterized conformance before and
  after any migration step.
- The starter templates (`templates/plugin-rust`, Python,
  TypeScript) always target the frozen ABI through their SDKs;
  `crates/pluginsdk/src/lib.rs` is byte-identical with the Rust
  template's `sdk.rs` (enforced by `tests/sync.rs`).
- **The frozen label itself is gated, not just the Rust pair.** It lives
  in four places — `PROTOCOL_V0` in `pluginapi`, the SDK crate's
  own literal (it is dependency-free, so it cannot import the API's), and
  each non-Rust template's literal — and the templates' own `test.sh`
  scripts are run by no gate. A new gate in `wisp-conformance` binds them
  instead: every carrier must declare exactly `PROTOCOL_V0`, must
  *compare* an inbound handshake against that constant rather than merely
  declare it, and the Python and TypeScript templates must answer the
  same frozen handshake method the Rust SDK answers
  (`every_starter_sdk_declares_the_frozen_protocol_label`,
  `every_starter_sdk_compares_an_inbound_handshake_against_that_label`,
  `the_non_rust_templates_answer_the_frozen_handshake_method`). Editing
  a template to `1.0.0` fails a gate now instead of producing a plugin
  no v0 host will talk to. The gate compares literals; it does not
  execute the templates, whose own suites still need their interpreters.

## Non-goals

- This freeze covers wire bytes only. Host tool catalogs, approval
  policy defaults, sandboxing, and the plugin manifest schema evolve
  under their own docs with their own compatibility rules.
