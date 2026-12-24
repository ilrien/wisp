//! Read-only credential & catalog bridge for SubQ Savant and locally installed harnesses (Pi / OpenCode).
//!
//! Credentials remain in their own operator-owned stores (`~/.config/subq/key`,
//! `~/.pi/agent/auth.json`, or explicit `WISP_OPENCODE_AUTH_FILE` / `WISP_PI_AUTH_FILE` /
//! `WISP_SUBQ_KEY_FILE`). Wisp reads them read-only at resolution time without copying
//! secrets into `credentials.env`. Wisp's own env vars and `credentials.env` still win.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use config::credentials::{
    normalize_provider, AuthSource, CredentialEntries, CredentialsError, ProviderCredentials,
    CREDENTIALS_FILE_ENV,
};
use provider::{default_base_url, shape_for_provider, ApiShape, JVal};

/// Explicitly enables the OpenCode auth bridge and selects its source file.
pub const OPENCODE_AUTH_FILE_ENV: &str = "WISP_OPENCODE_AUTH_FILE";
/// Explicit path override for Pi's `auth.json` (defaults to `$HOME/.pi/agent/auth.json` when ambient).
pub const PI_AUTH_FILE_ENV: &str = "WISP_PI_AUTH_FILE";
/// Explicit path override for SubQ Savant's key file (defaults to `$HOME/.config/subq/key` when ambient).
pub const SUBQ_KEY_FILE_ENV: &str = "WISP_SUBQ_KEY_FILE";
/// Explicit path override for Pi's `models.json`.
pub const PI_MODELS_FILE_ENV: &str = "WISP_PI_MODELS_FILE";
/// Explicit path override for Pi's `models-store.json`.
pub const PI_MODELS_STORE_FILE_ENV: &str = "WISP_PI_MODELS_STORE_FILE";

const MAX_KEY_BYTES: usize = 8192;
const MAX_AUTH_BYTES: usize = 1 << 20;
const MAX_MODELS_FILE_BYTES: usize = 8 << 20;
const OAUTH_EXPIRY_SKEW_SECS: u64 = 30;
const MAX_PI_CATALOG_PER_PROVIDER: usize = 512;

/// Wisp provider name, source auth field, normalized Wisp name for `WISP_OPENCODE_AUTH_FILE`.
const OPENCODE_BRIDGES: &[(&str, &str, &str)] = &[
    ("opencode-go", "opencode-go", "opencode_go"),
    (
        "minimax-coding-plan",
        "minimax-coding-plan",
        "minimax_coding_plan",
    ),
];

/// Metadata for a model discovered from Pi's `models.json` or `models-store.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiModelInfo {
    pub id: String,
    pub label: String,
    pub reasoning: bool,
    pub image_input: bool,
    pub context_tokens: Option<u64>,
}

fn ambient_home_bridge_enabled() -> bool {
    std::env::var_os(CREDENTIALS_FILE_ENV).is_none()
}

fn env_path_or_default(
    env_name: &str,
    default_rel: &[&str],
    allow_ambient: bool,
) -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os(env_name) {
        if raw.is_empty() {
            return None;
        }
        return Some(PathBuf::from(raw));
    }
    if !allow_ambient {
        return None;
    }
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    let mut path = PathBuf::from(home);
    for segment in default_rel {
        path.push(segment);
    }
    Some(path)
}

