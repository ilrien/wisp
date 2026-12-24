//! Credential storage (EVE-52). Complements the EVE-31 doctrine:
//! config files hold non-secret settings only, so `wisp login` writes
//! key material to a dedicated `credentials.env` file instead —
//! `KEY=VALUE` lines, created `0600`, refused when group- or
//! world-accessible. Real process environment always wins over the
//! file, so operators can inject keys without touching disk.
//!
//! The file is environment-shaped on purpose: `set -a; source
//! credentials.env` exposes the same names a hand-exported
//! environment would. Nothing here ever prints a value; listings
//! return provider names only.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

static STORE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// File name inside the wisp config directory.
pub const CREDENTIALS_FILE_NAME: &str = "credentials.env";
/// Env override for the credentials path (tests and containers).
pub const CREDENTIALS_FILE_ENV: &str = "WISP_CREDENTIALS_FILE";
/// Prefix for per-provider entries: `WISP_PROVIDER_<NAME>_API_KEY`.
pub const PROVIDER_KEY_PREFIX: &str = "WISP_PROVIDER_";
/// Suffix for the bearer credential entry.
pub const API_KEY_SUFFIX: &str = "_API_KEY";
/// Suffix for the optional base-URL entry.
pub const BASE_URL_SUFFIX: &str = "_BASE_URL";
/// Suffix for the OAuth access-token entry (bearer material, sent
/// exactly like the API key).
pub const ACCESS_TOKEN_SUFFIX: &str = "_ACCESS_TOKEN";
/// Suffix for the OAuth refresh-token entry (never sent to model
/// endpoints — only to the token endpoint during refresh).
pub const REFRESH_TOKEN_SUFFIX: &str = "_REFRESH_TOKEN";
/// Suffix for the access-token expiry (unix seconds, ASCII digits;
/// absent means the server stated no expiry).
pub const TOKEN_EXPIRES_AT_SUFFIX: &str = "_TOKEN_EXPIRES_AT";
/// Suffix for the OAuth token endpoint. Non-secret routing kept
/// with the grant so a refresh stores atomically — the same
/// rationale as the (also non-secret) base-URL entry.
pub const TOKEN_URL_SUFFIX: &str = "_TOKEN_URL";
/// Suffix for the OAuth public-client id (same rationale).
pub const CLIENT_ID_SUFFIX: &str = "_CLIENT_ID";
/// Suffix for the out-of-band model registry URL. A registry
/// fetch needs no key (models.dev-style catalog); non-secret
/// routing, same rationale as the base-URL entry.
pub const CATALOG_URL_SUFFIX: &str = "_CATALOG_URL";
/// Refresh skew: an access token this close to expiry counts as
/// expired, so a turn never races the server clock.
pub const TOKEN_REFRESH_SKEW_SECS: u64 = 30;

/// Credential store failure. Values are never included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialsError {
    Io {
        path: PathBuf,
        message: String,
    },
    UnsafePermissions {
        path: PathBuf,
    },
    Malformed {
        path: PathBuf,
        line: u32,
    },
    UnknownProvider {
        name: String,
    },
    /// An OAuth access token is stored but expired (or its expiry
    /// is unreadable). The caller refreshes via [`oauth_grant`]
    /// when it returns `Some`, else the user must log in again.
    TokenExpired {
        name: String,
    },
}

impl fmt::Display for CredentialsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CredentialsError::Io { path, message } => {
                write!(f, "credentials io {}: {message}", path.display())
            }
            CredentialsError::UnsafePermissions { path } => write!(
                f,
                "refusing {}: group/world accessible, want mode 0600",
                path.display()
            ),
            CredentialsError::Malformed { path, line } => {
                write!(f, "{} line {line}: want NAME=VALUE", path.display())
            }
            CredentialsError::UnknownProvider { name } => {
                write!(f, "no credentials stored for provider {name:?}")
            }
            CredentialsError::TokenExpired { name } => {
                write!(
                    f,
                    "oauth token expired for {name:?} — refresh or log in again"
                )
            }
        }
    }
}

