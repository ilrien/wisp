# EVE-15 review — transactional plugin registration

**Verdict: OK**
**BLOCKERS: none.**

## Verification (spec `docs/design/transactional-registration-v0.md`)

1. **Staged vs committed discipline — PASS.** `stage` takes `&self`, validates shape only, mutates nothing (`crates/pluginapi/src/registry.rs:211-243`). `activate` checks arity before any activator runs (`:250-257`), rolls back on activator failure (`:259-271`), checks collisions before any index mutation (`:275-290`), commits as one batch (`:292-304`). Proven by `tests/registry.rs`: `partial_activation_rolls_back_without_ghosts`, `name_collision_disposes_staged_and_keeps_owner`, `manifest_shape_refused_before_any_activation` (ran-flag proves no activator ran on arity mismatch).
2. **Reverse-order exactly-once disposal — PASS.** Rollback via `dispose_reverse` pop-loop discarding errors per contract (`src/registry.rs:364-368`); collision path disposes staged vec the same way (`:279-280`); `unregister` pops owned resources (`:321-326`). `Box<Self>` consumption makes retry/skip unrepresentable. Logs assert exact order: `h1,pr1,t1` happy path; `t1`-only rollback with third activator never run; `t3,t2,t1` despite failure; `b2,shared` on collision; `102,101` child kills.
3. **No ghosts — PASS.** `unregister` removes tools/providers/hooks from every index *before* disposing (`:312-319`), so failing disposers can't leave callables. Rollback/collision return before any `index.insert`. Tests assert owners `None`, `is_registered false`, earlier plugin (`steady`/`shared`) untouched, second `unregister` → `UnknownPlugin`.
4. **Provenance — PASS.** All 7 `RegistryError` variants carry `plugin: PluginId`; every `Display` arm renders `"plugin {plugin}:"` first (`:147-192`). Tests assert `to_string()` contains plugin id plus contribution/reason/owner/describe strings.
5. **No real subprocesses — PASS.** `grep Command|std::process|tokio::process|spawn|Child|kill` over `crates/pluginapi/src` hits nothing; `tests/registry.rs` hits only `FakeChild`/`FakeHandle` and a helper named `spawning` plus an `"exec missing"` reason string — no `Command`, `Stdio`, or process spawn. Matches v0 fake-handle model (real supervision EVE-16).
6. **Bounded / MSRV / lints — PASS.** `valid_name` enforces 1–128 bytes printable-ASCII minus `"`/`\` (`:199-209`); all paths O(n) + O(log n) map ops, `Vec::with_capacity`, no threads/sleeps/recursion/`unsafe`/`unwrap`/`panic` in `registry.rs`. Workspace `rust-version = "1.75"` (`Cargo.toml`), code uses only `let-else` (1.65) + `BTreeMap/Set`; workspace lints `unsafe_code = "forbid"`. `gates.log`: 5/5 PASS (fmt/check/clippy/test/msrv), 134 workspace tests (128 + 6 new), 0 fail.

## Non-blocking note (P2, out of scope, no action for merge)

- Same-`PluginId` double-`activate` with disjoint names would `insert` over `plugins` (`src/registry.rs:296`) without disposing the prior entry's resources or removing its index rows. Spec is silent on re-registration and no test exercises it; suggest documenting "unregister before re-register" or returning a provenanced error as follow-up. Not reachable under the specified single-registration lifecycle; all six mandated checks hold.