fn opencode_auth_file() -> Option<PathBuf> {
    std::env::var_os(OPENCODE_AUTH_FILE_ENV)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

fn pi_auth_file() -> Option<PathBuf> {
    env_path_or_default(
        PI_AUTH_FILE_ENV,
        &[".pi", "agent", "auth.json"],
        ambient_home_bridge_enabled(),
    )
}

fn subq_key_file() -> Option<PathBuf> {
    env_path_or_default(
        SUBQ_KEY_FILE_ENV,
        &[".config", "subq", "key"],
        ambient_home_bridge_enabled(),
    )
}

fn pi_models_enabled() -> bool {
    ambient_home_bridge_enabled()
        || std::env::var_os(PI_AUTH_FILE_ENV).is_some_and(|v| !v.is_empty())
        || std::env::var_os(PI_MODELS_FILE_ENV).is_some_and(|v| !v.is_empty())
        || std::env::var_os(PI_MODELS_STORE_FILE_ENV).is_some_and(|v| !v.is_empty())
}

fn pi_models_file() -> Option<PathBuf> {
    env_path_or_default(
        PI_MODELS_FILE_ENV,
        &[".pi", "agent", "models.json"],
        pi_models_enabled(),
    )
}

fn pi_models_store_file() -> Option<PathBuf> {
    env_path_or_default(
        PI_MODELS_STORE_FILE_ENV,
        &[".pi", "agent", "models-store.json"],
        pi_models_enabled(),
    )
}

fn open_auth_file(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
    }
    #[cfg(not(unix))]
    {
        std::fs::File::open(path)
    }
}