impl std::error::Error for CredentialsError {}

fn io(path: &Path, error: std::io::Error) -> CredentialsError {
    CredentialsError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    }
}

/// Provider name as stored: ASCII alphanumeric plus `-`/underscore,
/// compared case-insensitively, normalized to lowercase.
pub fn normalize_provider(name: &str) -> Option<String> {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else if c == '-' || c == '_' {
                '_'.to_string().chars().next().unwrap_or('_')
            } else {
                '\0'
            }
        })
        .collect();
    if clean.is_empty() || clean.contains('\0') || clean.len() > 64 {
        return None;
    }
    Some(clean)
}

fn key_name(provider: &str, suffix: &str) -> String {
    format!("{PROVIDER_KEY_PREFIX}{}{suffix}", provider.to_uppercase())
}

/// Resolves the credentials path: explicit env override, else
/// `$HOME/.config/wisp/credentials.env`.
pub fn default_path() -> Result<PathBuf, CredentialsError> {
    if let Some(path) = std::env::var_os(CREDENTIALS_FILE_ENV) {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| CredentialsError::Io {
        path: PathBuf::from("~/.config/wisp/credentials.env"),
        message: format!("{CREDENTIALS_FILE_ENV} unset and HOME unset"),
    })?;
    Ok(Path::new(&home)
        .join(".config")
        .join("wisp")
        .join(CREDENTIALS_FILE_NAME))
}

/// All file-backed entries plus env overrides for one provider.
/// `Debug` redacts the key by construction (mirrors `ProviderConfig`).
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderCredentials {
    /// Normalized provider name.
    pub provider: String,
    /// Bearer key from env or file (never logged).
    pub api_key: String,
    /// Base URL from env or file; empty when unset.
    pub base_url: String,
    /// True when the key came from process env, not the file.
    pub from_env: bool,
    /// Which credential the bearer material is.
    pub auth: AuthSource,
}

impl fmt::Debug for ProviderCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderCredentials")
            .field("provider", &self.provider)
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("from_env", &self.from_env)
            .field("auth", &self.auth)
            .finish()
    }
}

/// What bearer material [`resolve`] returned: a static API key
/// or an OAuth access token. The adapter sends either one
/// identically; the distinction drives refresh and reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthSource {
    ApiKey,
    OAuth,
    /// No credential at all: a keyless local endpoint the adapter
    /// calls with no auth header. The CLI composes this from a
    /// base-URL-only entry; [`resolve`] never returns it.
    Keyless,
    /// Bearer material read from another harness's local auth file at
    /// call time. Never copied into Wisp's credential store by the
    /// read-only bridge.
    External,
}

/// Offline OAuth grant record: everything a refresh needs, built
/// without touching the network. Times are unix seconds.
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthGrant {
    /// Normalized provider name.
    pub provider: String,
    /// Current access token (possibly expired — that is the reason
    /// to refresh — and never logged).
    pub access_token: String,
    /// Refresh token for the token endpoint (never logged, never
    /// sent to model endpoints).
    pub refresh_token: String,
    /// Access-token expiry, unix seconds (`0` = none stated).
    pub expires_at: u64,
    /// Token endpoint URL (non-secret routing).
    pub token_url: String,
    /// Public-client id (non-secret routing).
    pub client_id: String,
}

impl OAuthGrant {
    /// True when the access token is still usable (the
    /// [`TOKEN_REFRESH_SKEW_SECS`] skew keeps turns from racing
    /// the server clock). `expires_at == 0` never expires.
    pub fn usable(&self) -> bool {
        token_usable(self.expires_at)
    }
}

impl fmt::Debug for OAuthGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthGrant")
            .field("provider", &self.provider)
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("token_url", &self.token_url)
            .field("client_id", &self.client_id)
            .finish()
    }
}

