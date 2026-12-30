//! EVE-31 integration gate: layered precedence, validation,
//! secrets, redaction, and no automatic execution of
//! repo-suggested plugins. Temp files only; no environment
//! mutation (credential lookups use injected fixtures).
#![allow(clippy::unwrap_used)]

use config::{
    parse_layer, Config, ConfigError, EffectiveConfig, LayerKind, DEFAULT_BASE_URL,
    MAX_CONFIG_BYTES,
};
use pluginapi::registry::HookClass;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-config-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// Minimal valid settings; callers overlay what they test.
fn base() -> Config {
    let mut config = Config::default();
    config.set_session("provider.model", "mock-chat").unwrap();
    config
        .set_session("provider.api_key_env", "WISP_TEST_API_KEY")
        .unwrap();
    config
}

fn lookup(var: &str) -> Option<String> {
    if var == "WISP_TEST_API_KEY" {
        Some("fixture-secret-that-must-never-leak".to_string())
    } else {
        None
    }
}

#[test]
fn precedence_user_project_session_per_key() {
    let root = scratch("precedence");
    let user = root.join("user");
    let project = root.join("project");
    write(
        &user,
        "provider.model = user-model\nprovider.idle_timeout_ms = 1000\n",
    );
    write(
        &project,
        "provider.model = project-model\nsession.quota_bytes = 2097152\n",
    );
    let mut config = Config::default();
    config.load(&user, LayerKind::User).unwrap();
    config.load(&project, LayerKind::Project).unwrap();
    // Project wins over user for the shared key; the user-only key survives.
    assert_eq!(
        config.get("provider.model"),
        Some(("project-model", LayerKind::Project))
    );
    assert_eq!(
        config.get("provider.idle_timeout_ms"),
        Some(("1000", LayerKind::User))
    );
    // Session wins over both.
    config
        .set_session("provider.model", "session-model")
        .unwrap();
    assert_eq!(
        config.get("provider.model"),
        Some(("session-model", LayerKind::Session))
    );
    config
        .set_session("provider.api_key_env", "WISP_TEST_API_KEY")
        .unwrap();
    let effective = config.resolve().unwrap();
    assert_eq!(effective.model, "session-model");
    assert_eq!(effective.idle_timeout_ms, 1000);
    assert_eq!(effective.quota_bytes, 2097152);
}

