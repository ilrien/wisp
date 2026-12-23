# Version stability: v0 to v1 (EVE-39)

## What "v1" means

v1 is the v0 wire formats **declared stable**, with explicit version
constants and a previous-version acceptance policy on every surface.
There is no wire-format break: v0-to-v1 is a label promotion plus
negotiation, so every v0 fixture keeps passing unchanged. Anything
outside the matrix below is refused fast with a named error — never
a silent hang, never a silent downgrade.

## Compatibility matrix

| Surface | v0 identifier | v1 identifier | v1 reader accepts | Otherwise |
| --- | --- | --- | --- | --- |
| Core journal schema | `SchemaVersion` 0.1 | `SchemaVersion::V1` 1.0 | v0 and v1 records (same shape; promotion, no migration) | `VersionMismatch`-style refusal; v0 reader accepts v0 only |
| Core minor revisions | 1.x | 1.y | same major, candidate minor ≤ reader minor | newer minor or other major refused |
| Plugin protocol | `"0.1.0"` | `"1.0.0"` | handshake reply `"0.1.0"` or `"1.0.0"`; negotiated version recorded | `FrameError::VersionMismatch`, connection terminal |
| Plugin manifest | absent `manifest_version` | `"manifest_version": 1` | absent (v0) or `1`, same shape | any other value refused explicitly |
| Provider wire | implicit v0 (no version field) | same | bad values fail: the strict parser rejects a non-integer, a truncated object, and trailing bytes | refused by the wire validator |
| MCP | protocolVersion `2025-03-26` | same (external spec, pinned) | exact echo only | negotiate fails, no calls issued |
| Frontend contract | — | `CONTRACT_VERSION = 2` | exact match; unknown capability tags fail the hello | `Version`/`Capability` refusal, no session |

## Capability negotiation (explicit on every surface)

- Plugin: handshake carries the protocol string both ways; the host
  records the negotiated version and gates calls on a completed
  handshake. Unknown methods return `unknown_method`, never silence.
- Provider: contributions declare provider names and shapes up
  front; `UnknownProvider` is refused before any spawn or call.
- MCP: `initialize` negotiates the pinned version, then the server's
  `capabilities` decide which families may be called; unknown tools
  fail in `execute` without a round trip when the name is unmapped.
  The matrix's "negotiate fails, no calls issued" is measured on the
  consequence rather than the error
  (`a_failed_or_capless_negotiation_issues_no_calls`): the refusal
  itself was already tested, but nothing checked what the client could
  do next. A client whose handshake failed still holds a live stdio pipe
  to a real server, so what stops it is one flag — and that flag is only
  correct if it is set *after* the version check. Set it a line early and
  a version-mismatched server is treated as negotiated, which is the
  silent downgrade this document rules out reached through a different
  door. The same fixture pins the capabilities half: a server that
  negotiates cleanly and offers nothing has every family refused, so
  `capabilities` really decides rather than merely being recorded.
- Frontend: `want` lists capability tags; unknown tags fail the
  hello. No defaulted kinds, no assumed versions.

  A caveat this row previously hid: the host's hello does not and
  *cannot* perform that check. `want` is an already-parsed
  `Vec<Capability>`, so an unknown tag is unrepresentable by the time
  the handshake sees it, and the host grants `want` verbatim without
  filtering. `Capability::parse` is the only place an unknown or
  mis-routed tag is caught, and it has no production caller — every
  construction site builds the hello in Rust. The refusal is real, but
  it belongs to whoever builds the hello, not to the host.

  That makes the round-trip the whole enforcement story, and it was
  asserted only in its failure direction: the tag literals are pinned,
  and an unknown tag is refused, but nothing checked that a known tag
  parses back to the capability it names. Swapping two arms of `parse`
  passes every other fixture in the crate while handing callers the
  wrong capability (`every_capability_tag_parses_back_to_itself`, which
  also requires the three tags to stay distinct).

## No silent hangs

Every wait has a deadline: provider `poll_deadline` /
`cancel_deadline`, MCP `handshake_deadline` / `op_deadline`,
supervision call deadlines with terminate-after-drain, and framed
reads with byte limits. Unknown operations resolve to typed errors
inside those bounds — this is covered by fixtures, not by review.

## Migration notes (v0 → v1, operator view)

1. Nothing stored changes shape: journals, segments, and manifests
   written by v0 readers load under v1 readers untouched.
2. Plugin authors may keep speaking `"0.1.0"` indefinitely; speaking
   `"1.0.0"` is accepted and means the same framing. A future
   breaking wire change would introduce `"2.0.0"` and refuse older
   versions explicitly — never silently.
3. Manifests without `manifest_version` remain valid v0 manifests.
   Authors may add `"manifest_version": 1` to opt into the explicit
   label; validation is otherwise identical.
4. The frontend contract is at version 2; version 2 only widens the
   set of kinds a hello may declare (adding `tui`), and its exact-match
   rule is unchanged.
5. MCP tracks the pinned external spec; a pin bump is a deliberate
   code change with its own migration note, not an automatic follow.

## Parameterized conformance

Each surface carries a version-parameterized fixture matrix, not a
handful of one-off tests:

- core: `(reader ∈ {V0, V1, 1.2-style}) × (record ∈ {V0, V1, other})`
  → accept/refuse per the table. The provider-wire row above was also wrong in two of three counts, and is
now corrected: the parser **retains** duplicate keys rather than refusing
them, resolving a lookup to the last occurrence, and it retains unknown
fields rather than rejecting them. Only "bad values fail" is true. A
duplicate is therefore resolved *silently*, which sits badly beside this
document's promise that anything outside the matrix is "refused fast with a
named error — never a silent hang, never a silent downgrade"; the honest
statement is that the provider wire has no version surface to negotiate and
no duplicate-key rejection, so a shape validator must do its own checking
(`duplicate_keys_and_unknown_fields_are_retained_not_refused`, which pins
both the last-wins resolution and the fact that the pairs survive parse
un-collapsed, so a first-wins lookup would disagree with itself depending on
order).

The `accepts` predicate is unit-tested
  against the full grid, but the wire is only ever a **V1 reader**, so
  the rows the shipped decoder can express are measured end to end through
  `encode_envelope`/`decode_envelope` — its own version, the
  previous-version V0 record, and refusals of a future major, a newer
  minor, and a 0.2 record
  (`the_core_schema_matrix_holds_through_the_real_decoder`). That
  distinction matters because the predicate is not the whole claim: a
  record has to survive `parse_schema` and canonical-form checking
  before `accepts` is consulted at all, and a parser that dropped the
  minor or accepted a non-canonical spelling such as `01.0` would leave
  the unit matrix green and the wire wrong. Both are refused outright
  rather than normalised into a version that happens to be acceptable.
  The `1.y`-reader and V0-reader rows have no shipped reader to run
  against and stay with the predicate's matrix.
- plugin framing: handshake `protocol ∈ {"0.1.0", "1.0.0", "9.9.9"}`
  → accept/accept/refuse; unknown method → `unknown_method` error.
- install manifest: `manifest_version ∈ {absent, 1, 2}` →
  accept/accept/refuse.
- MCP/provider/frontend: existing negotiate/refuse/unknown-tag
  fixtures are the matrix rows; this spec adds the missing unknown-op
  refusal legs where absent.
