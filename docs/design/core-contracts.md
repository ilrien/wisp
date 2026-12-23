# Core domain contracts (EVE-04)

Normative contracts in `crates/corelib/src`. These are data types and a bounded
JSON codec, not a journal implementation or a guarantee that an effect occurred.
No external dependencies, provider-specific types or frontend-library types.

## Identity

`SessionId`, `BranchId`, `CallId`, `PluginId` are distinct private-string newtypes.
Construction via `new` validates 1–128 bytes, printable ASCII (0x20–0x7e) excluding
quote and backslash. Equality/order/hash use the exact string; spaces are allowed,
no normalization or globally unique generation is performed.
The byte window is **inclusive at both ends**, 0x20 and 0x7e included, and no
trimming happens: `"a"` and `" a "` are different ids, so a space is significant
rather than cosmetic (`id_bytes_span_exactly_0x20_to_0x7e_and_are_never_normalised`).
The earlier fixtures rejected 0x09 and a non-ASCII byte — both well outside the
window — so nothing had pinned either *end* of it: a range of 0x21..=0x7e or
0x20..=0x7d would have passed them. `as_str`/Display
expose the value, not a JSON token. Session IDs scope journals; branches are within
a session; calls name invocations; plugin IDs name registered instances. The host
must enforce uniqueness and referential integrity. These IDs are NOT safe paths.

## Sequence and ancestry

`Sequence` is a nonzero u64, globally ordered **within a session across branches**.
This agrees with `(session, sequence)` replay deduplication in the architecture.
`FIRST=1`; `new(0)` rejects the reserved sentinel; `next()` returns an explicit
`Exhausted` error at u64::MAX rather than repeating a sequence. The journal writer,
not the newtype, enforces dense allocation and durable high-water advancement.
`parent` optionally references an earlier sequence in the same session to record
branch ancestry. Decoder rejects parent >= sequence and zero parent. Root has no
parent. Existence of parent and branch ancestry are future journal checks.

## Version policy

`SchemaVersion` is a pair of u16 values displayed as `major.minor`; V0 is `0.1`.
**`accepts` is not exact equality** — this doc previously said it was, and it is
not. The rule is: a reader accepts a record of its **own major** whose minor is
**at or below its own**, plus one exception, V1 accepts V0 under the
previous-version rule. So `1.2` accepts `1.1`, `V0` accepts `0.0`, and `V1`
accepts `V0`; acceptance is directional, since `V0` refuses `V1`. There is no
reader with exact-match behaviour. A newer minor or any other major is refused,
so unknown versions never silently replay incomplete state; a lower minor of
the same major is a compatible record, not an unknown one
(`schema_acceptance_is_same_major_and_not_newer_with_one_v0_exception`, which
states the rule as a sweep rather than as listed pairs). Parsing requires canonical unsigned decimal components (no plus
signs, leading zeros, empty components, or overflow). Versions are distinct from
plugin protocol handshake versions. Optional unknown metadata under the SAME
schema can be skipped; changing semantics requires a schema revision.

## EventEnvelope

| Field | Representation | Meaning |
|---|---|---|
| branch | required validated string | Branch scope |
| call | optional string or null | Invocation correlation, when applicable |
| kind | required string tag | message / call_admitted / call_settled / custom |
| parent | optional positive integer | Earlier session sequence, omitted for root |
| payload | required padded standard base64 | Opaque original bytes |
| plugin | optional string or null | Plugin provenance |
| schema | required version string | Exact supported schema |
| sequence | required positive u64 integer | Session-wide ordering |
| session | required validated string | Owning session |

Encoder emits compact JSON in alphabetical field order and omits absent optionals.
Equal values produce identical bytes; payload round-trips all byte values, with
canonical padding/pad bits checked. Decoder accepts internal/leading JSON whitespace
but no trailing bytes (including whitespace), rejects duplicate known members,
unknown kinds, missing required fields, malformed numbers, raw string controls,
and invalid IDs. The record boundary is measured on all three sides
(`duplicate_known_members_and_trailing_bytes_are_refused`): leading and internal
whitespace is accepted, a trailing space/newline/tab, a second object, or a bare
NUL is refused, a repeated **known** member is refused naming the field it
repeated, and a repeated *unknown* member is skipped and accepted — "known" is
load-bearing, and a blanket reject-any-repeat-key change would be a contract
change rather than a fix. Nothing exercised any of that before: every fixture fed
the encoder's own canonical bytes or spliced one member in front of them, so each
known member appeared exactly once and the input ended exactly at the closing
brace, which is why both guards — each a single droppable line — could have gone
without anything noticing. Unknown metadata is discarded, not preserved on re-encoding.
Original journal record bytes therefore must be retained by persistence; do not
claim decode/re-encode preserves arbitrary extension metadata.

The decoder checks input <=1,048,576 bytes before parsing/allocation and rejects
unknown-value nesting at depth 32. Unknown numbers accept JSON fractions/exponents
without numeric conversion. String escapes use the BMP subset (surrogate-pair
escapes are rejected); identifiers still require ASCII. Decode failures are typed
`DecodeError` values (UTF-8, missing/invalid field, compatibility, record boundary).
This is a bounded envelope codec, not a general-purpose JSON parser.

The public envelope is a construction DTO. Encoding is a pure infallible formatter,
not an admission validator: constructed future schemas, oversized payloads or bad
parent relationships can encode but fail decode. Call/kind/plugin relationships and
payload semantics are checked by future event-specific reducers; no successful
decode or outcome tag proves admission, external effect, or durable acknowledgement.

## Structured errors and outcomes

`ErrorCategory` has stable tags: invalid_input, capacity_exceeded, storage_failure,
timeout, cancelled, version_mismatch, policy_refused, internal. Unknown category or
outcome tags return None, never an implicit Internal value. `CoreError` has private
fields with read-only accessors: category, code (1–64 lowercase ASCII letters,
digits or underscore), detail (0–1024 UTF-8 bytes). Invalid construction returns
InvalidInput regardless of the attempted category. Core defines the refinement
`storage_quota_exceeded` for capacity exhaustion. Display text is not policy input.
Both bounds are **inclusive and category-independent**: a 64-byte code and a
1024-byte detail are accepted, 65 and 1025 are `InvalidInput`, an empty detail is
legal, and the same verdict holds for all eight categories
(`error_field_bounds_are_inclusive_and_category_independent`). The previous
fixture used one category only and never exercised `detail`'s bound at all, so a
code cap of 63, a detail cap of 512, or validation that let some categories accept
what others refused would all have passed it. `detail` is bounded in UTF-8
**bytes**, not characters.

`Outcome` tags: succeeded, failed, cancelled, outcome_unknown. Failed/cancelled
operations may have partial effects and do not imply retry safety. OutcomeUnknown
means crash/kill/lost-ack ambiguity and must never trigger automatic effect replay.
The journal, not these enum values, establishes durability.

## Verification

`timeout --kill-after=5s 5100s bash scripts/verify.sh` covers the shared gates
(eight deadline-bounded commands at a 600s per-command deadline plus 5s kill
grace — 4840s in total; the outer bound must exceed that sum or it kills a
still-progressing run).
Core unit tests and `crates/corelib/tests/contracts.rs` exercise canonical bytes,
version rejection, invalid IDs, sequence exhaustion, ancestry, all byte values,
padding, bounded input/nesting, unknown numeric metadata and error-field limits.
The original content-only review at `reviews/eve04-contracts-review.md` predates
post-review corrections (per-session sequence, exact versions, bounded parsing,
parent field, private error fields). It is not a final-state review verdict.