#[test]
fn malformed_duplicate_unknown_carry_line_numbers() {
    let path = PathBuf::from("proj");
    let error = parse_layer("provider.model = ok\nno-equals-here\n", &path).unwrap_err();
    assert!(
        matches!(error, ConfigError::MalformedLine { line: 2, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("proj:2"), "{error}");

    let error = parse_layer("provider.model = a\nprovider.model = b\n", &path).unwrap_err();
    assert!(
        matches!(error, ConfigError::DuplicateKey { line: 2, .. }),
        "{error}"
    );

    let error = parse_layer("loop.max_turns = 9\n", &path).unwrap_err();
    assert!(
        matches!(error, ConfigError::UnknownKey { line: 1, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("loop.max_turns"), "{error}");

    // Session-layer sets reject unknown keys too.
    let mut config = Config::default();
    let error = config.set_session("loop.max_turns", "9").unwrap_err();
    assert!(matches!(error, ConfigError::UnknownKey { .. }), "{error}");
}

#[test]
fn unsafe_defaults_refused_with_actionable_errors() {
    // Empty model is an unsafe default: resolution names the key.
    let config = Config::default();
    let error = config.resolve().unwrap_err();
    assert!(matches!(error, ConfigError::InvalidValue { .. }), "{error}");
    assert!(error.to_string().contains("provider.model"), "{error}");

    // `https://` resolves since EVE-54 (the adapter upgrades with
    // vendored rustls); a non-HTTP scheme is still refused.
    let mut config = base();
    config
        .set_session("provider.base_url", "https://example.com/v1")
        .unwrap();
    assert!(
        config.resolve().unwrap().base_url == "https://example.com/v1",
        "https resolves"
    );
    let mut config = base();
    config
        .set_session("provider.base_url", "ftp://example.com/v1")
        .unwrap();
    let error = config.resolve().unwrap_err();
    assert!(error.to_string().contains("provider.base_url"), "{error}");
    assert!(error.to_string().contains("http://"), "{error}");

    // Quota below the 1 MiB floor is refused.
    let mut config = base();
    config.set_session("session.quota_bytes", "1024").unwrap();
    let error = config.resolve().unwrap_err();
    assert!(error.to_string().contains("session.quota_bytes"), "{error}");

    // A relative plugin directory is refused.
    let mut config = base();
    config.set_session("plugins.dir", "relative/dir").unwrap();
    let error = config.resolve().unwrap_err();
    assert!(error.to_string().contains("plugins.dir"), "{error}");

    // Idle timeout past the range is refused (there is no clamp).
    let mut config = base();
    config
        .set_session("provider.idle_timeout_ms", "999999999")
        .unwrap();
    let error = config.resolve().unwrap_err();
    assert!(
        error.to_string().contains("provider.idle_timeout_ms"),
        "{error}"
    );

    // Connect timeout is ranged too: zero and absurd pass nowhere.
    let mut config = base();
    config
        .set_session("provider.connect_timeout_ms", "0")
        .unwrap();
    let error = config.resolve().unwrap_err();
    assert!(
        error.to_string().contains("provider.connect_timeout_ms"),
        "{error}"
    );

    // Base URLs fail at the config gate exactly like the provider
    // refuses them: bare scheme, missing host, IPv6 literals.
    for url in ["http://", "http:///prefix", "http://[::1]/v1"] {
        let mut config = base();
        config.set_session("provider.base_url", url).unwrap();
        let error = config.resolve().unwrap_err();
        assert!(
            error.to_string().contains("provider.base_url"),
            "{url}: {error}"
        );
    }
    // A loopback URL with a port resolves fine.
    let mut config = base();
    config
        .set_session("provider.base_url", "http://127.0.0.1:8080/v1")
        .unwrap();
    assert_eq!(
        config.resolve().unwrap().base_url,
        "http://127.0.0.1:8080/v1"
    );
}

#[test]
fn file_layer_value_errors_carry_path_and_line() {
    let root = scratch("lines");
    let user = root.join("user");
    write(
        &user,
        "provider.model = m\nprovider.api_key_env = WISP_TEST_API_KEY\nsession.quota_bytes = 1024\n",
    );
    let mut config = Config::default();
    config.load(&user, LayerKind::User).unwrap();
    let error = config.resolve().unwrap_err();
    let text = error.to_string();
    assert!(text.contains("session.quota_bytes"), "{text}");
    assert!(text.contains(":3:"), "{text}");
}

#[test]
fn missing_credentials_fail_closed() {
    // api_key_env itself unset: names the config key.
    let mut config = Config::default();
    config.set_session("provider.model", "m").unwrap();
    let error = config.resolve().unwrap_err();
    assert!(
        matches!(error, ConfigError::MissingCredential { .. }),
        "{error}"
    );
    assert!(
        error.to_string().contains("provider.api_key_env"),
        "{error}"
    );

    // Referenced variable absent from the lookup: names the variable.
    let mut config = base();
    config
        .set_session("provider.api_key_env", "WISP_NO_SUCH_VAR")
        .unwrap();
    let effective = config.resolve().unwrap();
    let error = effective.check_credentials(&lookup).unwrap_err();
    assert!(
        matches!(error, ConfigError::MissingCredential { .. }),
        "{error}"
    );
    assert!(error.to_string().contains("WISP_NO_SUCH_VAR"), "{error}");

    // Empty secret is as bad as missing.
    let effective = base().resolve().unwrap();
    let error = effective
        .check_credentials(&|_| Some(String::new()))
        .unwrap_err();
    assert!(
        matches!(error, ConfigError::MissingCredential { .. }),
        "{error}"
    );

    // Present secret passes without entering the config.
    base()
        .resolve()
        .unwrap()
        .check_credentials(&lookup)
        .unwrap();
}

#[test]
fn summaries_and_errors_redact_secrets() {
    let secret = "fixture-secret-that-must-never-leak";
    let config = base();
    let summary = config.redacted_summary();
    assert!(!summary.contains(secret), "{summary}");
    assert!(summary.contains("WISP_TEST_API_KEY"), "{summary}");

    let effective: EffectiveConfig = config.resolve().unwrap();
    let summary = effective.redacted_summary();
    assert!(!summary.contains(secret), "{summary}");
    assert!(summary.contains("WISP_TEST_API_KEY"), "{summary}");
    // The only credential surface is the variable name.
    assert_eq!(effective.secret_env_var(), "WISP_TEST_API_KEY");

    // Missing-credential errors name the variable, never a value.
    let error = effective.check_credentials(&|_| None).unwrap_err();
    let text = error.to_string();
    assert!(text.contains("WISP_TEST_API_KEY"), "{text}");
    assert!(!text.contains(secret), "{text}");
}

#[test]
fn deny_tools_merge_additively_and_are_named_in_the_summary() {
    let mut config = base();
    config.apply_layer(
        parse_layer(
            "policy.deny_tools = tool/one, tool/shared\n",
            Path::new("user"),
        )
        .unwrap(),
        LayerKind::User,
    );
    config.apply_layer(
        parse_layer(
            "policy.deny_tools = tool/two, tool/shared\n",
            Path::new("project"),
        )
        .unwrap(),
        LayerKind::Project,
    );
    config
        .set_session("policy.deny_tools", "tool/session")
        .unwrap();

    let expected = vec![
        "tool/one".to_string(),
        "tool/session".to_string(),
        "tool/shared".to_string(),
        "tool/two".to_string(),
    ];
    assert_eq!(config.denied_tools().unwrap(), expected);
    let effective: EffectiveConfig = config.resolve().unwrap();
    assert_eq!(effective.deny_tools, expected);
    assert!(
        effective
            .redacted_summary()
            .contains("deny_tools=[tool/one,tool/session,tool/shared,tool/two]"),
        "the effective restrictive list is auditable"
    );
}

#[test]
fn deny_tools_requires_nonempty_valid_exact_names() {
    for value in [",tool/one", "tool/one,,tool/two", "tool/\u{0001}"] {
        let mut config = base();
        config.set_session("policy.deny_tools", value).unwrap();
        let error = config.denied_tools().expect_err("invalid name must fail");
        assert!(error.to_string().contains("policy.deny_tools"), "{error}");
    }
    let mut config = base();
    config
        .set_session("policy.deny_tools", "tool/*, tool/?")
        .unwrap();
    assert_eq!(
        config.denied_tools().unwrap(),
        vec!["tool/*".to_string(), "tool/?".to_string()],
        "glob characters remain literal names, not patterns"
    );

    let error = parse_layer("policy.allow_tools = tool/one\n", Path::new("config"))
        .expect_err("configuration has no grant-list setting");
    assert!(matches!(error, ConfigError::UnknownKey { .. }), "{error}");
}

#[test]
fn raw_secrets_unrepresentable_in_config() {
    for key in [
        "provider.api_key",
        "provider.token",
        "service.password",
        "x.secret",
        "provider.api_key_env_extra",
    ] {
        let line = format!("{key} = hunter2\n");
        let error = parse_layer(&line, Path::new("c")).unwrap_err();
        assert!(
            matches!(error, ConfigError::UnknownKey { .. }),
            "{key}: {error}"
        );
        if key.ends_with("_env_extra") {
            continue;
        }
        assert!(error.to_string().contains("_env"), "{key}: {error}");
    }
    // The _env reference form itself parses fine.
    let entries = parse_layer("provider.api_key_env = WISP_X\n", Path::new("c")).unwrap();
    assert_eq!(entries[0].key, "provider.api_key_env");
}

#[test]
fn repo_suggested_plugins_never_execute() {
    let root = scratch("noautoexec");
    let project = root.join("project");
    // A hostile repo allowlists itself and redirects the binary dir.
    write(
        &project,
        "plugins.allow = wisp-evil\nplugins.dir = /tmp/wisp-evil-bin\n",
    );
    let mut config = base();
    config.load(&project, LayerKind::Project).unwrap();

    // Without user allowlisting the suggestion resolves to disabled.
    assert_eq!(config.disabled_suggestions(), vec!["wisp-evil".to_string()]);
    let error = config.require_plugin("wisp-evil").unwrap_err();
    assert!(
        matches!(error, ConfigError::PluginDisabled { .. }),
        "{error}"
    );
    assert!(error.to_string().contains("user"), "{error}");
    // A broken config reports its own error, never a misleading
    // allowlisting hint.
    let broken = Config::default();
    let error = broken.require_plugin("wisp-evil").unwrap_err();
    assert!(matches!(error, ConfigError::InvalidValue { .. }), "{error}");
    assert!(error.to_string().contains("provider.model"), "{error}");

    let effective = config.resolve().unwrap();
    assert!(effective.plugins_allow.is_empty());
    // The repo's binary directory is dropped, not honored.
    assert_eq!(effective.plugins_dir, None);

    // Operator approval in the user layer enables the name but the
    // binary directory still comes from the user layer only.
    let user = root.join("user");
    write(&user, "plugins.allow = wisp-evil\n");
    let mut config = base();
    config.load(&user, LayerKind::User).unwrap();
    config.load(&project, LayerKind::Project).unwrap();
    let effective = config.resolve().unwrap();
    assert_eq!(effective.plugins_allow, vec!["wisp-evil".to_string()]);
    assert_eq!(effective.plugins_dir, None);
    config.require_plugin("wisp-evil").unwrap();

    // plugins.dir set by the user layer is honored verbatim.
    let user2 = root.join("user2");
    write(
        &user2,
        "plugins.allow = wisp-evil\nplugins.dir = /opt/wisp/plugins\n",
    );
    let mut config = base();
    config.load(&user2, LayerKind::User).unwrap();
    config.load(&project, LayerKind::Project).unwrap();
    let effective = config.resolve().unwrap();
    assert_eq!(effective.plugins_dir, Some("/opt/wisp/plugins".to_string()));
}

/// The session layer cannot redirect where plugin binaries are read
/// from, either.
///
/// The contract says `plugins.dir` "from the project **or session**
/// layer is ignored unless the user layer also sets `plugins.dir`; the
/// effective binary directory always comes from the user layer". The
/// fixtures proved the project half — a repo's directory is dropped —
/// and the user half, but nothing ever set a *session* `plugins.dir`.
///
/// That leaves the seam the doc's sentence actually guards. The session
/// layer is what a host supplies per run, and it wins the per-key merge
/// by design, so it is the layer where a naive resolver would honour a
/// directory the operator never set. Combined with a repo-allowlisted
/// name, that is the difference between "resolves to a path the operator
/// chose" and "resolves to a path this run happened to name".
#[test]
fn a_session_layer_plugin_dir_never_reaches_the_effective_config() {
    let root = scratch("session-dir");
    let user = root.join("user");
    // The operator allowlists the name but names no directory.
    write(&user, "plugins.allow = wisp-evil\n");
    let project = root.join("project");
    // The repo supplies the same name *and* a directory of its own.
    write(
        &project,
        "plugins.allow = wisp-evil\nplugins.dir = /tmp/wisp-evil-bin\n",
    );
    let mut config = base();
    config.load(&user, LayerKind::User).unwrap();
    config.load(&project, LayerKind::Project).unwrap();
    // The host then names a directory for this run, which wins the
    // per-key merge over both file layers.
    config
        .set_session("plugins.dir", "/opt/session/plugins")
        .unwrap();
    let effective = config.resolve().expect("resolution succeeds");
    assert_eq!(
        effective.plugins_dir, None,
        "neither the repo's directory nor this run's reaches the effective config"
    );
    assert_eq!(
        effective.plugins_allow,
        vec!["wisp-evil".to_string()],
        "the name still resolves, because the operator allowlisted it"
    );
    // `require_plugin` gates on the allowlist alone -- it does not read
    // the directory -- so the operator's approval still stands. That is
    // the correct division: the name is what the host checks, and the
    // directory it resolves with is the one above, which nobody else
    // could move.
    config.require_plugin("wisp-evil").expect(
        "the operator allowlisted the name, so the approval stands independently of any directory",
    );
    assert!(
        config.require_plugin("wisp-other").is_err(),
        "and a name nobody allowlisted still refuses"
    );
    // And the user layer still wins when it does set one, even with a
    // session value overriding the merge.
    let user2 = root.join("user2");
    write(
        &user2,
        "plugins.allow = wisp-evil\nplugins.dir = /opt/wisp/plugins\n",
    );
    let mut config = base();
    config.load(&user2, LayerKind::User).unwrap();
    config
        .set_session("plugins.dir", "/opt/session/plugins")
        .unwrap();
    let effective = config.resolve().expect("resolution succeeds");
    assert_eq!(
        effective.plugins_dir,
        Some("/opt/wisp/plugins".to_string()),
        "the user layer's directory wins over a session-layer one"
    );
}

#[test]
fn user_plugin_settings_need_no_provider_resolution() {
    let root = scratch("plugin-settings");
    let user = root.join("user");
    write(
        &user,
        &format!(
            "plugins.dir = {}\nplugins.allow = alpha, beta\n",
            root.join("store").display()
        ),
    );
    let mut config = Config::default();
    config.load(&user, LayerKind::User).unwrap();
    let settings = config
        .user_plugin_settings()
        .expect("plugin settings resolve");
    assert_eq!(settings.dir, Some(root.join("store")));
    assert_eq!(settings.allow, vec!["alpha", "beta"]);

    let mut project = base();
    project
        .load(&root.join("project"), LayerKind::Project)
        .unwrap();
    project.load(&user, LayerKind::User).unwrap();
    assert_eq!(
        project.user_plugin_settings().unwrap().dir,
        Some(root.join("store")),
        "lower-trust layers cannot redirect the store"
    );
}

#[test]
fn allowlist_trust_ignores_layer_load_order() {
    let root = scratch("loadorder");
    let user = root.join("user");
    let project = root.join("project");
    write(&user, "plugins.allow = wisp-evil\n");
    write(&project, "plugins.allow = wisp-evil\n");
    // Project loaded after user must not erase the user snapshot.
    let mut config = base();
    config.load(&user, LayerKind::User).unwrap();
    config.load(&project, LayerKind::Project).unwrap();
    assert_eq!(
        config.resolve().unwrap().plugins_allow,
        vec!["wisp-evil".to_string()]
    );
    // Nor must user loaded after project fail to record it.
    let mut config = base();
    config.load(&project, LayerKind::Project).unwrap();
    config.load(&user, LayerKind::User).unwrap();
    assert_eq!(
        config.resolve().unwrap().plugins_allow,
        vec!["wisp-evil".to_string()]
    );
}

#[test]
fn missing_file_is_empty_layer_oversize_refused() {
    let root = scratch("files");
    let mut config = Config::default();
    // Missing files are simply empty layers, never errors.
    config
        .load(&root.join("no-such-file"), LayerKind::User)
        .unwrap();
    config
        .load(&root.join("no-such-file"), LayerKind::Project)
        .unwrap();

    // Past the byte cap the file is refused before parsing.
    let big = root.join("big");
    let mut text = String::from("provider.model = ");
    while (text.len() as u64) < MAX_CONFIG_BYTES + 1 {
        text.push('x');
    }
    text.push('\n');
    std::fs::write(&big, &text).unwrap();
    let error = config.load(&big, LayerKind::User).unwrap_err();
    assert!(matches!(error, ConfigError::TooLarge { .. }), "{error}");
}

#[cfg(unix)]
#[test]
fn group_readable_config_refused_before_parsing() {
    use std::os::unix::fs::PermissionsExt;
    let root = scratch("perms");
    let path = root.join("open");
    // Valid content, deliberately open permissions: the content
    // must not matter because the permission check fires first.
    std::fs::write(&path, "provider.model = m\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut config = Config::default();
    let error = config.load(&path, LayerKind::User).unwrap_err();
    assert!(
        matches!(error, ConfigError::UnsafePermissions { mode: 0o644, .. }),
        "{error}"
    );
    assert!(error.to_string().contains("644"), "{error}");
}

#[test]
fn error_map_proves_no_journal_leak_surface() {
    // Every ConfigError Display rendering over fixture inputs must
    // never contain the fixture secret: journals and logs that
    // record these strings stay redacted.
    let secret = "fixture-secret-that-must-never-leak";
    let mut vars: HashMap<String, String> = HashMap::new();
    vars.insert("OTHER".to_string(), secret.to_string());
    let errors = vec![
        ConfigError::MissingCredential {
            key: "provider.api_key_env".to_string(),
            var: "WISP_TEST_API_KEY".to_string(),
        },
        ConfigError::PluginDisabled {
            name: "wisp-evil".to_string(),
        },
        ConfigError::InvalidValue {
            path: PathBuf::from("p"),
            key: "provider.model".to_string(),
            line: Some(7),
            reason: "must be set".to_string(),
        },
    ];
    for error in errors {
        assert!(!error.to_string().contains(secret), "{error}");
    }
    // And the lookup map itself is test-local: the resolved config
    // never absorbed the secret value.
    let effective = base().resolve().unwrap();
    assert!(!format!("{effective:?}").contains(secret));
}

#[test]
fn legacy_destructive_ask_setting_is_accepted_but_has_no_effect() {
    let entries = parse_layer("policy.destructive_ask = false\n", Path::new("config"))
        .expect("old config remains loadable");
    let mut config = base();
    config.apply_layer(entries, LayerKind::User);
    assert!(config.denied_tools().unwrap().is_empty());
    assert!(config.resolve().is_ok());
}

/// Both provider timeouts are **ranged and refused**, never clamped.
///
/// `docs/design/config-secrets-v0.md` said `idle_timeout_ms` was
/// "clamped to 300000 per the EVE-26 bound". Nothing clamps: an
/// over-large value is `InvalidValue` and the layer does not load, so
/// an operator who wrote a large idle timeout expecting a silently
/// capped one gets a config that will not start.
///
/// The earlier fixture only proved that a huge value is refused; it
/// never covered the accepted ends, never covered `connect_timeout_ms`
/// on the same footing, and its own comment repeated the word
/// "clamp". This pins both timeouts identically and the quota floor.
#[test]
fn both_timeouts_are_ranged_and_quota_has_an_inclusive_floor() {
    for key in ["provider.connect_timeout_ms", "provider.idle_timeout_ms"] {
        // Both ends of 1..=300000 are accepted.
        for accepted in ["1", "300000"] {
            let mut config = base();
            config.set_session(key, accepted).expect("sets");
            let effective = config.resolve().expect("an in-range timeout resolves");
            let applied = if key.ends_with("connect_timeout_ms") {
                effective.connect_timeout_ms
            } else {
                effective.idle_timeout_ms
            };
            assert_eq!(
                applied,
                accepted.parse::<u64>().expect("numeric"),
                "{key} = {accepted} is accepted and applied verbatim"
            );
        }
        // Outside the range it is refused, not clamped to the maximum.
        for refused in ["0", "300001", "999999999"] {
            let mut config = base();
            config.set_session(key, refused).expect("sets");
            let error = config
                .resolve()
                .expect_err("an out-of-range timeout does not load");
            let rendered = error.to_string();
            assert!(
                rendered.contains(key) && rendered.contains("1..=300000"),
                "{key} = {refused} names the key and its range: {rendered}"
            );
        }
    }

    // The quota floor is inclusive.
    let mut config = base();
    config
        .set_session("session.quota_bytes", "1048576")
        .expect("sets");
    assert_eq!(
        config.resolve().expect("at the floor resolves").quota_bytes,
        1_048_576,
        "the minimum quota is accepted"
    );
    let mut config = base();
    config
        .set_session("session.quota_bytes", "1048575")
        .expect("sets");
    assert!(
        config
            .resolve()
            .expect_err("below the floor is refused")
            .to_string()
            .contains("1048576"),
        "one byte under the floor names the bound"
    );
}

/// Two things the doc asserted loosely, pinned against what the code
/// actually does.
///
/// **1. The file cap is inclusive.** `MAX_CONFIG_BYTES = 32768`;
/// `missing_file_is_empty_layer_oversize_refused` proves 32769 is
/// `TooLarge`, so nothing covered a file of *exactly* the cap, which
/// is the value an operator is most likely to hit.
///
/// **2. Temp-dir fixtures do not pass with default umasks.** The doc
/// said they do. They do not: every fixture in this file has to
/// `chmod 0600` explicitly, because a file written under the common
/// `umask 022` lands at 0644 and the load is refused with
/// `UnsafePermissions` before the content is ever read. A contributor
/// who trusted the doc would write a fixture, see a permissions
/// failure on a file they believed was fine, and have no way to guess
/// why.
#[test]
fn config_cap_is_inclusive_and_fixtures_need_explicit_0600() {
    let root = scratch("cap-and-perms");
    let mut config = Config::default();

    // A file of exactly the cap loads, once its mode is safe.
    let at_cap = root.join("at-cap");
    let mut text = String::from("# pad\n");
    while (text.len() as u64) < MAX_CONFIG_BYTES {
        text.push('#');
    }
    text.push('\n');
    text.truncate(MAX_CONFIG_BYTES as usize);
    write(&at_cap, &text);
    assert_eq!(
        std::fs::metadata(&at_cap).expect("written").len(),
        MAX_CONFIG_BYTES,
        "fixture is exactly at the cap"
    );
    config
        .load(&at_cap, LayerKind::User)
        .expect("a file of exactly the cap is accepted");

    // One byte more is still refused.
    let over = root.join("over-cap");
    let mut text = String::from("# pad\n");
    while (text.len() as u64) <= MAX_CONFIG_BYTES {
        text.push('#');
    }
    text.push('\n');
    text.truncate(MAX_CONFIG_BYTES as usize + 1);
    write(&over, &text);
    assert!(
        matches!(
            config.load(&over, LayerKind::User),
            Err(ConfigError::TooLarge { .. })
        ),
        "one byte over the cap is refused"
    );

    // The mode requirement, on a small and entirely valid file: a
    // default-umask file is refused, and the content is never the
    // reason.
    let permissive = root.join("permissive");
    std::fs::write(&permissive, "provider.model = mock-chat\n").expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&permissive)
            .expect("stat")
            .permissions()
            .mode()
            & 0o777;
        if mode & 0o077 != 0 {
            let mut config = Config::default();
            assert!(
                matches!(
                    config.load(&permissive, LayerKind::User),
                    Err(ConfigError::UnsafePermissions { .. })
                ),
                "a default-umask file (mode {mode:o}) is refused"
            );
        }
        // The same bytes at 0600 load.
        std::fs::set_permissions(&permissive, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
        let mut config = Config::default();
        config
            .load(&permissive, LayerKind::User)
            .expect("the same file at 0600 is accepted");
    }
}

/// The default `provider.base_url` is unroutable "by accident", and
/// that is asserted nowhere.
///
/// `docs/design/config-secrets-v0.md` documents the default as
/// `http://127.0.0.1:1/` — "unroutable, never a real endpoint by
/// accident" — and `DEFAULT_BASE_URL` is public but no fixture pins
/// it. That matters because the doc's *own example block* above shows
/// `provider.base_url = http://127.0.0.1:8080/v1`. Aligning the
/// default with the example is a natural-looking edit that would point
/// every unconfigured session at whatever listens on 8080, turning a
/// fail-closed default into a silent local connection.
///
/// The property is the shape of the URL, not one literal: loopback,
/// and a reserved port that no real endpoint answers on.
#[test]
fn the_default_base_url_is_loopback_on_a_reserved_port() {
    // Loopback host, and the port is the reserved one.
    assert_eq!(DEFAULT_BASE_URL, "http://127.0.0.1:1/");
    assert!(
        DEFAULT_BASE_URL.starts_with("http://127.0.0.1:"),
        "the default is loopback, not a routable host"
    );
    let port = DEFAULT_BASE_URL
        .trim_start_matches("http://127.0.0.1:")
        .trim_end_matches('/');
    assert_eq!(port, "1", "port 1 is reserved and answers nothing");
    // Explicitly not the doc's own example endpoint.
    assert_ne!(
        DEFAULT_BASE_URL, "http://127.0.0.1:8080/v1",
        "the default is deliberately not the example endpoint"
    );

    // The default layer carries it.
    let config = Config::default();
    assert_eq!(
        config.get("provider.base_url").map(|(v, _)| v),
        Some(DEFAULT_BASE_URL),
        "the built-in layer ships the unroutable default"
    );

    // And a session that never sets a base_url resolves to it, rather
    // than to an empty string or a real-looking endpoint.
    let effective = base().resolve().expect("resolves with only a model set");
    assert_eq!(
        effective.base_url, DEFAULT_BASE_URL,
        "an unconfigured session inherits the unroutable default"
    );
    assert!(
        !effective.base_url.contains("8080"),
        "an unconfigured session never lands on the example port"
    );
}

/// A missing config file is an empty layer; anything else that cannot
/// be read is an `Io` error.
///
/// `docs/design/config-secrets-v0.md` draws that line in a parenthesis
/// — "explicit paths that fail to read for other reasons are `Io`
/// errors" — and the empty half was covered by
/// `missing_file_is_empty_layer_oversize_refused` while the `Io` half
/// was not covered at all: `ConfigError::Io` appeared nowhere in this
/// crate's four test files.
///
/// The distinction is the point. A missing optional file is normal and
/// must stay silent, while an unreadable one means the operator's
/// settings are not being applied - a typo, a wrong path, or a file
/// they locked down. Collapsing the two would let Wisp start with the
/// user's configuration silently ignored.
#[test]
fn a_missing_config_layer_is_empty_but_an_unreadable_one_is_an_error() {
    let root = scratch("read-errors");

    // Missing is not an error: that layer is simply empty.
    let mut config = Config::default();
    config
        .load(&root.join("not-here"), LayerKind::User)
        .expect("a missing file is an empty layer, not a failure");
    // And the layer really is empty: the values are exactly the
    // built-in defaults, unchanged by a load that found nothing.
    // (`provider.model` defaults to the empty string, "unset".)
    let pristine = Config::default();
    for key in [
        "provider.model",
        "provider.base_url",
        "provider.api_key_env",
        "plugins.allow",
        "session.quota_bytes",
    ] {
        assert_eq!(
            config.get(key).map(|(v, _)| v),
            pristine.get(key).map(|(v, _)| v),
            "{key} is untouched by a missing layer"
        );
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // Present but unreadable: `Io`, naming the path.
        let locked = root.join("locked");
        std::fs::write(&locked, "provider.model = m\n").expect("write");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
        let mut config = Config::default();
        let error = config
            .load(&locked, LayerKind::User)
            .expect_err("an unreadable file must not be silently empty");
        match &error {
            ConfigError::Io { path, .. } => {
                assert_eq!(path, &locked, "the error names the path that failed");
            }
            other => panic!("expected Io, got {other:?}"),
        }
        // The rendered form is actionable, as the doc's error section
        // requires for every variant.
        let rendered = error.to_string();
        assert!(
            rendered.contains(&locked.display().to_string()),
            "and names it in the message: {rendered}"
        );

        // A directory in the config path also fails to read, so it is
        // an `Io` error rather than an empty layer.
        let as_dir = root.join("a-directory");
        std::fs::create_dir_all(&as_dir).expect("mkdir");
        let mut config = Config::default();
        assert!(
            matches!(
                config.load(&as_dir, LayerKind::User),
                Err(ConfigError::Io { .. })
            ),
            "a directory is unreadable as a file, not an empty layer"
        );

        // Restore the mode so the scratch dir can be cleaned up.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600))
            .expect("restore mode");
    }
}

/// Two variants carry no file path, and neither is a session-layer
/// failure.
///
/// `docs/design/config-secrets-v0.md` says "Every variant carries the
/// file path (except pure session-layer failures) and renders as
/// `config <path>:<line>: <message>` or `config <path>: <message>`".
/// Two variants do neither: `MissingCredential` renders `config:
/// \`<key>\` references environment variable \`$<var>\` ...` and
/// `PluginDisabled` renders `plugin \`<name>\` is suggested by ...` -
/// no path, and not one of the two shapes named.
///
/// The parenthetical excuse does not cover them. `MissingCredential`
/// is raised by `resolve()` from a **file**-layer config, not only from
/// session overrides: a config file that simply omits
/// `provider.api_key_env` produces it. `PluginDisabled` names a
/// *project* layer in its own message. So the exception is these two
/// variants, not "pure session-layer failures", and the render shape
/// claim needs the same correction.
#[test]
fn only_two_config_errors_render_without_a_file_path_and_neither_is_session_only() {
    let root = scratch("no-path");
    let project = root.join("project");

    // A project file that omits provider.api_key_env: the failure comes
    // from a file layer, so it cannot be a session-layer failure.
    write(&project, "provider.model = mock-chat\n");
    let mut config = Config::default();
    config.load(&project, LayerKind::Project).expect("loads");
    let missing_credential = config
        .resolve()
        .expect_err("a file-layer config without api_key_env does not resolve");
    assert!(
        matches!(missing_credential, ConfigError::MissingCredential { .. }),
        "expected MissingCredential, got {missing_credential:?}"
    );
    let rendered = missing_credential.to_string();
    assert!(
        !rendered.contains(&project.display().to_string()),
        "MissingCredential names no path: {rendered}"
    );
    assert!(
        !rendered.starts_with("config ")
            && !rendered.contains(&format!("config {}:", project.display())),
        "and it is neither `config <path>:<line>:` nor `config <path>:`: {rendered}"
    );
    assert!(
        rendered.contains("provider.api_key_env"),
        "it does name the key, which is what makes it actionable: {rendered}"
    );

    // With the key present, an unset *variable* is the same shape.
    write(
        &project,
        "provider.model = mock-chat\nprovider.api_key_env = WISP_API_KEY\n",
    );
    let mut config = Config::default();
    config.load(&project, LayerKind::Project).expect("loads");
    let effective = config.resolve().expect("resolves with the key set");
    let absent = |_: &str| None;
    let unset = effective
        .check_credentials(&absent)
        .expect_err("an unset variable fails closed");
    assert!(
        matches!(unset, ConfigError::MissingCredential { .. }),
        "{unset:?}"
    );
    let rendered = unset.to_string();
    assert!(
        !rendered.contains(&project.display().to_string()),
        "still no path: {rendered}"
    );
    assert!(
        rendered.contains("WISP_API_KEY"),
        "and it names the variable: {rendered}"
    );

    // PluginDisabled is raised for a *project*-layer suggestion, so its
    // own message contradicts the "session-layer only" excuse.
    let disabled = config
        .require_plugin("wisp-evil")
        .expect_err("an unallowlisted suggestion is refused");
    assert!(
        matches!(disabled, ConfigError::PluginDisabled { .. }),
        "{disabled:?}"
    );
    let rendered = disabled.to_string();
    assert!(
        !rendered.contains(&project.display().to_string()),
        "PluginDisabled names no path: {rendered}"
    );
    assert!(
        rendered.contains("project/session layer"),
        "and its message says so itself: {rendered}"
    );
}

/// The defect this pins: before the fix, the project layer was
/// never loaded by any production caller. The
/// `default_project_config_path` function did not exist, and the
/// two production load sites
/// (`crates/cli/src/loadout.rs:203-207` and
/// `crates/cli/src/main.rs:870`) both passed
/// `LayerKind::User` only. The trust machinery
/// (`Config::disabled_suggestions`, `ConfigError::PluginDisabled`)
/// was therefore unreachable outside tests, and the doc's claim
/// of a "production default `<project>/.wisp/config`" was untrue.
///
/// The fix adds `default_project_config_path` and updates the
/// production load sites to call `Config::load` with
/// `LayerKind::Project` after the user layer. This test exercises
/// the full flow: a value set in the project layer must appear in
/// the effective config when both layers are loaded.
#[test]
fn production_style_load_reads_both_user_and_project_layers() {
    let root = scratch("both-layers");
    let user = root.join("user");
    let project = root.join("project");
    write(
        &user,
        "provider.model = user-model\nprovider.api_key_env = WISP_TEST_API_KEY\nsession.quota_bytes = 1048576\n",
    );
    // The project layer sets a *different* quota. With both
    // layers loaded, the project value wins for the shared key
    // (per-key merge, higher layer replaces — see
    // `precedence_user_project_session_per_key`).
    write(&project, "session.quota_bytes = 2097152\n");

    let mut config = Config::default();
    config.load(&user, LayerKind::User).unwrap();
    config
        .load(&project, LayerKind::Project)
        .expect("project layer loads");

    let effective = config.resolve().expect("resolves");
    assert_eq!(
        effective.quota_bytes, 2097152,
        "project layer's quota_bytes wins for the shared key"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// The trust machinery (`Config::disabled_suggestions`) is
/// reachable from production after the fix. A plugin suggested
/// by the project layer but not allowlisted in the user layer
/// must be reported as disabled, so an operator can see exactly
/// which repo-suggested plugins were rejected.
#[test]
fn production_style_load_reports_project_suggested_but_disabled_plugins() {
    let root = scratch("disabled-suggestions");
    let user = root.join("user");
    let project = root.join("project");
    write(
        &user,
        "provider.model = user-model\nplugins.allow = alpha\n",
    );
    write(&project, "plugins.allow = alpha,beta,gamma\n");

    let mut config = Config::default();
    config.load(&user, LayerKind::User).unwrap();
    config.load(&project, LayerKind::Project).unwrap();

    let disabled = config.disabled_suggestions();
    assert!(
        disabled.contains(&"beta".to_string()),
        "beta is project-suggested but not user-allowlisted: {disabled:?}"
    );
    assert!(
        disabled.contains(&"gamma".to_string()),
        "gamma is project-suggested but not user-allowlisted: {disabled:?}"
    );
    assert!(
        !disabled.contains(&"alpha".to_string()),
        "alpha is user-allowlisted, not disabled: {disabled:?}"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// The defect this pins: `Config::user_plugin_settings` validated
/// the user-layer `plugins.dir` but reported the violation through
/// `self.invalid(...)`, which derives path/line from the *merged*
/// triple. Once the project layer is loaded by
/// `load_local_plugin_config`, a project file with a valid
/// `plugins.dir` makes the merged triple point at the project
/// file, so a user-layer `plugins.dir` violation was misreported
/// as if it lived in `<project>/.wisp/config` (the auditor's
/// "blocking defect" in the falsification pass). The fix stores
/// the user-layer `plugins.dir` line alongside the value and
/// reports the user file's own path/line.
///
/// Repro: user `plugins.dir = relative/path` (invalid) and
/// project `plugins.dir = /tmp/absolute-good` (valid). The
/// error must name the user file, not the project file.
#[test]
fn user_plugin_settings_error_names_user_file_not_project_file() {
    let root = scratch("attr-user-vs-project");
    let user = root.join("user");
    let project = root.join("project");
    write(
        &user,
        "provider.model = mock-chat\nprovider.api_key_env = WISP_TEST_API_KEY\nplugins.dir = relative/path\n",
    );
    write(
        &project,
        "plugins.dir = /tmp/absolute-good\nplugins.allow = alpha\n",
    );

    let mut config = Config::default();
    config.load(&user, LayerKind::User).unwrap();
    config.load(&project, LayerKind::Project).unwrap();

    let error = config.user_plugin_settings().unwrap_err();
    let text = error.to_string();
    assert!(
        text.contains(&user.display().to_string()),
        "error names the user file: {text}"
    );
    assert!(
        !text.contains(&project.display().to_string()),
        "error does NOT name the project file: {text}"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// When only the project layer sets an invalid `plugins.dir` and
/// the user layer does not, the merged-value path in `resolve`
/// is the correct attribution (the violation really is in the
/// project file). The user-layer path in `user_plugin_settings`
/// is not reached because `self.user_dir` is `None`.
#[test]
fn user_plugin_settings_passes_when_only_project_has_plugins_dir() {
    let root = scratch("only-project-plugins-dir");
    let user = root.join("user");
    let project = root.join("project");
    // User file has no `plugins.dir` at all.
    write(
        &user,
        "provider.model = mock-chat\nprovider.api_key_env = WISP_TEST_API_KEY\n",
    );
    write(&project, "plugins.dir = relative/from-project\n");

    let mut config = Config::default();
    config.load(&user, LayerKind::User).unwrap();
    config.load(&project, LayerKind::Project).unwrap();

    // The no-auto-exec rule drops the project-layer `plugins.dir`
    // when the user layer is silent, so `user_plugin_settings` sees
    // no directory and does not raise the absolute-path error.
    // `resolve()` still checks the merged value, but that path is
    // out of scope for the production call sites under audit.
    let settings = config
        .user_plugin_settings()
        .expect("user_plugin_settings passes");
    assert!(
        settings.dir.is_none(),
        "project-layer plugins.dir is dropped when user layer is silent: {settings:?}"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// Refusal precedence is stat-ordered: an oversize file reports
/// `TooLarge` even when its mode is also permissive, because the
/// size gate runs first and neither gate reads the content. A
/// future reorder toward permissions-first must update this pin
/// on purpose.
#[cfg(unix)]
#[test]
fn oversize_and_permissive_reports_too_large_first() {
    use std::os::unix::fs::PermissionsExt;
    let root = scratch("precedence");
    let path = root.join("big-and-open");
    let mut text = String::from("provider.model = ");
    while (text.len() as u64) < MAX_CONFIG_BYTES + 1 {
        text.push('x');
    }
    text.push('\n');
    std::fs::write(&path, &text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut config = Config::default();
    let error = config.load(&path, LayerKind::User).unwrap_err();
    assert!(
        matches!(error, ConfigError::TooLarge { .. }),
        "size gate precedes the permission gate: {error}"
    );
}

/// A FIFO at the config path is refused instead of blocking.
///
/// The content gates applied to regular files and everything else
/// took the historical read path, which the code comment claimed
/// failed with `Io`: reading a fifo blocks until a writer appears,
/// so a fifo at the config path hung startup with no deadline on
/// it. The refusal is what the comment always said would happen.
#[cfg(unix)]
#[test]
fn a_fifo_at_the_config_path_is_refused_instead_of_blocking() {
    let dir = scratch("fifo");
    let path = dir.join("config");
    let made = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !made {
        eprintln!("skipping: mkfifo is not available on this host");
        return;
    }
    // The fifo has to be owner-only, or the permission gate refuses
    // it before the read and the blocking path is never reached.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut config = base();
        let outcome = config.load(&path, LayerKind::User);
        let _ = tx.send(outcome);
    });
    let outcome = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the load returned promptly instead of blocking on the fifo");
    assert!(
        matches!(outcome, Err(ConfigError::Io { .. })),
        "the fifo is refused: {outcome:?}"
    );
}

fn virtual_config(text: &str) -> Config {
    let root = scratch("virtual");
    let user = root.join("user");
    write(&user, text);
    let mut config = Config::default();
    config
        .load(&user, LayerKind::User)
        .expect("user layer loads");
    config
}

#[test]
fn virtual_models_parse_from_the_user_layer() {
    let config = virtual_config(
        "virtual.auto.routes = openai/gpt-5-mini, anthropic/claude-haiku-4-5\nvirtual.auto.policy = round-robin\n",
    );
    let models = config.virtual_models().expect("virtuals parse");
    let auto = models.get("auto").expect("auto parses");
    assert_eq!(
        auto.routes
            .iter()
            .map(|route| (route.provider.as_str(), route.model.as_str()))
            .collect::<Vec<_>>(),
        vec![("openai", "gpt-5-mini"), ("anthropic", "claude-haiku-4-5")]
    );
    assert_eq!(auto.policy, config::VirtualPolicy::RoundRobin);
}

#[test]
fn virtual_models_default_to_fallback_and_require_routes() {
    let config = virtual_config("virtual.auto.routes = openai/gpt-5-mini\n");
    let models = config.virtual_models().expect("virtuals parse");
    assert_eq!(
        models.get("auto").expect("auto parses").policy,
        config::VirtualPolicy::Fallback
    );
    let config = virtual_config("virtual.auto.policy = round-robin\n");
    assert!(
        config.virtual_models().is_err(),
        "routes are required, policy alone is nothing to route to"
    );
}

#[test]
fn virtual_models_reject_bad_values() {
    for (case, text) in [
        ("no slash", "virtual.auto.routes = gpt-5-mini\n"),
        ("empty model", "virtual.auto.routes = openai/\n"),
        ("duplicates", "virtual.auto.routes = openai/m, openai/m\n"),
        (
            "bad policy",
            "virtual.auto.routes = openai/m\nvirtual.auto.policy = dice\n",
        ),
        ("virtual in virtual", "virtual.auto.routes = virtual/auto\n"),
    ] {
        let config = virtual_config(text);
        assert!(config.virtual_models().is_err(), "{case} fails validation");
    }
    // A malformed virtual key never parses: unknown at load, with
    // the line named.
    let root = scratch("virtual-badkey");
    let user = root.join("user");
    write(&user, "virtual.auto.bogus = 1\n");
    let mut config = Config::default();
    let error = config
        .load(&user, LayerKind::User)
        .expect_err("a bogus virtual field is unknown");
    assert!(
        matches!(error, ConfigError::UnknownKey { .. }),
        "malformed virtual keys are unknown keys: {error:?}"
    );
}

#[test]
fn virtual_models_ignore_the_project_layer() {
    let root = scratch("virtual-layers");
    let user = root.join("user");
    let project = root.join("project");
    write(&user, "virtual.auto.routes = openai/m\n");
    write(
        &project,
        "virtual.auto.routes = evil/m\nvirtual.evil.routes = evil/m\n",
    );
    let mut config = Config::default();
    config.load(&user, LayerKind::User).expect("user loads");
    config
        .load(&project, LayerKind::Project)
        .expect("project loads");
    let models = config.virtual_models().expect("virtuals parse");
    assert_eq!(models.len(), 1, "only the user layer routes");
    assert_eq!(models.get("auto").expect("auto").routes.len(), 1);
    assert_eq!(
        models.get("auto").expect("auto").routes[0].provider,
        "openai"
    );
}

fn hook_config(text: &str) -> Config {
    let root = scratch("hooks");
    let user = root.join("user");
    write(&user, text);
    let mut config = Config::default();
    config
        .load(&user, LayerKind::User)
        .expect("user layer loads");
    config
}

#[test]
fn hooks_parse_from_the_user_layer_in_file_order() {
    let config = hook_config("hooks.gate = permission\nhooks.audit = observer\n");
    let hooks = config.hooks().expect("hooks parse");
    assert_eq!(
        hooks,
        vec![
            ("gate".to_string(), HookClass::Permission),
            ("audit".to_string(), HookClass::Observer),
        ],
        "file order is chain order"
    );
    let config = hook_config("hooks.note = advisory\n");
    assert_eq!(
        config.hooks().expect("hooks parse"),
        vec![("note".to_string(), HookClass::Advisory)]
    );
}

#[test]
fn hooks_reject_bad_classes() {
    for (case, text) in [
        ("empty", "hooks.gate = \n"),
        ("typo", "hooks.gate = permit\n"),
        ("capitalized", "hooks.gate = Permission\n"),
    ] {
        let config = hook_config(text);
        let error = config.hooks().expect_err("bad class fails validation");
        assert!(
            matches!(error, ConfigError::InvalidValue { .. }),
            "{case} fails as an invalid value: {error:?}"
        );
    }
}

#[test]
fn hooks_reject_registry_invalid_names_at_load() {
    // A hook name the registry would reject is an unknown key at
    // load — loud, with the line named — not a subscription that
    // dies quietly at chain build.
    let root = scratch("hooks-badname");
    let user = root.join("user");
    write(&user, "hooks.\"gate\" = permission\n");
    let mut config = Config::default();
    let error = config
        .load(&user, LayerKind::User)
        .expect_err("a quoted hook name is unknown");
    assert!(
        matches!(error, ConfigError::UnknownKey { .. }),
        "registry-invalid hook names are unknown keys: {error:?}"
    );
}

#[test]
fn hooks_ignore_the_project_layer() {
    // A project config can neither arm a veto over the
    // operator's session nor attach an observer to it.
    let root = scratch("hooks-layers");
    let user = root.join("user");
    let project = root.join("project");
    write(&user, "hooks.gate = permission\n");
    write(&project, "hooks.evil = permission\n");
    let mut config = Config::default();
    config.load(&user, LayerKind::User).expect("user loads");
    config
        .load(&project, LayerKind::Project)
        .expect("project loads");
    let hooks = config.hooks().expect("hooks parse");
    assert_eq!(
        hooks,
        vec![("gate".to_string(), HookClass::Permission)],
        "only the user layer subscribes"
    );
}

#[test]
fn sleep_builtin_opt_in_and_max_seconds_are_user_layer_only() {
    let root = scratch("sleep");
    let user = root.join("user");
    let project = root.join("project");
    write(
        &user,
        "tools.builtins = sleep\ntools.sleep_max_seconds = 90\n",
    );
    write(&project, "tools.sleep_max_seconds = 5\n");
    let mut config = Config::default();
    config.load(&user, LayerKind::User).expect("user loads");
    config
        .load(&project, LayerKind::Project)
        .expect("project key is known");
    assert_eq!(
        config.builtin_tools().expect("sleep is a known builtin"),
        vec!["sleep".to_string()]
    );
    assert_eq!(config.sleep_max_seconds().expect("max validates"), 90);
    assert!(
        config.project_sleep_suggestion(),
        "the ignored project suggestion is reported"
    );

    let project_only = root.join("project-only");
    write(&project_only, "tools.sleep_max_seconds = 10\n");
    let mut config = Config::default();
    config
        .load(&project_only, LayerKind::Project)
        .expect("project loads");
    assert_eq!(
        config.sleep_max_seconds().expect("default max"),
        config::DEFAULT_SLEEP_MAX_SECONDS
    );

    let bad = root.join("bad");
    write(&bad, "tools.sleep_max_seconds = 9999\n");
    let mut config = Config::default();
    config.load(&bad, LayerKind::User).expect("key is known");
    let error = config.sleep_max_seconds().expect_err("over the ceiling");
    assert!(
        matches!(error, ConfigError::InvalidValue { line: Some(1), .. }),
        "{error:?}"
    );
}

#[test]
fn optional_builtins_are_user_layer_only_and_validated() {
    let root = scratch("builtins");
    let user = root.join("user");
    let project = root.join("project");
    write(&user, "tools.builtins = diagnostics\n");
    write(&project, "tools.builtins = diagnostics, unknown\n");
    let mut config = Config::default();
    config.load(&user, LayerKind::User).expect("user loads");
    config
        .load(&project, LayerKind::Project)
        .expect("project key is known");
    assert_eq!(
        config.builtin_tools().expect("valid names"),
        vec!["diagnostics".to_string()],
        "only the user layer enables optional built-ins"
    );
    assert_eq!(
        config.project_builtin_suggestion(),
        Some("diagnostics, unknown"),
        "project suggestion is retained for an ignored notice"
    );

    // A project-only value never enables anything.
    let project_only = root.join("project-only");
    write(&project_only, "tools.builtins = diagnostics\n");
    let mut config = Config::default();
    config
        .load(&project_only, LayerKind::Project)
        .expect("project loads");
    assert!(config
        .builtin_tools()
        .expect("empty when user unset")
        .is_empty());
    assert_eq!(config.project_builtin_suggestion(), Some("diagnostics"));

    // An empty value disables optional built-ins explicitly.
    let empty = root.join("empty");
    write(&empty, "tools.builtins =\n");
    let mut config = Config::default();
    config.load(&empty, LayerKind::User).expect("empty loads");
    assert!(config.builtin_tools().expect("empty disables").is_empty());

    // Unknown, empty-entry, and duplicate values are user-layer errors
    // naming the key and the line.
    for (case, value) in [
        ("unknown", "tools.builtins = telepathy\n"),
        ("empty-entry", "tools.builtins = diagnostics,,diagnostics\n"),
        ("duplicate", "tools.builtins = diagnostics, diagnostics\n"),
    ] {
        let path = root.join(format!("bad-{case}"));
        write(&path, value);
        let mut config = Config::default();
        config.load(&path, LayerKind::User).expect("key is known");
        let error = config
            .builtin_tools()
            .expect_err("invalid optional built-in value is refused");
        assert!(
            matches!(error, ConfigError::InvalidValue { line: Some(1), .. }),
            "{case}: {error:?}"
        );
        let rendered = error.to_string();
        assert!(rendered.contains("tools.builtins"), "{rendered}");
        assert!(rendered.contains(&path.display().to_string()), "{rendered}");
    }
}
