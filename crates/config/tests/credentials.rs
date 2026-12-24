//! Credentials store tests (EVE-52): 0600 enforcement, round
//! trips, env overrides, and rejection shapes. Temp files only;
//! no real keys, no home directory touched.

use std::sync::atomic::{AtomicU64, Ordering};

use config::credentials::{
    catalog_url, keyless_base_url, keyless_providers, list_providers, load_file,
    normalize_provider, oauth_grant, remove, resolve, store, store_keyless, store_oauth,
    AuthSource, CredentialsError,
};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch() -> std::path::PathBuf {
    let id = SEQ.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "eve52-cred-{}-{}-{}",
        std::process::id(),
        id,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

#[test]
fn normalize_accepts_sane_names() {
    assert_eq!(normalize_provider("OpenAI"), Some("openai".to_string()));
    assert_eq!(normalize_provider("x-ai"), Some("x_ai".to_string()));
    assert_eq!(normalize_provider(""), None);
    assert_eq!(normalize_provider("a b"), None);
    assert_eq!(normalize_provider(&"a".repeat(65)), None);
}

#[test]
fn store_roundtrip_list_remove() {
    let dir = scratch();
    let path = dir.join("credentials.env");
    store(&path, "openai", "sk-test-123", "http://127.0.0.1:9/").expect("store works");
    let entries = load_file(&path).expect("loads back");
    let creds = resolve(&entries, "OpenAI").expect("case-insensitive");
    assert_eq!(creds.api_key, "sk-test-123");
    assert_eq!(creds.base_url, "http://127.0.0.1:9/");
    assert!(!creds.from_env);
    assert_eq!(list_providers(&entries), vec!["openai".to_string()]);
    remove(&path, "openai").expect("removes");
    let entries = load_file(&path).expect("reloads");
    assert!(list_providers(&entries).is_empty());
    assert!(resolve(&entries, "openai").is_err());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn raw_file_never_leaks_through_listings() {
    let dir = scratch();
    let path = dir.join("credentials.env");
    store(&path, "deepseek", "sk-secret-xyz", "").expect("store works");
    let entries = load_file(&path).expect("loads back");
    let listing = format!("{entries:?} {}", list_providers(&entries).join(","));
    assert!(!listing.contains("sk-secret-xyz"), "{listing}");
    let creds = resolve(&entries, "deepseek").expect("resolves");
    let debug = format!("{creds:?}");
    assert!(!debug.contains("sk-secret-xyz"), "{debug}");
    assert!(debug.contains("<redacted>"), "{debug}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn missing_file_resolves_empty() {
    let entries = load_file(&scratch().join("nope.env")).expect("missing is empty");
    assert!(entries.is_empty());
}

#[test]
fn malformed_lines_rejected() {
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("credentials.env");
    std::fs::write(&path, "NOEQUALS\n").expect("fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    assert!(load_file(&path).is_err());
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn group_readable_file_refused() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("credentials.env");
    std::fs::write(&path, "WISP_PROVIDER_X_API_KEY=k\n").expect("fixture");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).expect("chmod");
    let error = load_file(&path).unwrap_err().to_string();
    assert!(error.contains("0600"), "{error}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn empty_key_and_line_breaks_refused() {
    let path = scratch().join("credentials.env");
    assert!(store(&path, "x", "   ", "").is_err());
    assert!(store(&path, "x", "a\nb", "").is_err());
    assert!(remove(&path, "never-stored").is_err());
}

#[test]
fn process_env_override_wins_over_file() {
    // Unique provider keeps parallel tests from colliding on env.
    let provider = format!("envprobe{}", SEQ.fetch_add(1, Ordering::SeqCst));
    let var = format!("WISP_PROVIDER_{}_API_KEY", provider.to_uppercase());
    let dir = scratch();
    let path = dir.join("credentials.env");
    store(&path, &provider, "file-key", "").expect("store works");
    std::env::set_var(&var, "env-key");
    let entries = load_file(&path).expect("loads back");
    let creds = resolve(&entries, &provider).expect("resolves");
    std::env::remove_var(&var);
    assert_eq!(creds.api_key, "env-key");
    assert!(creds.from_env);
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn empty_map_is_fine() {
    let empty = config::credentials::CredentialEntries::default();
    assert!(list_providers(&empty).is_empty());
    assert!(resolve(&empty, "openai").is_err());
    let debug = format!("{empty:?}");
    assert!(debug.contains("CredentialEntries"), "{debug}");
}

/// Stored secrets never touch loose permissions: the file lands
/// 0600 with no temp left behind, and a second store preserves
/// every provider (no half-file truncation).
#[test]
fn store_lands_owner_only_and_whole() {
    let dir = scratch();
    let path = dir.join("credentials.env");
    store(&path, "openai", "[REDACTED]", "").expect("store works");
    store(&path, "deepseek", "[REDACTED]", "").expect("second store works");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "store is owner-only from creation"
        );
    }
    let entries = load_file(&path).expect("loads back");
    assert_eq!(list_providers(&entries).len(), 2, "both providers survive");
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .filter(|name| name.to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "no temp left: {leftovers:?}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Env-provided providers are discoverable without any file:
/// non-empty keys list their provider, empty values and
/// non-matching names stay invisible, values never leak.
#[test]
fn env_providers_lists_keyed_names_only() {
    let present = "WISP_PROVIDER_ENVPROBEONLY_API_KEY";
    let empty = "WISP_PROVIDER_ENVPROBEEMPTY_API_KEY";
    let previous_present = std::env::var_os(present);
    let previous_empty = std::env::var_os(empty);
    std::env::set_var(present, "env-key");
    std::env::set_var(empty, "   ");
    let names = config::credentials::env_providers();
    assert!(
        names.contains(&"envprobeonly".to_string()),
        "keyed provider listed: {names:?}"
    );
    assert!(
        !names.iter().any(|name| name.contains("empty")),
        "empty value stays invisible: {names:?}"
    );
    match previous_present {
        Some(value) => std::env::set_var(present, value),
        None => std::env::remove_var(present),
    }
    match previous_empty {
        Some(value) => std::env::set_var(empty, value),
        None => std::env::remove_var(empty),
    }
}

fn future_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        .saturating_add(3600)
}

#[test]
fn oauth_grant_roundtrip_resolve_and_remove() {
    let dir = scratch();
    let path = dir.join("credentials.env");
    store_oauth(
        &path,
        "oauthpop",
        "tok-live",
        "tok-refresh",
        future_secs(),
        "http://127.0.0.1:9/token",
        "test-client",
    )
    .expect("grant stores");
    let entries = load_file(&path).expect("loads back");
    let creds = resolve(&entries, "oauthpop").expect("usable token resolves");
    assert_eq!(creds.api_key, "tok-live");
    assert_eq!(creds.auth, AuthSource::OAuth);
    assert!(!creds.from_env);
    let grant = oauth_grant(&entries, "oauthpop").expect("grant assembles");
    assert!(grant.usable());
    assert_eq!(grant.refresh_token, "tok-refresh");
    assert_eq!(grant.token_url, "http://127.0.0.1:9/token");
    assert_eq!(grant.client_id, "test-client");
    assert_eq!(list_providers(&entries), vec!["oauthpop".to_string()]);
    // Listings and Debug stay redacted.
    let listing = format!("{entries:?} {grant:?} {creds:?}");
    assert!(!listing.contains("tok-live"), "{listing}");
    assert!(!listing.contains("tok-refresh"), "{listing}");
    remove(&path, "oauthpop").expect("removes whole grant");
    let entries = load_file(&path).expect("reloads");
    assert!(list_providers(&entries).is_empty());
    assert!(resolve(&entries, "oauthpop").is_err());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn usable_token_wins_over_api_key_but_expired_falls_back() {
    let dir = scratch();
    let path = dir.join("credentials.env");
    store(&path, "dual", "static-key", "").expect("key stores");
    store_oauth(
        &path,
        "dual",
        "tok-live",
        "tok-refresh",
        future_secs(),
        "http://127.0.0.1:9/token",
        "test-client",
    )
    .expect("grant stores");
    let entries = load_file(&path).expect("loads");
    let creds = resolve(&entries, "dual").expect("resolves");
    assert_eq!(creds.auth, AuthSource::OAuth);
    assert_eq!(creds.api_key, "tok-live");
    // Expire the token in place: the static key keeps working.
    store_oauth(
        &path,
        "dual",
        "tok-dead",
        "tok-refresh",
        1,
        "http://127.0.0.1:9/token",
        "test-client",
    )
    .expect("expired grant stores");
    let entries = load_file(&path).expect("reloads");
    let creds = resolve(&entries, "dual").expect("falls back to key");
    assert_eq!(creds.auth, AuthSource::ApiKey);
    assert_eq!(creds.api_key, "static-key");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn expired_token_without_key_reports_token_expired() {
    let dir = scratch();
    let path = dir.join("credentials.env");
    store_oauth(
        &path,
        "stale",
        "tok-dead",
        "tok-refresh",
        1,
        "http://127.0.0.1:9/token",
        "test-client",
    )
    .expect("expired grant stores");
    let entries = load_file(&path).expect("loads");
    let error = resolve(&entries, "stale").unwrap_err();
    assert!(
        matches!(error, CredentialsError::TokenExpired { .. }),
        "expired, not unknown: {error}"
    );
    let grant = oauth_grant(&entries, "stale").expect("refresh still possible");
    assert!(!grant.usable());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn token_without_expiry_never_expires() {
    let dir = scratch();
    let path = dir.join("credentials.env");
    store_oauth(
        &path,
        "noexp",
        "tok-forever",
        "",
        0,
        "http://127.0.0.1:9/token",
        "test-client",
    )
    .expect("no-expiry grant stores");
    let entries = load_file(&path).expect("loads");
    let creds = resolve(&entries, "noexp").expect("resolves");
    assert_eq!(creds.auth, AuthSource::OAuth);
    // No refresh piece means no refresh record — the CLI must
    // say re-login, not attempt a refresh it cannot complete.
    assert!(oauth_grant(&entries, "noexp").is_none());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn malformed_expiry_fails_toward_refresh() {
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("credentials.env");
    std::fs::write(
        &path,
        "WISP_PROVIDER_WEIRD_ACCESS_TOKEN=tok-x\nWISP_PROVIDER_WEIRD_TOKEN_EXPIRES_AT=soon\nWISP_PROVIDER_WEIRD_REFRESH_TOKEN=tok-r\nWISP_PROVIDER_WEIRD_TOKEN_URL=http://127.0.0.1:9/token\nWISP_PROVIDER_WEIRD_CLIENT_ID=c\n",
    )
    .expect("fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    let entries = load_file(&path).expect("loads");
    let error = resolve(&entries, "weird").unwrap_err();
    assert!(
        matches!(error, CredentialsError::TokenExpired { .. }),
        "unreadable expiry is expired, never sent: {error}"
    );
    assert!(oauth_grant(&entries, "weird").is_some());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn store_oauth_refuses_bad_grants() {
    let path = scratch().join("credentials.env");
    assert!(store_oauth(&path, "x", "   ", "r", 0, "http://127.0.0.1:9/t", "c").is_err());
    assert!(store_oauth(&path, "x", "a", "r", 0, "", "c").is_err());
    assert!(store_oauth(&path, "x", "a", "r", 0, "http://127.0.0.1:9/t", "").is_err());
    assert!(store_oauth(&path, "x", "a", "r", 0, "gopher://x/t", "c").is_err());
    assert!(store_oauth(&path, "x", "a\nb", "r", 0, "http://127.0.0.1:9/t", "c").is_err());
    assert!(store_oauth(&path, "!!!", "a", "r", 0, "http://127.0.0.1:9/t", "c").is_err());
}

#[test]
fn oauth_only_provider_is_discoverable() {
    // File side.
    let dir = scratch();
    let path = dir.join("credentials.env");
    store_oauth(
        &path,
        "tokonly",
        "tok-live",
        "",
        0,
        "http://127.0.0.1:9/token",
        "test-client",
    )
    .expect("grant stores");
    let entries = load_file(&path).expect("loads");
    assert_eq!(list_providers(&entries), vec!["tokonly".to_string()]);
    // Env side (unique name; restored afterwards).
    let var = "WISP_PROVIDER_ENVTOKENONLY_ACCESS_TOKEN";
    let previous = std::env::var_os(var);
    std::env::set_var(var, "env-token");
    let names = config::credentials::env_providers();
    assert!(
        names.contains(&"envtokenonly".to_string()),
        "token-only provider listed: {names:?}"
    );
    match previous {
        Some(value) => std::env::set_var(var, value),
        None => std::env::remove_var(var),
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn catalog_url_prefers_env_then_file() {
    let var = "WISP_PROVIDER_CATPROBE_CATALOG_URL";
    let previous = std::env::var_os(var);
    std::env::set_var(var, "http://127.0.0.1:9/env.json");
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("credentials.env");
    std::fs::write(
        &path,
        "WISP_PROVIDER_CATPROBE_CATALOG_URL=http://127.0.0.1:9/file.json\n",
    )
    .expect("fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    let entries = load_file(&path).expect("loads");
    assert_eq!(
        catalog_url(&entries, "catprobe"),
        "http://127.0.0.1:9/env.json"
    );
    std::env::remove_var(var);
    assert_eq!(
        catalog_url(&entries, "catprobe"),
        "http://127.0.0.1:9/file.json"
    );
    assert!(catalog_url(&entries, "unconfigured").is_empty());
    assert!(catalog_url(&entries, "!!!").is_empty());
    match previous {
        Some(value) => std::env::set_var(var, value),
        None => std::env::remove_var(var),
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Keyless endpoints persist the endpoint, not a key: a local
/// server has no credential, so there is nothing to store but
/// where it listens. The entry is discoverable through the
/// keyless listing and readable through the keyless lookup, while
/// `resolve` stays key-gated — the CLI composes the fallback,
/// because the keyless set lives in the provider crate and this
/// crate must not name it.
#[test]
fn keyless_store_lists_and_reads_endpoint_only() {
    let dir = scratch();
    let path = dir.join("credentials.env");
    store_keyless(&path, "llamacpp", "http://127.0.0.1:9/v1").expect("stores");
    let entries = load_file(&path).expect("loads back");
    assert_eq!(
        keyless_base_url(&entries, "llamacpp"),
        Some("http://127.0.0.1:9/v1".to_string())
    );
    assert_eq!(keyless_providers(&entries), vec!["llamacpp".to_string()]);
    assert!(list_providers(&entries).is_empty());
    assert!(resolve(&entries, "llamacpp").is_err());
    assert!(keyless_base_url(&entries, "unconfigured").is_none());
    // A provider that later pastes a key leaves the keyless
    // listing: the keyed entry is the stronger credential.
    store(&path, "llamacpp", "k", "http://127.0.0.1:9/v1").expect("keyed store wins");
    let entries = load_file(&path).expect("reloads");
    assert!(keyless_providers(&entries).is_empty());
    assert!(resolve(&entries, "llamacpp").is_ok());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn keyless_store_refuses_empty_endpoint() {
    let dir = scratch();
    let path = dir.join("credentials.env");
    assert!(store_keyless(&path, "llamacpp", "").is_err());
    assert!(store_keyless(&path, "llamacpp", "   ").is_err());
    assert!(store_keyless(&path, "!!!", "http://127.0.0.1:9/").is_err());
    std::fs::remove_dir_all(&dir).ok();
}

fn write_private(path: &std::path::Path, contents: &[u8]) {
    std::fs::write(path, contents).expect("fixture write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod 0600");
    }
}

#[test]
fn non_regular_corrupt_and_oversize_stores_are_refused_without_leaking() {
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("credentials.env");

    // A directory at the store path is not a credential file.
    let as_dir = dir.join("as-dir");
    std::fs::create_dir(&as_dir).expect("mkdir store-shaped dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&as_dir, std::fs::Permissions::from_mode(0o700))
            .expect("chmod dir");
    }
    let error = load_file(&as_dir).expect_err("directory refused");
    assert!(error.to_string().contains("non-regular"), "{error}");

    #[cfg(unix)]
    {
        let target = dir.join("target.env");
        write_private(&target, b"WISP_PROVIDER_X_API_KEY=symlink-canary\n");
        let link = dir.join("link.env");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        let error = load_file(&link).expect_err("symlink refused");
        assert!(error.to_string().contains("non-regular"), "{error}");
        assert!(!error.to_string().contains("symlink-canary"), "{error}");
        // A store through a planted symlink must not read or overwrite
        // the link target.
        let error = store(&link, "x", "new-key", "").expect_err("store refuses symlink");
        assert!(error.to_string().contains("non-regular"), "{error}");
        assert_eq!(
            std::fs::read(&target).expect("target intact"),
            b"WISP_PROVIDER_X_API_KEY=symlink-canary\n"
        );
    }

    // Invalid UTF-8 and malformed lines are refused, and errors never
    // echo secret bytes.
    write_private(&path, b"WISP_PROVIDER_X_API_KEY=invalid-utf8-canary\xff\n");
    let error = load_file(&path).expect_err("invalid UTF-8 refused");
    let text = format!("{error} {error:?}");
    assert!(
        !text.contains("invalid-utf8-canary"),
        "error names the path, not the bytes: {text}"
    );

    write_private(
        &path,
        b"WISP_PROVIDER_X_API_KEY=malformed-canary\nNOEQUALS\n",
    );
    let error = load_file(&path).expect_err("malformed line refused");
    assert!(
        matches!(&error, CredentialsError::Malformed { line: 2, .. }),
        "{error}"
    );
    assert!(!error.to_string().contains("malformed-canary"), "{error}");

    // A store larger than 1 MiB is refused before parsing.
    let big = dir.join("big.env");
    write_private(&big, b"WISP_PROVIDER_X_API_KEY=canary-big\n");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&big)
        .expect("open big");
    file.set_len((1 << 20) + 1).expect("grow past bound");
    drop(file);
    let error = load_file(&big).expect_err("oversize refused");
    assert!(error.to_string().contains("exceeds 1 MiB"), "{error}");
    assert!(!error.to_string().contains("canary-big"), "{error}");

    // A changed source is re-read on the next load rather than cached.
    let changing = dir.join("changing.env");
    write_private(&changing, b"WISP_PROVIDER_X_API_KEY=first-value\n");
    let first = resolve(&load_file(&changing).expect("first load"), "x").expect("first");
    assert_eq!(first.api_key, "first-value");
    write_private(&changing, b"WISP_PROVIDER_X_API_KEY=second-value\n");
    let second = resolve(&load_file(&changing).expect("second load"), "x").expect("second");
    assert_eq!(second.api_key, "second-value");

    std::fs::remove_dir_all(&dir).ok();
}