/// Unix seconds, saturating on a broken clock.
fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Owner-only gate: the file must exist with no group/other bits.
#[cfg(unix)]
fn check_permissions(path: &Path) -> Result<(), CredentialsError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::symlink_metadata(path)
        .map_err(|e| io(path, e))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        return Err(CredentialsError::UnsafePermissions {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_permissions(_path: &Path) -> Result<(), CredentialsError> {
    Ok(())
}

fn parse_file(path: &Path) -> Result<BTreeMap<String, String>, CredentialsError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BTreeMap::new());
        }
        Err(error) => return Err(io(path, error)),
    };
    if text.len() > 1 << 20 {
        return Err(CredentialsError::Io {
            path: path.to_path_buf(),
            message: "credentials file exceeds 1 MiB".to_string(),
        });
    }
    let mut out = BTreeMap::new();
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = line.split_once('=').ok_or(CredentialsError::Malformed {
            path: path.to_path_buf(),
            line: index as u32 + 1,
        })?;
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(CredentialsError::Malformed {
                path: path.to_path_buf(),
                line: index as u32 + 1,
            });
        }
        out.insert(name.to_string(), value.trim().to_string());
    }
    Ok(out)
}

/// File-backed entries. `Debug` redacts values by construction so
/// the map can appear in logs and error contexts safely.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct CredentialEntries(BTreeMap<String, String>);

impl CredentialEntries {
    /// Names present (provider derivation lives in [`list_providers`]).
    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    fn get(&self, name: &str) -> Option<&String> {
        self.0.get(name)
    }

    fn insert(&mut self, name: String, value: String) {
        self.0.insert(name, value);
    }

    fn remove(&mut self, name: &str) -> Option<String> {
        self.0.remove(name)
    }

    fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.0.iter()
    }

    /// True when no entries are stored.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for CredentialEntries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted: BTreeMap<&String, &str> =
            self.0.keys().map(|key| (key, "<redacted>")).collect();
        f.debug_struct("CredentialEntries")
            .field("entries", &redacted)
            .finish()
    }
}

/// Loads file entries, enforcing the 0600 gate when the file exists.
///
/// Only a regular file is accepted: a directory, symlink, socket, FIFO or
/// device at the store path is refused before any read, so a pre-planted
/// link cannot redirect secret reads, and the file is size-bounded before
/// its contents are loaded into memory.
pub fn load_file(path: &Path) -> Result<CredentialEntries, CredentialsError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_file() {
                return Err(CredentialsError::Io {
                    path: path.to_path_buf(),
                    message: "refusing non-regular credentials file".to_string(),
                });
            }
            check_permissions(path)?;
            if metadata.len() > 1 << 20 {
                return Err(CredentialsError::Io {
                    path: path.to_path_buf(),
                    message: "credentials file exceeds 1 MiB".to_string(),
                });
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io(path, error)),
    }
    parse_file(path).map(CredentialEntries)
}

/// One entry, env-first: process env wins over the file, and
/// whitespace-only counts as unset. Returns the raw value plus
/// whether it came from env. The returned flag is this module's only
/// provenance signal: no sibling accessor reports where a value came
/// from, so callers branch on it rather than re-deriving the answer.
fn field(entries: &CredentialEntries, provider: &str, suffix: &str) -> (String, bool) {
    let name = key_name(provider, suffix);
    if let Ok(value) = std::env::var(&name) {
        if !value.trim().is_empty() {
            return (value, true);
        }
    }
    match entries.get(&name) {
        Some(value) if !value.trim().is_empty() => (value.clone(), false),
        _ => (String::new(), false),
    }
}

/// Expiry reading: absent means the server stated no expiry
/// (usable); present must be ASCII digits, else the token is
/// unusable — fail toward refresh, never toward sending a token
/// the server already rejected.
enum Expiry {
    None,
    At(u64),
    Malformed,
}

fn parse_expiry(raw: &str) -> Expiry {
    let text = raw.trim();
    if text.is_empty() {
        return Expiry::None;
    }
    match text.parse::<u64>() {
        Ok(at) => Expiry::At(at),
        Err(_) => Expiry::Malformed,
    }
}

/// True when an access token with this expiry is still usable.
/// `0` means the server stated no expiry; otherwise the skew
/// keeps callers from racing the server clock.
fn token_usable(expires_at: u64) -> bool {
    expires_at == 0 || now_unix().saturating_add(TOKEN_REFRESH_SKEW_SECS) < expires_at
}

