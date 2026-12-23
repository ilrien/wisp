# EVE-31 validation — configuration and secret handling

Spec: `docs/design/config-secrets-v0.md`. Crate: `crates/config`
(`src/lib.rs`, `tests/config.rs`), workspace member, std-only.

## What was built

- Strict line parser (`parse_layer`): `section.key = value`,
  `#` comments, blank lines; `MalformedLine` / `DuplicateKey` /
  `UnknownKey` all carry 1-based line numbers. Unknown keys are
  refused, never ignored (schema-before-value).
- Four layers (`LayerKind::Default < User < Project <
  Session`): per-key merge, higher layer replaces. Missing file
  is an empty layer; oversize (`> MAX_CONFIG_BYTES = 32768`),
  non-UTF-8, and (unix) group/other-accessible files are refused
  before/during parse.
- Validation at `resolve()`: `http://` base URL, non-empty model,
  `u64` timeouts with idle clamped to 300000 ms, quota floor
  1 MiB, absolute `plugins.dir`.
- Secrets: raw `api_key` / `secret` / `token` / `password` keys
  are unrepresentable (`UnknownKey` + `_env` hint). Only
  `provider.api_key_env` names a variable; the crate never reads
  the environment — `check_credentials(lookup)` takes an injected
  lookup so tests use fixtures and the host passes
  `std::env::var`. `MissingCredential` names the key/variable.
- Redaction: `redacted_summary()` on both `Config` and
  `EffectiveConfig` renders names only; `EffectiveConfig` holds
  the variable name, never key material.
- No-auto-exec: user-layer `plugins.allow` / `plugins.dir` are
  snapshotted at apply time (a later-merged project layer cannot
  erase the operator's decision — caught live: per-key merge
  overwrote the evidence, fixed with snapshots, pinned by
  `allowlist_trust_ignores_layer_load_order`). Project/session
  suggestions resolve to enabled only with user allowlisting
  (`require_plugin` → `PluginDisabled` otherwise);
  project/session `plugins.dir` is always dropped.

## Deltas fixed during implementation

1. `is_secret_like` initially rejected the legitimate
   `provider.api_key_env` reference form (suffix-strip bug);
   fixed to exempt `*_env` names, pinned by
   `raw_secrets_unrepresentable_in_config`.
2. Per-key merge allowed a project layer to overwrite the user
   allowlist it was checked against; fixed with apply-time
   user-layer snapshots, pinned by load-order test.

## Review round: 4 P2 notes fixed inline (BLOCKERS: none)

- Base-URL depth: `resolve()` now mirrors `parse_target`
  (bare `http://`, missing host, IPv6 literals refused at the
  config gate); pinned by extended `unsafe_defaults` cases.
- `connect_timeout_ms` ranged to `1..=300000`
  (`MAX_CONNECT_TIMEOUT_MS`); spec updated.
- Spec redaction drift corrected: `EffectiveConfig` holds only
  the variable name under derived `Debug` (no `<redacted>`
  literal; leak-sweep test proves name-only).
- `InvalidValue` carries the 1-based file line (rendered
  `path:line`); `require_plugin` propagates resolve errors
  instead of masking them as `PluginDisabled`; pinned by
  `file_layer_value_errors_carry_path_and_line` and the broken-
  config `require_plugin` case.

Gates rerun after fixes: 5/5 plain + traced, 296 passed 0 failed;
evidence `sha256.txt` repinned (11 files).

## Test inventory (`tests/config.rs`, 12 tests + 1 unit)

Precedence per-key merge; line-numbered malformed/duplicate/
unknown (+ session sets); unsafe defaults (empty model, https
URL, sub-floor quota, relative dir, over-clamp idle); missing
credentials (unset ref, absent var, empty secret, present
passes); summary/error redaction; secret-like key rejection;
repo-suggested no-exec (disabled, dir dropped, user approval
enables, user dir honored); missing-file empty / oversize
refused; unix permission refusal; journal-leak error-map sweep.