fn read_bounded_file(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > max_bytes as u64 {
        return None;
    }
    let file = open_auth_file(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > max_bytes as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    Some(bytes)
}

fn valid_bearer(raw: &str, trim_newlines: bool) -> Option<String> {
    let key = if trim_newlines {
        raw.trim()
    } else {
        raw.trim_matches(' ')
    };
    if key.is_empty()
        || key.len() > MAX_KEY_BYTES
        || !key.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return None;
    }
    Some(key.to_string())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn oauth_token_unexpired(entry: &JVal) -> bool {
    let Some(exp_val) = entry.get("expires") else {
        return true;
    };
    let Some(raw_exp) = exp_val.as_u64() else {
        return false;
    };
    let exp_secs = if raw_exp > 10_000_000_000 {
        raw_exp / 1000
    } else {
        raw_exp
    };
    exp_secs > now_secs().saturating_add(OAUTH_EXPIRY_SKEW_SECS)
}

/// Reads one named bearer key from OpenCode auth (`{"<src>":{"type":"api","key":"..."}}`).
fn opencode_key_for(path: &Path, source: &str) -> Option<String> {
    let bytes = read_bounded_file(path, MAX_AUTH_BYTES)?;
    let doc = provider::parse_json(&bytes).ok()?;
    let entry = doc.get(source)?;
    if entry.get("type")?.as_str()? != "api" {
        return None;
    }
    valid_bearer(entry.get("key")?.as_str()?, false)
}

fn pi_entry_bearer(entry: &JVal) -> Option<String> {
    match entry.get("type").and_then(JVal::as_str) {
        Some("api" | "api_key") | None => valid_bearer(entry.get("key")?.as_str()?, false),
        Some("oauth") => {
            if !oauth_token_unexpired(entry) {
                return None;
            }
            valid_bearer(entry.get("access")?.as_str()?, false)
        }
        _ => None,
    }
}

fn api_matches_shape(api: Option<&str>, shape: ApiShape) -> bool {
    match shape {
        ApiShape::OpenAi => matches!(api, None | Some("openai-completions" | "openai")),
        ApiShape::Anthropic => matches!(api, None | Some("anthropic-messages" | "anthropic")),
        ApiShape::Gemini => matches!(api, None | Some("google-generative-ai" | "gemini")),
    }
}

fn valid_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        && trimmed.len() <= 512
        && !trimmed.bytes().any(|b| b <= b' ' || b == 0x7f)
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct PiProviderModels {
    compatible_base_url: Option<String>,
    from_user_models_json: bool,
    models: Vec<PiModelInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    path: Option<PathBuf>,
    len: u64,
    modified_ns: u128,
}

fn file_stamp(path: Option<PathBuf>) -> FileStamp {
    let Some(ref p) = path else {
        return FileStamp {
            path: None,
            len: 0,
            modified_ns: 0,
        };
    };
    match std::fs::symlink_metadata(p) {
        Ok(meta) if meta.is_file() => {
            let modified_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            FileStamp {
                path,
                len: meta.len(),
                modified_ns,
            }
        }
        _ => FileStamp {
            path,
            len: 0,
            modified_ns: 0,
        },
    }
}

struct CachedPiCatalog {
    models_stamp: FileStamp,
    store_stamp: FileStamp,
    by_provider: BTreeMap<String, PiProviderModels>,
}

static PI_CATALOG_CACHE: std::sync::Mutex<Option<CachedPiCatalog>> = std::sync::Mutex::new(None);

fn collect_pi_provider_models_into(
    doc: &JVal,
    is_models_json: bool,
    out_map: &mut BTreeMap<String, PiProviderModels>,
    seen_map: &mut BTreeMap<String, BTreeSet<String>>,
) {
    let root = if is_models_json {
        doc.get("providers")
    } else {
        Some(doc)
    };
    let Some(JVal::Obj(entries)) = root else {
        return;
    };
    for (raw_name, cfg) in entries {
        let Some(norm_target) = normalize_provider(raw_name) else {
            continue;
        };
        let shape = shape_for_provider(&norm_target);
        let out = out_map
            .entry(norm_target.clone())
            .or_insert_with(|| PiProviderModels {
                compatible_base_url: None,
                from_user_models_json: is_models_json,
                models: Vec::new(),
            });
        if is_models_json {
            out.from_user_models_json = true;
        }
        let seen = seen_map.entry(norm_target).or_default();

        let prov_api = cfg.get("api").and_then(JVal::as_str);
        if out.compatible_base_url.is_none() && api_matches_shape(prov_api, shape) {
            if let Some(url) = cfg
                .get("baseUrl")
                .and_then(JVal::as_str)
                .and_then(valid_http_url)
            {
                out.compatible_base_url = Some(url);
            }
        }
        let Some(JVal::Arr(models)) = cfg.get("models") else {
            continue;
        };
        for m in models {
            if out.models.len() >= MAX_PI_CATALOG_PER_PROVIDER {
                break;
            }
            let Some(id) = m.get("id").and_then(JVal::as_str) else {
                continue;
            };
            let id_trimmed = id.trim();
            if id_trimmed.is_empty()
                || id_trimmed.len() > 160
                || id_trimmed.starts_with('-')
                || id_trimmed
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control())
            {
                continue;
            }
            let model_api = m.get("api").and_then(JVal::as_str).or(prov_api);
            if out.compatible_base_url.is_none() && api_matches_shape(model_api, shape) {
                if let Some(url) = m
                    .get("baseUrl")
                    .and_then(JVal::as_str)
                    .and_then(valid_http_url)
                {
                    out.compatible_base_url = Some(url);
                }
            }
            if !seen.insert(id_trimmed.to_string()) {
                continue;
            }
            let label = m
                .get("name")
                .and_then(JVal::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(id_trimmed)
                .to_string();
            let reasoning = m
                .get("reasoning")
                .and_then(|v| match v {
                    JVal::Bool(b) => Some(*b),
                    _ => None,
                })
                .unwrap_or(false);
            let image_input = match m.get("input") {
                Some(JVal::Arr(inputs)) => inputs.iter().any(|item| item.as_str() == Some("image")),
                _ => false,
            };
            let context_tokens = m
                .get("contextWindow")
                .and_then(JVal::as_u64)
                .filter(|&w| w > 0);
            out.models.push(PiModelInfo {
                id: id_trimmed.to_string(),
                label,
                reasoning,
                image_input,
                context_tokens,
            });
        }
    }
}

#[cfg(test)]
fn collect_pi_provider_models(
    doc: &JVal,
    norm_target: &str,
    _shape: ApiShape,
    is_models_json: bool,
) -> PiProviderModels {
    let mut map = BTreeMap::new();
    let mut seen = BTreeMap::new();
    collect_pi_provider_models_into(doc, is_models_json, &mut map, &mut seen);
    map.remove(norm_target).unwrap_or(PiProviderModels {
        compatible_base_url: None,
        from_user_models_json: false,
        models: Vec::new(),
    })
}

fn load_pi_provider_models(norm_provider: &str) -> PiProviderModels {
    load_pi_provider_models_at(norm_provider, pi_models_file(), pi_models_store_file())
}

fn load_pi_provider_models_at(
    norm_provider: &str,
    models_path: Option<PathBuf>,
    store_path: Option<PathBuf>,
) -> PiProviderModels {
    let models_stamp = file_stamp(models_path);
    let store_stamp = file_stamp(store_path);

    let mut guard = PI_CATALOG_CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let cache_hit = guard
        .as_ref()
        .is_some_and(|c| c.models_stamp == models_stamp && c.store_stamp == store_stamp);
    if !cache_hit {
        let mut by_provider = BTreeMap::new();
        let mut seen_map = BTreeMap::new();
        for (maybe_path, is_models_json) in [(&models_stamp.path, true), (&store_stamp.path, false)]
        {
            let Some(path) = maybe_path else {
                continue;
            };
            let Some(bytes) = read_bounded_file(path, MAX_MODELS_FILE_BYTES) else {
                continue;
            };
            let Ok(doc) = provider::parse_json_floats(&bytes) else {
                continue;
            };
            collect_pi_provider_models_into(&doc, is_models_json, &mut by_provider, &mut seen_map);
        }
        *guard = Some(CachedPiCatalog {
            models_stamp,
            store_stamp,
            by_provider,
        });
    }
    guard
        .as_ref()
        .and_then(|c| c.by_provider.get(norm_provider))
        .cloned()
        .unwrap_or(PiProviderModels {
            compatible_base_url: None,
            from_user_models_json: false,
            models: Vec::new(),
        })
}

/// Models discovered from Pi (`models.json` + `models-store.json`) for `provider`.
pub fn pi_catalog_models(provider: &str) -> Vec<PiModelInfo> {
    let Some(norm) = normalize_provider(provider) else {
        return Vec::new();
    };
    load_pi_provider_models(&norm).models
}

/// Context window from Pi (`models.json` + `models-store.json`), if recorded.
pub fn pi_model_context_window(provider: &str, model: &str) -> Option<u64> {
    pi_catalog_models(provider)
        .into_iter()
        .find(|m| m.id == model)
        .and_then(|m| m.context_tokens)
}

fn subq_credentials(norm_provider: &str) -> Option<ProviderCredentials> {
    if norm_provider != "subq" {
        return None;
    }
    let key_from_file = subq_key_file()
        .and_then(|path| read_bounded_file(&path, MAX_KEY_BYTES))
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .and_then(|text| valid_bearer(&text, true));
    let (api_key, from_env) = match key_from_file {
        Some(key) => (key, false),
        None => {
            if !ambient_home_bridge_enabled()
                && std::env::var_os(SUBQ_KEY_FILE_ENV).is_none_or(|v| v.is_empty())
            {
                return None;
            }
            let env_key = std::env::var("SUBQ_API_KEY")
                .ok()
                .and_then(|text| valid_bearer(&text, true))?;
            (env_key, true)
        }
    };
    let pi_info = load_pi_provider_models("subq");
    let base_url = pi_info
        .compatible_base_url
        .or_else(|| default_base_url("subq").map(str::to_owned))?;
    Some(ProviderCredentials {
        provider: "subq".to_string(),
        api_key,
        base_url,
        from_env,
        auth: AuthSource::External,
    })
}

fn pi_auth_entries() -> BTreeMap<String, (String, String)> {
    let mut map = BTreeMap::new();
    let Some(path) = pi_auth_file() else {
        return map;
    };
    let Some(bytes) = read_bounded_file(&path, MAX_AUTH_BYTES) else {
        return map;
    };
    let Ok(JVal::Obj(entries)) = provider::parse_json(&bytes) else {
        return map;
    };
    for (raw_name, entry) in entries {
        let Some(mut norm) = normalize_provider(&raw_name) else {
            continue;
        };
        if norm == "kilo" {
            norm = "kilocode".to_string();
        }
        if let Some(token) = pi_entry_bearer(&entry) {
            if norm == "kilocode" && raw_name == "kilo" && map.contains_key("kilocode") {
                continue;
            }
            map.insert(norm, (raw_name, token));
        }
    }
    map
}

fn pi_compatible_base_url(norm: &str, raw_name: &str) -> Option<String> {
    let known = default_base_url(norm).or_else(|| default_base_url(raw_name));
    let pi_info = load_pi_provider_models(norm);
    // Only advertise Pi providers that either have a known compatible Wisp default URL
    // or were explicitly configured by the user in Pi's `models.json` (excludes broken
    // `models-store`-only harnesses like `workbuddy`).
    if known.is_none() && !pi_info.from_user_models_json {
        return None;
    }
    pi_info
        .compatible_base_url
        .or_else(|| known.map(str::to_owned))
}

fn pi_credentials(norm_provider: &str) -> Option<ProviderCredentials> {
    let entries = pi_auth_entries();
    let (raw_name, api_key) = entries.get(norm_provider)?;
    let base_url = pi_compatible_base_url(norm_provider, raw_name)?;
    Some(ProviderCredentials {
        provider: norm_provider.to_string(),
        api_key: api_key.clone(),
        base_url,
        from_env: false,
        auth: AuthSource::External,
    })
}

fn opencode_credentials_from_file(path: &Path, normalized: &str) -> Option<ProviderCredentials> {
    let bridge = OPENCODE_BRIDGES
        .iter()
        .find(|(_, _, normalized_source)| *normalized_source == normalized)?;
    let api_key = opencode_key_for(path, bridge.1)?;
    let base_url = default_base_url(bridge.0)?.to_owned();
    Some(ProviderCredentials {
        provider: normalized.to_string(),
        api_key,
        base_url,
        from_env: false,
        auth: AuthSource::External,
    })
}

/// The bridge's credentials for one provider, when an external store owns one.
pub fn external_credentials(provider: &str) -> Option<ProviderCredentials> {
    let normalized = normalize_provider(provider)?;
    if let Some(path) = opencode_auth_file() {
        if let Some(creds) = opencode_credentials_from_file(&path, &normalized) {
            return Some(creds);
        }
    }
    if let Some(creds) = subq_credentials(&normalized) {
        return Some(creds);
    }
    pi_credentials(&normalized)
}

/// Human description of which external mechanism enabled `provider`, for `wisp logout`.
pub fn bridge_source_hint(provider: &str) -> &'static str {
    let Some(normalized) = normalize_provider(provider) else {
        return OPENCODE_AUTH_FILE_ENV;
    };
    if let Some(path) = opencode_auth_file() {
        if opencode_credentials_from_file(&path, &normalized).is_some() {
            return OPENCODE_AUTH_FILE_ENV;
        }
    }
    if subq_credentials(&normalized).is_some() {
        return "~/.config/subq/key (or WISP_SUBQ_KEY_FILE)";
    }
    if pi_credentials(&normalized).is_some() {
        return "~/.pi/agent/auth.json (or set WISP_PI_AUTH_FILE=\"\")";
    }
    OPENCODE_AUTH_FILE_ENV
}