fn expiry_usable(expiry: &Expiry) -> bool {
    match expiry {
        Expiry::None => true,
        Expiry::At(at) => token_usable(*at),
        Expiry::Malformed => false,
    }
}

/// Resolves one provider: a usable OAuth access token first, then
/// the API key (env override first, then the file, as before).
/// An expired access token with no usable key reports
/// [`CredentialsError::TokenExpired`] so the caller can refresh
/// via [`oauth_grant`]; with nothing stored at all it reports
/// [`CredentialsError::UnknownProvider`] as before.
pub fn resolve(
    entries: &CredentialEntries,
    provider: &str,
) -> Result<ProviderCredentials, CredentialsError> {
    let provider =
        normalize_provider(provider).ok_or_else(|| CredentialsError::UnknownProvider {
            name: provider.to_string(),
        })?;
    let (access, access_env) = field(entries, &provider, ACCESS_TOKEN_SUFFIX);
    let (expires_raw, _) = field(entries, &provider, TOKEN_EXPIRES_AT_SUFFIX);
    let oauth_usable = !access.trim().is_empty() && expiry_usable(&parse_expiry(&expires_raw));
    if oauth_usable {
        let (base_url, _) = field(entries, &provider, BASE_URL_SUFFIX);
        return Ok(ProviderCredentials {
            provider,
            api_key: access,
            base_url,
            from_env: access_env,
            auth: AuthSource::OAuth,
        });
    }
    let api_name = key_name(&provider, API_KEY_SUFFIX);
    let url_name = key_name(&provider, BASE_URL_SUFFIX);
    if let Ok(key) = std::env::var(&api_name) {
        if !key.trim().is_empty() {
            return Ok(ProviderCredentials {
                provider,
                api_key: key,
                base_url: std::env::var(&url_name).unwrap_or_default(),
                from_env: true,
                auth: AuthSource::ApiKey,
            });
        }
    }
    match entries.get(&api_name) {
        Some(key) if !key.trim().is_empty() => Ok(ProviderCredentials {
            provider,
            api_key: key.clone(),
            base_url: entries.get(&url_name).cloned().unwrap_or_default(),
            from_env: false,
            auth: AuthSource::ApiKey,
        }),
        _ if !access.trim().is_empty() => Err(CredentialsError::TokenExpired { name: provider }),
        _ => Err(CredentialsError::UnknownProvider { name: provider }),
    }
}

/// Offline refresh record: `Some` when a refresh token, token
/// endpoint, and client id are all stored (each env-first, so an
/// operator can repoint the endpoint without touching the file).
/// The access token rides along (possibly expired — that is the
/// point); an absent or unreadable expiry becomes `0`.
pub fn oauth_grant(entries: &CredentialEntries, provider: &str) -> Option<OAuthGrant> {
    let provider = normalize_provider(provider)?;
    let (access_token, _) = field(entries, &provider, ACCESS_TOKEN_SUFFIX);
    let (refresh_token, _) = field(entries, &provider, REFRESH_TOKEN_SUFFIX);
    let (token_url, _) = field(entries, &provider, TOKEN_URL_SUFFIX);
    let (client_id, _) = field(entries, &provider, CLIENT_ID_SUFFIX);
    if refresh_token.trim().is_empty() || token_url.trim().is_empty() || client_id.trim().is_empty()
    {
        return None;
    }
    let (expires_raw, _) = field(entries, &provider, TOKEN_EXPIRES_AT_SUFFIX);
    let expires_at = match parse_expiry(&expires_raw) {
        Expiry::At(at) => at,
        _ => 0,
    };
    Some(OAuthGrant {
        provider,
        access_token,
        refresh_token,
        expires_at,
        token_url: token_url.trim().to_string(),
        client_id: client_id.trim().to_string(),
    })
}

