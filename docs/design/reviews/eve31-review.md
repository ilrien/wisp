# EVE-31 Review — configuration and secret handling

**Scope:** `docs/design/config-secrets-v0.md`, `crates/config/src/lib.rs`,
`crates/config/tests/config.rs`, `docs/design/reviews/eve31-validation.md`,
`docs/design/reviews/eve31-evidence/` (gates.log, gates-traced.log, sha256.txt, vendor-tree.txt).
**Verdict: OK — no blockers.** All six tasked checks pass; remaining items are P2 notes.

## Correct (with evidence)

- **Unknown keys refused, line numbers present.** `parse_layer` rejects `!is_known || is_secret_like` as
  `UnknownKey{line}` (`lib.rs:218`); `set_session` same with `<session>:0` (`lib.rs:327`).
  `MalformedLine/DuplicateKey/UnknownKey` all carry 1-based `line` and render `config <path>:<line>: …`.
  Covered by `malformed_duplicate_unknown_carry_line_numbers` and `raw_secrets_unrepresentable_in_config`.
- **Per-key merge precedence correct.** `apply_layer` does `values.insert(...)` whole-value replace
  (`lib.rs:303`); no delete API exists. `precedence_user_project_session_per_key` proves
  project-wins-over-user, user-only-key-survives, session-wins-over-both, with `get()` layer attribution.
- **No-auto-exec airtight, both load orders.** Trust snapshots update only on `kind == User`
  (`lib.rs:287-297`); `resolve()` intersects merged `plugins.allow` against `user_allow` and takes
  `plugins_dir` solely from `user_dir` (`lib.rs:493-507`), dropping project/session suggestions.
  Attacker controls file content, never the caller-supplied `LayerKind`, so forge/erase via content is
  impossible. `allowlist_trust_ignores_layer_load_order` pins user→project and project→user;
  `repo_suggested_plugins_never_execute` pins disabled-by-default, dir-dropped, user-approval-enables,
  user-dir-honored. `set_session` never touches snapshots, so session suggestions are conservatively gated too.
- **Secrets never held; redaction complete.** No `std::env::var` call in `src/lib.rs` (only a doc-comment
  mention); `check_credentials(lookup)` takes an injected lookup. `EffectiveConfig` holds only
  `api_key_env` (the *name*). `redacted_summary()` on both types renders names only; `Display` for
  `MissingCredential` names var, never value. `error_map_proves_no_journal_leak_surface` sweeps
  `Display` + `Debug` over fixtures and asserts the secret string appears nowhere.
- **Unsafe defaults refused (all 7 required).** Empty model, `https://`, sub-floor quota (<1048576),
  relative `plugins.dir`, over-clamp idle (>300000), open perms (`mode & 0o077`, `lib.rs:380`, unix),
  oversize (`>32768`, `lib.rs:365`) — each returns `InvalidValue`/`UnsafePermissions`/`TooLarge` naming
  the key, pinned by `unsafe_defaults_refused_with_actionable_errors`,
  `group_readable_config_refused_before_parsing`, `missing_file_is_empty_layer_oversize_refused`.
  Missing file = empty layer (not error) as specified.
- **Std-only, MSRV-safe, no new deps.** `crates/config/Cargo.toml` has zero `[dependencies]`;
  `lib.rs` imports only `std::{collections, fmt, path, fs}`; `vendor-tree.txt` lists only `wisp-config`;
  `gates.log`/`gates-traced.log`: fmt/check/clippy/test/msrv all PASS, incl. `cargo +1.75.0 check`
  matching workspace `rust-version = "1.75"`. Full workspace suite green (11+1 wisp-config tests).

## Findings (all P2, non-blocking)

- **P2 — `base_url` depth gap vs spec/provider.** Spec promises empty-host and IPv6-literal refusal
  "mirroring wisp-provider", and the `InvalidValue` message repeats it (`lib.rs:447-450`), but `resolve()`
  checks only `starts_with("http://")` (`lib.rs:444`). `http://`, `http:///`, `http://[::1]/` pass config
  and fail later in `wisp-provider/src/openai.rs:38-63` (`empty…/missing host/IPv6…`). Fail-closed
  downstream, but config gate overclaims. Fix: replicate the three provider checks (or delegate) in `resolve()`.
- **P2 — `connect_timeout_ms` has no range check.** `lib.rs:459` parses `u64` only; `0`/`u64::MAX` pass,
  while spec says "timeouts … within range" (only idle is ranged, `lib.rs:460-467`). `0` fails closed
  downstream; still, add `1..=` bound or document why unbounded is safe.
- **P2 — Spec/code doc drift on redaction.** Spec claims "`ResolvedConfig` has a manual `Debug` impl that
  prints `<redacted>`"; code has `EffectiveConfig` with `#[derive(Debug)]` (`lib.rs:574`) and no literal
  `<redacted>` anywhere. Safe in practice (struct holds only the var *name*, proven by the leak-sweep test),
  but rename the spec type and describe derive-plus-name-only instead of `<redacted>`.
- **P2 — `InvalidValue` omits line number; `require_plugin` masks resolve errors.** `Display` renders
  `config <path>: invalid…` without `:line` (`lib.rs:140-146`) though per-key line numbers exist in the
  `values` map; and `require_plugin` maps *any* `resolve()` failure to `PluginDisabled` (`lib.rs:531-538`),
  e.g. empty model + bad plugin reports allowlisting instead of the model error. Both fail closed;
  thread the line through and preserve the underlying error as context.

## Evidence notes

- `gates.log` + `gates-traced.log`: identical green runs (fmt/check/clippy/test/msrv PASS).
  Only msrv warning is a pre-existing redundant `Read` import in `wisp-conformance` fixture, unrelated.
- `sha256.txt` pins spec/crate/tests/workspace manifests + logs; `vendor-tree.txt` confirms zero deps.
  Deltas in `eve31-validation.md` (secret-`_env` exemption, snapshot fix) match the code and are pinned by tests.

BLOCKERS: none