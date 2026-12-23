# Tool registry and approval policy v0 (EVE-18)

The transactional registry (EVE-15) answers *who owns this name*.
EVE-18 answers *what may this tool be called with, and who said so*:
public discovery with validated input schemas, an allow/ask/deny
policy with session-scoped approvals, and an auditable decision log.
Denial, a failed approval hook, and an unavailable headless approver
all prevent dispatch — fail-closed, loudly, with provenance.

## What this is not

Approval gates **authorization, never containment**. A denied tool
never dispatches; an allowed tool still runs with the plugin's full
ambient user authority (EVE-16: subprocess plugins are not sandboxed).
No API, log line, or UI copy in this module implies OS confinement —
the gate struct docs carry that disclosure, and the M3 sandbox lane
stays a separate backlog decision.

## Discovery: `ToolCatalog`

`Registry` indexes names; it carries no metadata. Tool metadata lives
in host-provided `ToolDescriptor`s:

- `name` (registry name rule: 1–128 printable ASCII minus
  quote/backslash), `description` (1–1024 bytes, human text),
  `params`: required + optional typed fields (string/integer/number/
  boolean), at most 32 fields, no duplicate names. Each kind is asserted
  against its own values and every other one — including the signed
  integer the `^-?\d+$` rule promises, and `false`/`0` which a naive
  presence check would read as absent. `null`, arrays and objects
  satisfy no typed field, for any kind
  (`each_parameter_kind_accepts_its_own_values_and_nothing_else`);
  this is the request-side counterpart of the descriptor caps, and the
  gate is the last place a request is seen before dispatch, so a
  validator that let an unchecked value through hands unvalidated data
  straight to an executor. Both caps are
  asserted at their exact boundaries — 1024 description bytes accepted
  and 1025 refused, 32 fields accepted and 33 refused, with the field
  count taken across required *and* optional together rather than per
  bucket (`descriptor_description_and_field_caps_hold_at_their_boundaries`).
  These bound what a plugin can put in a manifest, which is untrusted
  input; the earlier coverage reached neither constant, and an obviously
  valid fixture is three orders of magnitude under the cap. The **name**
  caps are the same story, and they are reached at *two* sites: the tool
  name and each field name both go through the registry's 1–128 rule
  (`descriptor_and_field_names_hold_the_registry_name_rule`, which walks
  every representable byte through the real validator, requires 128 bytes
  to be accepted and 129 refused at both sites, and checks each refusal's
  operator-facing reason against the constant rather than trusting the
  string). The field sentence used to be the only claim in this document
  with no fixture behind it, and deleting the field-name check alone
  would have left the suite green while a plugin shipped a 200-byte
  parameter name.
- `ToolCatalog::build(registry, descriptors)` validates both
  directions: every descriptor names a **committed tool** (unknown →
  `UnknownTool`), and every committed tool has **exactly one**
  descriptor (undescribed → `UndescribedTool`, duplicate →
  `DuplicateTool`) (`catalog_build_fails_in_every_direction`). Providers
  and hooks need no descriptors.
- Discovery is `catalog.iter()`: name, owning plugin, description,
  schema (`discovery_lists_tools_with_owners_and_schemas`).
  Descriptors are host config in v0; manifest-carried schemas
  are future work, not claimed.

## Schema validation (before policy)

`check` validates arguments **before** consulting policy, so a
malformed call is rejected as malformed — never approved, never
asked, never dispatched:

- Args must parse as a top-level JSON object (dependency-free,
  bounded reader; depth cap 32 inherited —
  `the_reader_refuses_nesting_past_thirty_two_levels`), and validation runs before
  policy is consulted at all — a malformed call is never approved, never
  asked, and never reaches an approver
  (`schema_rejects_before_policy_is_consulted`).

  "Bounded" is worth reading precisely: the reader bounds **nesting**
  (32 levels, in both arrays and objects) and bounds nothing else. It
  places no cap on total input size — a very wide flat document parses
  fine. The byte bound lives one layer up, in the frame decoder's
  1 MiB `MAX_FRAME_BYTES`, which is enforced on both encode and decode
  and boundary-tested there. A caller reaching this reader by some route
  that bypasses framing inherits a depth guard and no size guard.