/// Out-of-band registry URL for one provider (env-first, then the
/// file; trimmed). Empty when unset — the default, so Wisp stays
/// offline until an operator opts a provider into a remote
/// catalog fetch.
pub fn catalog_url(entries: &CredentialEntries, provider: &str) -> String {
    let Some(provider) = normalize_provider(provider) else {
        return String::new();
    };
    field(entries, &provider, CATALOG_URL_SUFFIX)
        .0
        .trim()
        .to_string()
}

/// Provider names with a non-empty `WISP_PROVIDER_<NAME>_API_KEY`
/// or `WISP_PROVIDER_<NAME>_ACCESS_TOKEN` in the process
/// environment (never values). Together with [`list_providers`]
/// this makes env-only hookup discoverable: no file needs to
/// exist. An OAuth-only provider (token, no static key) is
/// discoverable through its access token.
pub fn env_providers() -> Vec<String> {
    let mut names: Vec<String> = std::env::vars()
        .filter_map(|(key, value)| {
            let bare = key.strip_prefix(PROVIDER_KEY_PREFIX)?;
            let bare = bare
                .strip_suffix(API_KEY_SUFFIX)
                .or_else(|| bare.strip_suffix(ACCESS_TOKEN_SUFFIX))?;
            if value.trim().is_empty() {
                return None;
            }
            normalize_provider(&bare.to_lowercase())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Provider names present in the file (never values): entries
/// holding an API key or an OAuth access token.
pub fn list_providers(entries: &CredentialEntries) -> Vec<String> {
    let mut names: Vec<String> = entries
        .names()
        .filter_map(|key| {
            let bare = key.strip_prefix(PROVIDER_KEY_PREFIX)?;
            bare.strip_suffix(API_KEY_SUFFIX)
                .or_else(|| bare.strip_suffix(ACCESS_TOKEN_SUFFIX))
                .map(|name| name.to_lowercase())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Provider names with a stored base URL and no stored key or
/// token: the keyless-endpoint listing. A keyed entry never
/// appears here — the key is the stronger credential, and the
/// keyless set lives in the provider crate, so the CLI filters
/// this list rather than this crate naming it.
pub fn keyless_providers(entries: &CredentialEntries) -> Vec<String> {
    let mut names: Vec<String> = entries
        .names()
        .filter_map(|key| {
            let bare = key.strip_prefix(PROVIDER_KEY_PREFIX)?;
            let name = bare.strip_suffix(BASE_URL_SUFFIX)?;
            let upper = format!("{PROVIDER_KEY_PREFIX}{name}");
            let has_key = entries
                .get(&format!("{upper}{API_KEY_SUFFIX}"))
                .is_some_and(|value| !value.trim().is_empty())
                || entries
                    .get(&format!("{upper}{ACCESS_TOKEN_SUFFIX}"))
                    .is_some_and(|value| !value.trim().is_empty());
            if has_key {
                return None;
            }
            if !entries
                .get(key)
                .is_some_and(|value| !value.trim().is_empty())
            {
                return None;
            }
            Some(name.to_lowercase())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The stored base URL for one provider's keyless entry, when it
/// has one. `None` for keyed entries is not this function's
/// business — the CLI only asks after keyed resolution fails —
/// so it answers the URL question alone.
pub fn keyless_base_url(entries: &CredentialEntries, provider: &str) -> Option<String> {
    let provider = normalize_provider(provider)?;
    entries
        .get(&key_name(&provider, BASE_URL_SUFFIX))
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.trim().to_string())
}

/// Stores one provider, creating the file `0600` when missing and
/// preserving existing entries. Refuses unsafe existing files.
pub fn store(
    path: &Path,
    provider: &str,
    api_key: &str,
    base_url: &str,
) -> Result<(), CredentialsError> {
    let provider =
        normalize_provider(provider).ok_or_else(|| CredentialsError::UnknownProvider {
            name: provider.to_string(),
        })?;
    if api_key.trim().is_empty() {
        return Err(CredentialsError::Io {
            path: path.to_path_buf(),
            message: "refusing empty api key".to_string(),
        });
    }
    if api_key.contains(['\n', '\r']) || base_url.contains(['\n', '\r']) {
        return Err(CredentialsError::Io {
            path: path.to_path_buf(),
            message: "credential contains line break".to_string(),
        });
    }
    let mut entries = load_file(path)?;
    entries.insert(key_name(&provider, API_KEY_SUFFIX), api_key.to_string());
    if base_url.trim().is_empty() {
        entries.remove(&key_name(&provider, BASE_URL_SUFFIX));
    } else {
        entries.insert(
            key_name(&provider, BASE_URL_SUFFIX),
            base_url.trim().to_string(),
        );
    }
    write_entries(path, &entries)
}

/// Stores a keyless endpoint: the base URL alone, with any
/// previously stored key or token grant removed. A local server
/// has no credential, so there is nothing to keep but where it
/// listens — and a stale grant must not shadow the operator's
/// explicit choice to connect with nothing. Empty endpoints
/// refuse: an entry that names nowhere is undiscoverable by
/// construction, so storing it would be a silent no-op.
pub fn store_keyless(path: &Path, provider: &str, base_url: &str) -> Result<(), CredentialsError> {
    let provider =
        normalize_provider(provider).ok_or_else(|| CredentialsError::UnknownProvider {
            name: provider.to_string(),
        })?;
    if base_url.trim().is_empty() {
        return Err(CredentialsError::Io {
            path: path.to_path_buf(),
            message: "refusing empty keyless endpoint".to_string(),
        });
    }
    if base_url.contains(['\n', '\r']) {
        return Err(CredentialsError::Io {
            path: path.to_path_buf(),
            message: "credential contains line break".to_string(),
        });
    }
    let mut entries = load_file(path)?;
    for suffix in [
        API_KEY_SUFFIX,
        ACCESS_TOKEN_SUFFIX,
        REFRESH_TOKEN_SUFFIX,
        TOKEN_EXPIRES_AT_SUFFIX,
        TOKEN_URL_SUFFIX,
        CLIENT_ID_SUFFIX,
    ] {
        entries.remove(&key_name(&provider, suffix));
    }
    entries.insert(
        key_name(&provider, BASE_URL_SUFFIX),
        base_url.trim().to_string(),
    );
    write_entries(path, &entries)
}

/// Writes the entry map atomically under 0600 (the placement
/// shared by [`store`] and [`store_oauth`]).
fn write_entries(path: &Path, entries: &CredentialEntries) -> Result<(), CredentialsError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| io(path, e))?;
        }
    }
    let mut text = String::from("# wisp credentials — mode 0600, never commit, never print\n");
    for (name, value) in entries.iter() {
        text.push_str(name);
        text.push('=');
        text.push_str(value);
        text.push('\n');
    }
    // Atomic placement with secrets never touching loose permissions:
    // the temp is exclusive (`O_EXCL`, pid-qualified against
    // concurrent stores), chmodded 0600 while still empty, then
    // filled, synced, and renamed over the live file. A kill mid-write
    // leaves the previous store intact, never a half file — and a
    // pre-planted symlink errors instead of receiving the secrets.
    // The syncs are what make that true across a crash or power loss,
    // not just across an in-process error: without them the rename is
    // ordered but not durable, and `stored` would be a lie.
    let pid = std::process::id();
    for _ in 0..100 {
        let id = STORE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("{pid}-{id}.tmp"));
        // The mode is set at create, not after: a `create_new` file exists
        // 0666 & ~umask until the later chmod, so the secret store is
        // briefly group/other-readable under a permissive umask. `wisp-fs`
        // already opens with the mode at create time.
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = match options.open(&tmp) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io(path, error)),
        };
        let write = (|| -> std::io::Result<()> {
            use std::io::Write;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
            }
            let mut file = file;
            file.write_all(text.as_bytes())?;
            // Durable, not merely ordered: `rename` publishes the new
            // contents to other processes, but nothing reaches the
            // disk until it is synced. Without these two, a crash or
            // power loss right after `wisp login` reported "stored"
            // could leave the PREVIOUS store in place — the old file,
            // not a half one, which is why the failure is silent
            // rather than obvious. The file sync covers the bytes and
            // the parent sync covers the rename that names them.
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, path)?;
            #[cfg(unix)]
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::File::open(parent)?.sync_all()?;
                }
            }
            Ok(())
        })();
        if write.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        return write.map_err(|e| io(path, e));
    }
    Err(io(
        path,
        std::io::Error::new(std::io::ErrorKind::AlreadyExists, "temp file contention"),
    ))
}

