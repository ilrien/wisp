## Review: EVE-04 core contracts (read-only, by inspection)

**Verified against:** `crates/corelib/src/{lib,ids,versioning,errors,envelope}.rs`, `docs/design/core-contracts.md`, `crates/corelib/Cargo.toml`. All gates (fmt/check/clippy/test/msrv, +1.75.0 check) were run by the parent; I verified 18 test functions by count and content by inspection, not execution.

### Checks
1. **IDs** — PASS. `MAX_ID_LEN=128`; `validate` (ids.rs:36-51) rejects empty, >128, non-printable (0x20..=0x7E required), `"`, `\`, and non-ASCII (byte loop catches multibyte). Matches doc table exactly. Typed `IdError` (`Empty`/`TooLong`/`InvalidByte`), total construction, no panics. Value equality via derived `PartialEq/Hash/Ord` on distinct newtypes (non-unification is enforced by the type system, not runtime).
2. **Sequence** — PASS. `new(0) → Reserved`, `FIRST=1`, `next()` saturates at `u64::MAX` with `is_terminal()` — versioning.rs:23-55, matches doc verbatim; tested in `sequence_rules`.
3. **SchemaVersion.accepts** — PASS. `major == && minor >=` (versioning.rs:83); matrix test covers equal/greater/lower minor, greater major, and V0-under-1.x.
4. **Envelope codec** — PASS. Encoder emits alphabetical order (branch < call < kind < payload < plugin < schema < sequence < session — correct lexicographically), no whitespace, padded standard-alphabet base64, omits absent optionals (doc permits omission or `null`). Decoder is total: UTF-8 check, per-member typed `InvalidValue`, duplicate known members rejected via seen-bitmap, unknown members skipped (`skip_value`), required-field `MissingField`, `Sequence` 0 rejected, schema gate `V0.accepts(schema)` before success, `TrailingBytes` for incomplete/extra bytes. All covered by `invalid_inputs_are_typed_not_panics`, `schema_gate_is_enforced_at_decode`, `unknown_members_are_forward_compatible`, including a duplicate-member case.
5. **Doc table vs struct** — PASS. All 8 members, types, and semantics match `EventEnvelope` fields 1:1 (`payload` base64, `sequence` ≥1, `schema` gated at decode).
6. **Tests** — PASS. Exactly 18 `#[test]` functions (lib 2, ids 3, versioning 4, errors 3, envelope 6) — matches parent's "18 passed". Tests assert the documented semantics, not just construction: canonical byte equality, round-trip incl. empty payload, base64 binary payload, sequence-0 rejection, dup rejection, missing field, schema gate, forward-member skip, error tag round-trips, `CoreError` field bounds.
7. **Purity** — PASS. `Cargo.toml` has no `[dependencies]`; no provider/frontend/API/serialization words in code (only doc-comment mentions of the boundary rule itself and "frontends" as the consumer of the error vocabulary, which is fine). Only `std`/`core` used.

### P2 notes (report-only, not blockers)
- **P2** — `write_json_string` (envelope.rs:~250) pushes each byte ≥0x80 as a Latin-1 `char`, which would mojibake non-ASCII input. Unreachable today because all encoded strings are validated ASCII ids/tags/base64, but the function is unsafe if reused for arbitrary strings. Smallest fix: assert ASCII or add a comment constraining callers.
- **P2** — Decoder tolerates whitespace *between* members (e.g. `{"branch": "x", ...}`) while the doc calls the no-whitespace form "the durable form". Not a contract violation (decoding is specified as total; canonical bytes are produced by the encoder), but strictness could be added later.
- **P2** — `skip_value` handles optional fraction but not exponent (`e`/`E`) in numbers; unknown numeric members with exponents would fail to skip. Canonical envelopes contain integers only, so unreachable in practice.

## Merge verdict: OK
PASS with limits: verified by inspection only (no test/compile execution, per instructions); the three P2 notes are latent-fragility observations, none reachable through current contract inputs.

### BLOCKERS
None.