- Required fields present with matching kinds; optional fields, when
  present, match; **unknown fields rejected** (strict: catches agent
  hallucinations at the gate, documented as v0 strictness).
- Kinds: string/integer (`^-?\d+$`)/number/boolean; null and arrays
  never satisfy a typed field. Reason strings are bounded (first
  offending field wins).
- Validation needs booleans and null distinct from arrays, so the
  JSON reader refines literals into `Bool(bool)`/`Null` (arrays stay
  `Ignored`); framing matches are non-exhaustive and unaffected.

## Policy: allow/ask/deny

`ApprovalPolicy { default, per_tool }`: each tool resolves to one
rule, `Deny` > `Ask` > `Allow` by explicitness (per-tool beats
default). Read the parenthetical, not the three names: the **most
explicit** rule wins whatever its value, so a per-tool `Allow` beside a
default `Deny` resolves to `Allow`
(`policy_resolution_is_by_explicitness_not_severity`). A blanket default
is a posture and a per-tool rule is a decision about one tool;
reversing them would make the blanket rule un-overridable, which is not
a policy anyone writes on purpose. All nine default/per-tool pairs are
asserted, because exactly three of them disagree with the naive
severity reading. The gate (`ApprovalGate`) resolves a schema-valid call:

- `Allow` → grant (`AllowedByPolicy`).
- `Ask` → session already approved → grant (`AllowedBySession`);
  else consult the approver hook: approve → remember for the session
  and grant (`AllowedByAsk`); refuse → deny (`DeniedByAsk`); hook
  error → deny fail-closed (`DeniedHookFailed`, reason carried).
- `Deny` → deny (`DeniedByPolicy`); the approver is never consulted
  (a consultation record proves it, not just the decision).
- Headless gate (no approver installed): any `Ask` denies loudly
  (`DeniedHeadless`) — Ask without a decider is not silent approval
  (`headless_ask_denies_loudly_without_a_decider`).
- Unknown tools and schema failures deny before policy
  (`UnknownTool`, `SchemaRejected`).
- A refusal and a hook failure both deny, with the reason carried
  (`refusal_and_hook_failure_prevent_dispatch`).

## Session scope and audit

- The gate instance **is** the session scope: approvals live in the
  gate, die with it. A new session builds a new gate; approvals never
  cross sessions. Deny needs no memory (policy answers every time) —
and a *refusal* leaves no memory either
(`a_refused_call_leaves_no_memory_and_the_next_call_asks_again`).
`session_approved` is the set of tools whose approver said yes, and
membership makes the gate skip the approver entirely, so a tool that got
a no must not appear in it. Recording refusals would look like a
sensible optimisation — the user clearly does not want that tool again —
and the effect would be to convert one decision into a standing policy
the user never set. The test asserts the approver is consulted twice, so
the second question is proven to have been asked rather than inferred
from an empty set.
- Every `check` appends one `ApprovalRecord { seq, tool, plugin,
  decision, detail }` with dense `seq` from 1. The log is the audit
  trail: the owner drains it into the session journal (EVE-19 loop);
  the gate itself persists nothing
  (`audit_log_covers_every_path_with_provenance`). `plugin` is populated
  unevenly, and the exceptions are the point: a call for a tool the
  catalog does not know carries **no** plugin, because none contributed
  it, and saying so is the honest answer where naming a bystander would
  put a wrong owner in a durable log
  (`audit_records_attribute_the_owning_plugin_and_never_a_bystander`).
- `Approver::decide` receives tool, owning plugin, and the
  schema-validated args bytes. It answers approve/refuse/fail; it
  cannot grant beyond one tool, and `Deny`-ruled tools never reach it.
  **One grant, one tool** — a grant is keyed to the tool that was asked
  about, so a second `Ask` tool is put to the approver in its own right
  rather than inheriting the first tool's yes
  (`an_approval_covers_only_the_tool_that_was_asked_about`; the
  `Deny` half is the other direction of the same rule, and the
  remembering behaviour is `ask_approves_once_per_session_then_remembers`).

## Bounds

Descriptors: bounded counts and byte caps above; args bounded by the
1 MiB wire cap upstream. The log grows one small record per check —
session-bounded by construction (gates die with sessions). No sleeps,
no I/O, no threads: the gate is pure decision logic over caller-held
data.