/// Stores one OAuth grant, creating the file `0600` when missing
/// and preserving existing entries. Refuses unsafe existing
/// files. The token endpoint and client id are required (a grant
/// without them cannot refresh); an empty refresh token or a
/// zero `expires_at` drops that entry (some servers mint
/// non-expiring tokens with no refresh piece).
pub fn store_oauth(
    path: &Path,
    provider: &str,
    access_token: &str,
    refresh_token: &str,
    expires_at: u64,
    token_url: &str,
    client_id: &str,
) -> Result<(), CredentialsError> {
    let provider =
        normalize_provider(provider).ok_or_else(|| CredentialsError::UnknownProvider {
            name: provider.to_string(),
        })?;
    if access_token.trim().is_empty() {
        return Err(CredentialsError::Io {
            path: path.to_path_buf(),
            message: "refusing empty access token".to_string(),
        });
    }
    if token_url.trim().is_empty() || client_id.trim().is_empty() {
        return Err(CredentialsError::Io {
            path: path.to_path_buf(),
            message: "oauth grant needs token endpoint and client id".to_string(),
        });
    }
    if !(token_url.trim().starts_with("http://") || token_url.trim().starts_with("https://")) {
        return Err(CredentialsError::Io {
            path: path.to_path_buf(),
            message: "token endpoint must be http(s)".to_string(),
        });
    }
    for value in [access_token, refresh_token, token_url, client_id] {
        if value.contains(['\n', '\r']) {
            return Err(CredentialsError::Io {
                path: path.to_path_buf(),
                message: "credential contains line break".to_string(),
            });
        }
    }
    let mut entries = load_file(path)?;
    entries.insert(
        key_name(&provider, ACCESS_TOKEN_SUFFIX),
        access_token.to_string(),
    );
    if refresh_token.trim().is_empty() {
        entries.remove(&key_name(&provider, REFRESH_TOKEN_SUFFIX));
    } else {
        entries.insert(
            key_name(&provider, REFRESH_TOKEN_SUFFIX),
            refresh_token.to_string(),
        );
    }
    if expires_at == 0 {
        entries.remove(&key_name(&provider, TOKEN_EXPIRES_AT_SUFFIX));
    } else {
        entries.insert(
            key_name(&provider, TOKEN_EXPIRES_AT_SUFFIX),
            expires_at.to_string(),
        );
    }
    entries.insert(
        key_name(&provider, TOKEN_URL_SUFFIX),
        token_url.trim().to_string(),
    );
    entries.insert(
        key_name(&provider, CLIENT_ID_SUFFIX),
        client_id.trim().to_string(),
    );
    write_entries(path, &entries)
}

/// Removes one provider — API key, base and catalog URLs, and
/// the whole OAuth grant — and errors when nothing was stored.
pub fn remove(path: &Path, provider: &str) -> Result<(), CredentialsError> {
    let provider =
        normalize_provider(provider).ok_or_else(|| CredentialsError::UnknownProvider {
            name: provider.to_string(),
        })?;
    let mut entries = load_file(path)?;
    let mut removed = false;
    for suffix in [
        API_KEY_SUFFIX,
        BASE_URL_SUFFIX,
        CATALOG_URL_SUFFIX,
        ACCESS_TOKEN_SUFFIX,
        REFRESH_TOKEN_SUFFIX,
        TOKEN_EXPIRES_AT_SUFFIX,
        TOKEN_URL_SUFFIX,
        CLIENT_ID_SUFFIX,
    ] {
        removed |= entries.remove(&key_name(&provider, suffix)).is_some();
    }
    if !removed {
        return Err(CredentialsError::UnknownProvider { name: provider });
    }
    write_entries(path, &entries)
}
