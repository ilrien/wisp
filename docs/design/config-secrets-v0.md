# Configuration and secret handling v0 (`config`)

Layered, validated configuration with environment-held secrets.
Config files hold non-secret settings only; credentials live in
the environment and are referenced by name. Nothing in any config
layer can cause a plugin binary to execute on its own.

## Path overrides

The host picks the path of every file layer, and three environment
variables name the paths the host would otherwise derive:

- `WISP_CONFIG_FILE` — the user layer's file. The production
  default is `~/.config/wisp/config`.
- `WISP_PROJECT_CONFIG_FILE` — the project layer's file. The
  production default is `<project>/.wisp/config`.
- `WISP_CREDENTIALS_FILE` — the credential store. The production
  default is `~/.config/wisp/credentials.env`.

An override changes which file the layer is read from, and so which
file the size and permission gates apply to: the gates run against
the file the override names, not against the default path. The
sibling designs name their own overrides the same way
(`docs/design/safety-yolo-v0.md` for `WISP_TRUST_FILE`,
`docs/design/fleet-share-v0.md` for `WISP_SHARE_TRUST_FILE`).

## Layers (lowest precedence first)

1. **Built-in defaults** — compiled into `config`
   (`Config::default()`). Safe values only: no provider
   credential, no plugin binaries, loopback-only provider URL.
2. **User layer** — one file, explicit path passed by the host
   (production default `~/.config/wisp/config`; tests pass temp
   paths). Operator-owned trust root.
3. **Project layer** — one file, explicit path passed by the host
   (production default `<project>/.wisp/config`). Untrusted:
   checked into repos, may be attacker-controlled.
4. **Session layer** — in-memory overrides supplied by the host
   for one run (CLI flags, host decisions). Never read from disk
   implicitly.

Merge is per-key; a higher layer replaces the whole value for a
key it sets. A higher layer cannot delete a key, only replace it
(`precedence_user_project_session_per_key`). Unknown sections or keys
in any layer are a load error
(schema-before-value, per the EVE-18 doctrine), never silently
ignored (`unsafe_defaults_refused_with_actionable_errors`).

## Format

Line-based `section.key = value`, UTF-8, `\n`-terminated lines:

```text
# comment to end of line; blank lines ignored
provider.base_url = http://127.0.0.1:8080/v1
provider.model = mock-chat
provider.api_key_env = WISP_API_KEY
provider.idle_timeout_ms = 30000
plugins.allow = wisp-fs, wisp-bash
session.quota_bytes = 1073741824
```

- Keys are exactly the documented set below; anything else is
  `UnknownKey`. Sections are `provider`, `plugins`, `session`,
  `policy`.
- Values: bare strings (no quoting, no escapes), integers
  (`0-9+` only), booleans (`true`/`false`). Surrounding
  whitespace trimmed; inner whitespace kept verbatim.
- Duplicate key in one file is `DuplicateKey`. A line without
  `=` (other than blank/comment) is `MalformedLine`; both carry
  the 1-based line number (`malformed_duplicate_unknown_carry_line_numbers`,
  with the path and line in the rendered error
  (`file_layer_value_errors_carry_path_and_line`)).
- File cap `MAX_CONFIG_BYTES = 32768`; larger files are refused
  before parsing. Missing file is NOT an error: that layer is
  simply empty (explicit paths that fail to read for other
  reasons are `Io` errors)
  (`missing_file_is_empty_layer_oversize_refused`).

  **That `Io` half was asserted nowhere** — `ConfigError::Io` appeared
  in none of this crate's four test files, so the line between "normal
  and silent" and "the operator's settings are not being applied" was
  untested.
  `a_missing_config_layer_is_empty_but_an_unreadable_one_is_an_error`
  pins both sides: a missing file leaves the built-in defaults exactly
  as a pristine `Config::default()`, while a mode-000 file, or a
  directory at the config path, is `Io` naming the path. Collapsing
  the two would let Wisp start with the user's configuration silently
  ignored.

## Settings

