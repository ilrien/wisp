# EVE-18 validation — tool registry and approval policy

## Spec

`docs/design/tool-approval-v0.md`: public discovery with validated
input schemas (`ToolCatalog` built both-ways against the EVE-15
registry), schema-before-policy validation (strict v0: required
kinds, no unknown fields, null/arrays never satisfy typed fields),
allow/ask/deny with session-scoped approvals, fail-closed hook
failures, headless ask-denial, per-check audit records, and an
explicit authorization-not-containment disclosure.

## Implementation

- `crates/pluginapi/src/approval.rs` (new): `ToolDescriptor` /
  `ParamSchema` / `ParamKind`, `ToolCatalog::build` (unknown,
  undescribed, duplicate, and invalid descriptors refused),
  `ApprovalPolicy` (default + per-tool overrides), `Approver` trait,
  `ApprovalGate` (headless or headed; session approvals die with the
  gate; every `check` appends one dense-`seq` `ApprovalRecord`),
  `ApprovalGrant` / `ApprovalError` (tool-first provenance).
- `json.rs`: literals refined into `Bool(bool)` / `Null` (arrays stay
  `Ignored`); framing matches are non-exhaustive and unaffected —
  all pre-existing framing/registry suites pass unmodified.
- `registry.rs`: additive only (`valid_name` shared `pub(crate)`,
  read-only `tool_names` iterator for catalog coverage).
- Independent review (see eve18-review.md): BLOCKERS: none. Two P2
  notes: field-name rule now documented in the spec; build-error
  precedence (duplicate before unknown) accepted as reasonable.

## Transaction matrix (each proven by a pure-logic regression)

- Discovery lists tools with owners and schemas; providers excluded.
- Catalog build fails for unknown, undescribed, duplicate, and
  malformed descriptors.
- 8 malformed arg shapes rejected as schema (never policy, approver
  never consulted); valid shapes grant under allow-all.
- Ask consults once per session, remembers, re-asks in a new gate;
  deny-ruled tools never reach the approver.
- Refusing approver and failing hook both deny with provenance, no
  session approval recorded.
- Headless ask denies loudly; allow still grants; unknown tools deny
  with no owning plugin.
- Audit log: dense seq, every path recorded with tool + decision.

Evidence: `docs/design/reviews/eve18-evidence/{gates.log,gates-traced.log,sha256.txt}`.
