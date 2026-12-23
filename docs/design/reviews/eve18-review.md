# EVE-18 Review — tool registry and approval policy

Authority: READ ONLY. Zero execution performed (read/grep only, no bash, no cargo, no writes). All verdicts from static inspection of spec + current sources.

## 1. Objective verdicts

- **Discovery — PASS.** `ToolCatalog::build` (`approval.rs:114`) validates both directions: descriptor→committed-tool via `tool_owner` → `UnknownTool`, committed→described via `tool_names` → `UndescribedTool`, intra-batch dup → `DuplicateTool`. Providers/hooks correctly need no descriptors (only `tools` map consulted; `registry.rs:365`). `iter` (`approval.rs:153`) + `get` (`:148`) expose name/owner/descriptor/schema. Test `discovery_lists_tools_with_owners_and_schemas` + `catalog_build_fails_in_every_direction` cover all four build errors.
- **Schema validation before policy — PASS.** `validate_args` (`approval.rs:222`) parses via bounded `parse` (depth 32, `json.rs`), requires top-level `Object` (`approval.rs:225`), checks required then optional via `kind_matches` (`:198-203`), rejects unknown fields. Kinds correct: String→`String`, Boolean→`Bool`, Number→`Number`, Integer→`Number` digits-only; `Null`/`Ignored` fall to `_=>false`, so null/arrays never satisfy — matches spec. Test `schema_rejects_before_policy_is_consulted` proves 8 malformed shapes → `SchemaRejected`, approver never consulted.
- **Allow/ask/deny — PASS.** `rule_for` (`approval.rs:295`) per-tool beats default. `check` (`:444`) → Allow grants `AllowedByPolicy`, Deny records `DeniedByPolicy` without touching approver, Ask delegates to `check_ask` (`:499`). Deny-never-consults proven by `ask_approves_once_per_session` counting approver.
- **Session-scoped approvals — PASS.** Gate instance is scope: `session_approved:BTreeSet<String>` (`:409`), insert only on `Ok(true)` (`:533`), hit → `AllowedBySession` (`:505`). New gate = new session (test re-asks). `set_approver` (`:436`) keeping prior approvals is documented and intended.
- **Auditable decisions — PASS.** Every `check` path calls `record` (`:575`) exactly once (unknown/schema/allow/deny/session/headless/ask/refuse/hook-fail). `seq` dense from 1 (`next_seq:1` at `:420`, `saturating_add`). `log()` + `session_approvals()` (`:600`) expose trail; tests assert `seqs 1..=N` and per-path decisions.
- **Fail-closed dispatch — PASS.** `is_grant` (`:334`) true only for 3 allows. `DeniedByAsk`, `DeniedHookFailed` (`:563`), `DeniedHeadless` (`:521`), `DeniedByPolicy`, `SchemaRejected`, `UnknownTool` all return `Err` — must prevent dispatch. Tests `refusal_and_hook_failure_prevent_dispatch`, `headless_ask_denies_loudly_without_a_decider` assert `Err` + reason carried (`hook wedged`, `headless`) + no session grant.
- **Not OS confinement — PASS.** Module docs (`approval.rs:1-11`) + spec `What this is not` carry ambient-authority disclosure; no API/log/UI copy implies sandbox. Satisfies `wisp-architecture.md:58` invariant.

Prior art / constraints (static): EVE-15 behavior unchanged — `valid_name` same predicate, now `pub(crate)` (`registry.rs:201`), plus additive `tool_names` (`:365`); no stage/activate/unregister edits visible. Framing unaffected — `framing.rs:218,228,329` use `if let`/`let-else`, non-exhaustive, so new `Bool`/`Null` (`json.rs:199-201`, arrays stay `Ignored`) cannot break matches. MSRV: workspace `Cargo.toml:15` `rust-version=1.75`, crate inherits (`wisp-plugin-api/Cargo.toml:4-5`); code uses only let-else/impl-Trait/BTree — 1.75-compatible by inspection. No new deps (only `wisp-core`). Clippy `-D warnings`: no run per authority; inspection shows `Debug` on all public types, no unsafe/unwrap in `approval.rs`, `forbid(unsafe_code)` workspace lint.

## 2. Spec-vs-implementation mismatches

- None blocking. Two strictness notes (P2, report-only): (a) field names must pass `valid_name` — spec lists name rule only for tool names, impl extends it to fields (sensible, undocumented); (b) duplicate-vs-unknown precedence (dup checked before `tool_owner`, so `[unknown, unknown]` yields `UnknownTool` not `DuplicateTool`) — spec silent on precedence; current order reasonable.

## 3. Soundness

- Fail-open paths: none found. No `Ok` on hook `Err`/`false`/`None`.
- Log gaps: none found. All 9 terminal branches record once.
- Session leaks: none found. No statics, no persistence, approvals die with gate.
- Schema bypasses: none found. Unknown→schema→policy order enforced; approver receives post-validation `args` (`ApprovalRequest` `:304`); `Deny` never reaches hook; per-tool rules for unknown names unreachable.
- Non-issue: `seq.saturating_add` duplicates only at `u64::MAX` checks — unreachable in a session; not a finding.

```
BLOCKERS: none
```