`provider.base_url` (default `http://127.0.0.1:1/` — unroutable,
never a real endpoint by accident; loopback on the reserved port 1,
pinned by `the_default_base_url_is_loopback_on_a_reserved_port`).
**The default is deliberately not the endpoint in this doc's own
example block above** (`http://127.0.0.1:8080/v1`): aligning them
would point every unconfigured session at whatever answers on 8080,
turning a fail-closed default into a silent local connection).
`provider.model` (default
empty = unset), `provider.api_key_env` (default empty = unset),
`provider.connect_timeout_ms` (default 10000, range
`1..=300000`),
`provider.idle_timeout_ms` (default 30000, **ranged `1..=300000` and
refused outside that range, not clamped** — this doc previously said
"clamped to 300000 per the EVE-26 bound", and nothing implemented a
clamp; an over-large value is `InvalidValue` and the layer does not
load, exactly as `connect_timeout_ms` behaves),
`plugins.allow` (default empty;
comma-separated plugin names), `plugins.dir` (default empty;
absolute directory holding plugin binaries),
`tools.builtins` (default empty = all optional built-ins disabled;
comma-separated optional built-in names from the fixed set, currently
`diagnostics`, `ask_question`, `web_fetch`, `web_search`, and `schedule`;
**user layer
only** — a project-layer value is retained only to report that the
suggestion is ignored, never applied; an empty value disables optional
built-ins),
`web.url_policy` (default `any`; `any` or `seen-only`; **user layer
only**; the `tool/web_fetch` URL admission policy — `seen-only` admits
only canonical URLs seen in direct user messages or successful
`tool/web_search` results, while the SSRF address guard always applies
under both values),
`web.search_endpoint` (default empty = no search provider configured;
absolute `http://` or `https://` URL of the operator's search provider,
up to 2048 bytes, no userinfo, fragment, backslash, whitespace, or
control bytes; loopback is allowed because the operator chose it;
**user layer only**), `web.search_api_key_env` (default empty; plain
environment variable name; its value is read at call time and sent only
as a `Bearer` token to the configured search endpoint, never stored in
config or journaled; **user layer only**),
`tools.surface` (default empty = nothing surfaced; comma-separated
exact tool names that join the advertised list from deferred tools,
1–32 names under the identifier rule; **user layer only** — a
project-layer value is retained only to report that the suggestion is
ignored, never applied; an invalid value stops session startup),
`session.quota_bytes` (default 1073741824 = 1 GiB, minimum
1048576), `policy.deny_tools` (default empty; comma-separated exact
names that are the CLI's only tool denials — the host ships no
built-in deny list; user and project lists union;
`*` and `?` are literal characters, not patterns),
`policy.approval` (default omitted = `never`; the agent-wide approval
shape) and `policy.approval.<tool-name>` (the tool's own shape), each
one of `never`, `always`, `once`, `auto`, `steered`; **user layer
only** — a project-layer value is retained only to report that the
suggestion is ignored, never applied (see
[`tool-approval-shapes-v0.md`](tool-approval-shapes-v0.md)),
`ui.completion_rows` (default 8, **clamped to 3–20** rather than
refused: the completion list's visible height is the operator's taste,
and the surface gets the last word on what it can draw — a list that
promises more rows than the terminal has would cover the transcript).
The legacy `policy.destructive_ask` key is accepted only as a
migration no-op; it no longer changes tool approval and the CLI emits
a deprecation notice. There is no `policy.allow_tools` grant list.

Validation (`InvalidValue`, naming the key and the constraint):

- `base_url` must start with `http://` (`https://`, empty host,
  IPv6 literals refused, mirroring `provider`).
- `model` must be non-empty before a provider can be resolved.
- Timeouts must parse as `u64` milliseconds within `1..=300000` —
  both ends inclusive, both bounds shared by
  `connect_timeout_ms` and `idle_timeout_ms`, and neither value is
  clamped; `quota_bytes` must parse as `u64` and be `>= 1048576`,
  minimum inclusive. Pinned by
  `both_timeouts_are_ranged_and_quota_has_an_inclusive_floor`.
- `plugins.dir`, when set, must be absolute.
- `tools.builtins` must name only supported optional built-ins
  (`diagnostics`, `ask_question`, `web_fetch`, `web_search`, `schedule`);
  empty
  entries, duplicates, and unknown names are `InvalidValue` naming the
  user file and line. A project-layer value is ignored with a notice and
  never enables anything; callers degrade an invalid user value to
  disabled with a session notice instead of failing startup. Optional
  built-ins are host capabilities outside the default loadout bundle and
  follow the same operator-consent rule as user-layer plugin composition.
- `web.url_policy` must be `any` or `seen-only`; `web.search_endpoint` is
  validated as an absolute `http://`/`https://` URL with a non-empty host
  under the syntax bounds above (including the 2048-byte cap);
  `web.search_api_key_env` must be a plain environment identifier. All
  three are user-layer only: a project-layer suggestion is ignored with a
  notice, and an invalid user value degrades the web tools to disabled
  with one session notice instead of failing startup (the same
  degrade-with-notice rule as `tools.builtins`).
- `policy.approval` and `policy.approval.<tool-name>` must carry one of
  the five shape words; an unknown word is `InvalidValue` naming the
  available shapes, a malformed tool key is refused, and an invalid
  user value stops session startup rather than dropping a gate. A
  project-layer shape suggestion is ignored with one notice and never
  changes the live approval posture.
- `policy.deny_tools` must contain nonempty, valid exact tool names;
  empty list entries are refused. Names are deduplicated and sorted,
  but wildcard-looking characters remain literal. `policy.allow_tools`
  is an `UnknownKey`: config can add restrictions, never grants.
- `policy.destructive_ask` is accepted for compatibility but ignored;
  it has no boolean parsing or approval effect.
- `ui.completion_rows` must parse as a row count. A value outside
  3–20 is **clamped**, not refused: the key is a taste, and the
  surface cannot draw a list of one row or of a hundred. A value that
  is not a number at all keeps the default and says so in the
  session's first paint.
- `api_key = <literal>` is not a setting at all: any key ending
  in `api_key`, `secret`, `token`, or `password` is `UnknownKey`
  with a hint pointing at the `*_env` form. Raw secrets in config
  files are unrepresentable by construction
  (`raw_secrets_unrepresentable_in_config` — every such key is refused,
  and the `_env` reference form itself parses).

## Secrets

`provider.api_key_env` names one environment variable. At
resolution time the host reads that variable itself via
`secret_env_var()` (which returns the name, never the value);
`config` never calls `std::env::var` on it, so library code
never holds key material. Resolution fails closed:

- Unset or empty variable → `MissingCredential`, naming the
  variable and the config key that referenced it.
- `api_key_env` unset → `MissingCredential` naming the config
  key, not the environment.

Both directions fail closed (`missing_credentials_fail_closed`).

Redaction: `EffectiveConfig` holds only the credential variable's
*name* (derived `Debug`, no secret field to print), so there is
no accessor that leaks key material — the host moves the value
straight into `ProviderConfig`. `redacted_summary()` renders every
layer, every key, and every value except secrets
(`summaries_and_errors_redact_secrets`). No secret value is
ever written to the journal: journaled facts contain at most the
env var *name*, and the error map has no surface that could carry one
(`error_map_proves_no_journal_leak_surface`).

Unix file permission check: a user- or project-layer file that
is group/other-readable or writable is refused with
`UnsafePermissions` (octal mode in the message) before parsing
(`group_readable_config_refused_before_parsing` — refused *before*
parsing, so a permissive file never gets to influence a value).
Secrets-adjacent settings deserve no weaker posture. **Test
fixtures do not pass with default umasks** — this doc previously said
they did, and they do not: under the common `umask 022` a written file
lands at `0644` and the load is refused with `UnsafePermissions`
before its content is ever read, so every fixture has to `chmod 0600`
explicitly. Pinned alongside the inclusive file cap by
`config_cap_is_inclusive_and_fixtures_need_explicit_0600`, which also
covers `MAX_CONFIG_BYTES = 32768` being accepted at exactly its value
— `missing_file_is_empty_layer_oversize_refused` proves only the byte
over.

## No automatic execution of repo-suggested plugins

A project-layer file may suggest plugins, but suggestions never
execute:

- `plugins.allow` entries from the project or session layer take
  effect only when each name is ALSO present in the user layer's
  `plugins.allow`. A repo that adds itself to `plugins.allow`
  without operator approval resolves to disabled
  (`PluginDisabled`), with the reason naming the missing
  user-layer allowlisting. The user-layer allowlist is snapshotted
  at apply time, so a project layer merged later cannot erase the
  operator's decision from the merged view
  (`allowlist_trust_ignores_layer_load_order`).
- `plugins.dir` from the project or session layer is ignored
  unless the user layer also sets `plugins.dir`; the effective
  binary directory always comes from the user layer (or stays
  unset). A repo can never redirect binary resolution
  (`repo_suggested_plugins_never_execute` for the project half, and
  `a_session_layer_plugin_dir_never_reaches_the_effective_config`
  for the session half — the layer that *wins* the per-key merge by
  design, and the one the contract sentence actually guards).
- Even when enabled, config never spawns anything: it resolves
  to paths/names the host then activates through the normal
  registry + approval path. There is no "run on load" hook, no
  command field, no auto-start flag — such keys do not exist and
  are rejected as `UnknownKey`.

## Errors

`ConfigError::{Io, TooLarge, MalformedLine{line}, DuplicateKey{key,line}, UnknownKey{key,line,line_hint}, InvalidValue{key,reason}, MissingCredential{key,var}, UnsafePermissions{path,mode}, PluginDisabled{name}}`.
Seven of the nine variants carry the file path and render as
`config <path>:<line>: <message>` or `config <path>: <message>`, so a
malformed file is actionable without opening it in a second tool.
**The exception is two specific variants, not "pure session-layer
failures"** — this doc previously said the latter, and it does not
hold. `MissingCredential` renders `config: ` followed by the quoted key
and variable, and `PluginDisabled` renders
`plugin ` followed by the quoted plugin name and a note that it is
"project/session layer"; neither carries a path.
Neither is a session-layer failure either: `resolve()` raises
`MissingCredential` for a **config file** that omits
`provider.api_key_env`, and `PluginDisabled`'s own message says
"project/session layer". Both still name the thing to act on — the
config key, the variable, the plugin name — so the diagnostic is
usable; only the path is absent
(`only_two_config_errors_render_without_a_file_path_and_neither_is_session_only`).