/// Resolve Wisp's own stored credentials first, then the read-only
/// external bridges (OpenCode, SubQ Savant key file, Pi `auth.json`).
pub fn resolve(
    entries: &CredentialEntries,
    provider: &str,
) -> Result<ProviderCredentials, CredentialsError> {
    with_bridge(config::credentials::resolve(entries, provider), || {
        external_credentials(provider)
    })
}

fn with_bridge(
    primary: Result<ProviderCredentials, CredentialsError>,
    bridge: impl FnOnce() -> Option<ProviderCredentials>,
) -> Result<ProviderCredentials, CredentialsError> {
    match primary {
        Ok(creds) => Ok(creds),
        Err(error @ CredentialsError::UnknownProvider { .. }) => bridge().ok_or(error),
        Err(error) => Err(error),
    }
}

/// Providers made usable by the read-only external bridges, normalized like `list_providers`.
pub fn providers() -> Vec<String> {
    let mut found: BTreeSet<String> = BTreeSet::new();
    if let Some(path) = opencode_auth_file() {
        for (name, _, normalized) in OPENCODE_BRIDGES {
            if opencode_credentials_from_file(&path, name)
                .or_else(|| opencode_credentials_from_file(&path, normalized))
                .is_some()
            {
                found.insert((*normalized).to_string());
            }
        }
    }
    if subq_credentials("subq").is_some() {
        found.insert("subq".to_string());
    }
    for (norm, (raw_name, _)) in pi_auth_entries() {
        if pi_compatible_base_url(&norm, &raw_name).is_some() {
            found.insert(norm);
        }
    }
    found.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opencode_from_file(path: &Path, provider: &str) -> Option<ProviderCredentials> {
        let normalized = normalize_provider(provider)?;
        opencode_credentials_from_file(path, &normalized)
    }

    #[test]
    fn borrowed_credentials_use_only_the_matching_api_entry_and_canonical_target() {
        let scratch = testsupport::scratch::scratch("wisp-external-auth");
        let path = scratch.as_path().join("auth.json");
        std::fs::write(
            &path,
            r#"{"opencode-go":{"type":"api","key":"bridge-key"},"minimax-coding-plan":{"type":"api","key":"plan-key"}}"#,
        )
        .expect("write auth");
        let go = opencode_from_file(&path, "opencode-go").expect("opencode-go resolves");
        assert_eq!(go.api_key, "bridge-key");
        assert_eq!(go.auth, AuthSource::External);
        assert!(!format!("{go:?}").contains("bridge-key"));

        let plan = opencode_from_file(&path, "minimax_coding_plan").expect("minimax resolves");
        assert_eq!(plan.api_key, "plan-key");
        assert_eq!(plan.base_url, "https://api.minimax.io/anthropic");
        assert!(opencode_from_file(&path, "openai").is_none());
        assert!(opencode_from_file(&path, "unknown").is_none());
    }

    #[test]
    fn primary_credentials_and_expired_grants_take_precedence() {
        let primary = ProviderCredentials {
            provider: "minimax_coding_plan".to_string(),
            api_key: "own-key".to_string(),
            base_url: "http://localhost:8080".to_string(),
            from_env: false,
            auth: AuthSource::ApiKey,
        };
        let result = with_bridge(Ok(primary), || panic!("must keep primary credentials"));
        assert_eq!(result.expect("primary").api_key, "own-key");

        let expired = CredentialsError::TokenExpired {
            name: "minimax_coding_plan".to_string(),
        };
        let result = with_bridge(Err(expired.clone()), || {
            panic!("must refresh existing grant")
        });
        assert_eq!(result.unwrap_err(), expired);
    }

    #[test]
    fn bounded_reader_rejects_oversize_non_file_and_non_api_entries() {
        let scratch = testsupport::scratch::scratch("wisp-bridge-bounds");
        let path = scratch.as_path().join("auth.json");
        let source = "minimax-coding-plan";
        assert!(super::opencode_key_for(scratch.as_path(), source).is_none());
        std::fs::File::create(&path)
            .expect("create")
            .set_len((super::MAX_AUTH_BYTES + 1) as u64)
            .expect("set_len");
        assert!(super::opencode_key_for(&path, source).is_none());
        std::fs::write(
            &path,
            r#"{"minimax-coding-plan":{"type":"oauth","key":"k"}}"#,
        )
        .expect("write");
        assert!(super::opencode_key_for(&path, source).is_none());
        std::fs::write(
            &path,
            r#"{"minimax-coding-plan":{"type":"api","key":"bad line\n"}}"#,
        )
        .expect("write");
        assert!(super::opencode_key_for(&path, source).is_none());
        #[cfg(unix)]
        {
            let target = scratch.as_path().join("target.json");
            let link = scratch.as_path().join("link.json");
            std::fs::write(
                &target,
                r#"{"opencode-go":{"type":"api","key":"bridge-key"}}"#,
            )
            .expect("write");
            std::os::unix::fs::symlink(&target, &link).expect("symlink");
            assert!(super::opencode_key_for(&link, "opencode-go").is_none());
        }
    }

    #[test]
    fn pi_auth_and_models_parser_supports_api_key_oauth_expiry_and_shape_filtering() {
        let valid = provider::parse_json(
            br#"{
                "subq":{"type":"api_key","key":"sk-subq"},
                "kilocode":{"type":"oauth","access":"kilo-tok","expires":4102444800000},
                "stale":{"type":"oauth","access":"old-tok","expires":1000}
            }"#,
        )
        .expect("auth json");
        assert_eq!(
            pi_entry_bearer(valid.get("subq").expect("subq")).as_deref(),
            Some("sk-subq")
        );
        assert_eq!(
            pi_entry_bearer(valid.get("kilocode").expect("kilo")).as_deref(),
            Some("kilo-tok")
        );
        assert!(pi_entry_bearer(valid.get("stale").expect("stale")).is_none());

        let models_doc = provider::parse_json_floats(
            br#"{"providers":{
                "subq":{
                    "baseUrl":"https://api.subq.ai/v1",
                    "api":"openai-completions",
                    "models":[
                        {"id":"subq-savant-1.4","name":"Savant 1.4","reasoning":true,"input":["text","image"],"cost":{"input":0.25,"output":1.25},"contextWindow":128000}
                    ]
                },
                "mistral":{
                    "models":[
                        {"id":"codestral-latest","baseUrl":"https://api.mistral.ai","api":"mistral-conversations","cost":{"input":0.3,"output":0.9},"contextWindow":256000}
                    ]
                }
            }}"#,
        )
        .expect("models json with decimal cost");

        let subq_models = collect_pi_provider_models(&models_doc, "subq", ApiShape::OpenAi, true);
        assert_eq!(
            subq_models.compatible_base_url.as_deref(),
            Some("https://api.subq.ai/v1")
        );
        assert_eq!(subq_models.models.len(), 1);
        assert_eq!(subq_models.models[0].id, "subq-savant-1.4");
        assert!(subq_models.models[0].reasoning);
        assert!(subq_models.models[0].image_input);
        assert_eq!(subq_models.models[0].context_tokens, Some(128000));

        // Mistral's `mistral-conversations` baseUrl must NOT override OpenAi `/v1` default!
        let mistral_models =
            collect_pi_provider_models(&models_doc, "mistral", ApiShape::OpenAi, true);
        assert!(mistral_models.compatible_base_url.is_none());
        assert_eq!(mistral_models.models.len(), 1);
        assert_eq!(mistral_models.models[0].id, "codestral-latest");

        // OAuth entries with a non-numeric expiry or empty bearer are
        // unusable rather than guessed: fail toward re-login.
        let malformed = provider::parse_json(
            br#"{
                "bad-expiry":{"type":"oauth","access":"tok","expires":"tomorrow"},
                "empty":{"type":"api","key":"   "},
                "newline":{"type":"api","key":"bad\nkey"},
                "unknown-type":{"type":"bearer","key":"tok"}
            }"#,
        )
        .expect("malformed auth json");
        for name in ["bad-expiry", "empty", "newline", "unknown-type"] {
            assert!(
                pi_entry_bearer(malformed.get(name).expect("entry")).is_none(),
                "{name} must not resolve"
            );
        }
    }

    #[test]
    fn bounded_reader_rejects_directories_sockets_and_corrupt_sources() {
        let scratch = testsupport::scratch::scratch("wisp-bridge-corrupt");
        let dir_path = scratch.as_path().join("auth-dir");
        std::fs::create_dir(&dir_path).expect("create dir");
        assert!(super::read_bounded_file(&dir_path, super::MAX_AUTH_BYTES).is_none());
        assert!(super::opencode_key_for(&dir_path, "opencode-go").is_none());

        #[cfg(unix)]
        {
            let sock_path = scratch.as_path().join("auth.sock");
            let _listener =
                std::os::unix::net::UnixListener::bind(&sock_path).expect("bind unix socket");
            assert!(super::read_bounded_file(&sock_path, super::MAX_AUTH_BYTES).is_none());
            assert!(super::opencode_key_for(&sock_path, "opencode-go").is_none());
        }

        let corrupt = scratch.as_path().join("corrupt.json");
        std::fs::write(&corrupt, [0xff, 0xfe, 0xfd, b'{', b'"']).expect("write corrupt");
        assert!(super::opencode_key_for(&corrupt, "opencode-go").is_none());
        std::fs::write(&corrupt, b"{not json").expect("write malformed");
        assert!(super::opencode_key_for(&corrupt, "opencode-go").is_none());
    }

    #[test]
    fn pi_catalog_cache_reloads_when_sources_change_or_become_corrupt() {
        let scratch = testsupport::scratch::scratch("wisp-pi-catalog-cache");
        let models = scratch.as_path().join("models.json");
        let store = scratch.as_path().join("models-store.json");
        std::fs::write(
            &models,
            r#"{"providers":{"subq":{"baseUrl":"https://api.subq.ai/v1","api":"openai-completions","models":[{"id":"first-model"}]}}}"#,
        )
        .expect("first models");
        let first =
            super::load_pi_provider_models_at("subq", Some(models.clone()), Some(store.clone()));
        assert_eq!(first.models.len(), 1);
        assert_eq!(first.models[0].id, "first-model");

        // Same source content uses the cached catalog.
        let cached =
            super::load_pi_provider_models_at("subq", Some(models.clone()), Some(store.clone()));
        assert_eq!(cached.models[0].id, "first-model");

        // A changed source invalidates the cache.
        std::fs::write(
            &models,
            r#"{"providers":{"subq":{"baseUrl":"https://api.subq.ai/v1","api":"openai-completions","models":[{"id":"second-model"}]}}}"#,
        )
        .expect("second models");
        let second =
            super::load_pi_provider_models_at("subq", Some(models.clone()), Some(store.clone()));
        assert_eq!(second.models.len(), 1);
        assert_eq!(second.models[0].id, "second-model");

        // Corrupt data yields no models, and a later valid store file is
        // picked up once its source changes.
        std::fs::write(&models, b"{not valid json").expect("corrupt models");
        let corrupt =
            super::load_pi_provider_models_at("subq", Some(models.clone()), Some(store.clone()));
        assert!(corrupt.models.is_empty());
        assert!(corrupt.compatible_base_url.is_none());

        std::fs::write(
            &store,
            r#"{"subq":{"baseUrl":"https://api.subq.ai/v1","api":"openai-completions","models":[{"id":"store-model","name":"Store Model"}]}}"#,
        )
        .expect("store models");
        let recovered = super::load_pi_provider_models_at("subq", Some(models), Some(store));
        assert_eq!(recovered.models.len(), 1);
        assert_eq!(recovered.models[0].id, "store-model");
    }
}
