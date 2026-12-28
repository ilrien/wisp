//! Executable coding-loadout preflight and activation.
//!
//! The named `coding` profile is an alias over the existing
//! `dist/loadout/default.json` bundle.  This module owns the boundary
//! between that manifest and the already-existing registry, supervisor,
//! and approval catalog.  It deliberately does not introduce a second
//! manifest or a second protocol.

use super::plugin::{load_default_loadout, resolve_loadout_binary, Loadout};
use crate::plugin_lifecycle::{self, LifecycleStage};
use config::{Config, LayerKind};
use corelib::ids::PluginId;
use install::PluginInspector;
use pluginapi::approval::{CatalogError, ToolCatalog, ToolDescriptor};
use pluginapi::registry::{Activator, Disposable, Registry};
use provider::JVal;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use supervise::{SuperviseConfig, Supervisor};

const DEFAULT_BUNDLE_MEMBERS: [&str; 6] = ["core", "fs", "bash", "git", "provider", "skills"];
const MAX_PROFILE_BYTES: u64 = 32768;
static PROFILE_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// User-facing names accepted by the loadout command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoadoutName {
    Default,
    Coding,
}

/// User-layer local-plugin policy. An empty allowlist is the normal
/// off state; project/session config cannot contribute either field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalPluginConfig {
    pub(crate) dir: PathBuf,
    pub(crate) allow: BTreeSet<String>,
}

/// One local loadout profile. A profile selects composition only; it
/// can never grant plugin trust (the user-layer `plugins.allow` set
/// and the store's `enabled` set remain the only authority).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalProfile {
    pub(crate) name: Option<String>,
    pub(crate) base: String,
    pub(crate) members: Option<Vec<String>>,
    pub(crate) plugins: Vec<String>,
}

#[derive(Debug, Clone)]
struct ActiveProfile {
    path: PathBuf,
    profile: LocalProfile,
}

fn valid_profile_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

fn valid_local_plugin_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != "."
        && name != ".."
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
        && corelib::ids::is_valid_id_syntax(name)
}

/// Path of the active local profile: `WISP_PROFILE_FILE` when set,
/// otherwise `loadout.json` beside the resolved user config file. A
/// missing file means the built-in default composition.
pub(crate) fn default_profile_path() -> PathBuf {
    if let Some(path) = std::env::var_os("WISP_PROFILE_FILE") {
        return PathBuf::from(path);
    }
    let config = config::default_config_path();
    match config.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("loadout.json"),
        _ => PathBuf::from("loadout.json"),
    }
}

pub(crate) fn parse_profile_bytes(bytes: &[u8], label: &str) -> Result<LocalProfile, String> {
    if bytes.len() as u64 > MAX_PROFILE_BYTES {
        return Err(format!(
            "profile {label}: {} bytes, limit is {MAX_PROFILE_BYTES}",
            bytes.len()
        ));
    }
    let value = provider::parse_json(bytes)
        .map_err(|error| format!("profile {label}: invalid JSON: {error}"))?;
    let JVal::Obj(pairs) = &value else {
        return Err(format!("profile {label}: expected a JSON object"));
    };
    let mut seen = BTreeSet::new();
    for (key, _) in pairs {
        if !matches!(key.as_str(), "profile" | "base" | "members" | "plugins") {
            return Err(format!("profile {label}: unknown field {key:?}"));
        }
        if !seen.insert(key.as_str()) {
            return Err(format!("profile {label}: duplicate field {key:?}"));
        }
    }
    let name = match value.get("profile") {
        None | Some(JVal::Null) => None,
        Some(raw) => {
            let name = raw
                .as_str()
                .ok_or_else(|| format!("profile {label}: `profile` must be a string"))?;
            if !valid_profile_name(name) {
                return Err(format!(
                    "profile {label}: invalid profile name {name:?} (lowercase ASCII, digits, '-' or '_'; 1-64 bytes)"
                ));
            }
            Some(name.to_string())
        }
    };
    let base = match value.get("base") {
        None | Some(JVal::Null) => "default".to_string(),
        Some(raw) => match raw.as_str() {
            Some("default") | Some("coding") => "default".to_string(),
            Some(other) => {
                return Err(format!(
                    "profile {label}: unsupported base bundle {other:?} (available: default)"
                ));
            }
            None => return Err(format!("profile {label}: `base` must be a string")),
        },
    };
    let members = match value.get("members") {
        None | Some(JVal::Null) => None,
        Some(raw) => {
            let JVal::Arr(items) = raw else {
                return Err(format!("profile {label}: `members` must be an array"));
            };
            let mut selected = BTreeSet::new();
            for item in items {
                let member = item
                    .as_str()
                    .ok_or_else(|| format!("profile {label}: `members` entries must be strings"))?;
                if !DEFAULT_BUNDLE_MEMBERS.contains(&member) {
                    return Err(format!(
                        "profile {label}: unknown bundled member {member:?} (available: {})",
                        DEFAULT_BUNDLE_MEMBERS.join(", ")
                    ));
                }
                if !selected.insert(member.to_string()) {
                    return Err(format!("profile {label}: duplicate member {member:?}"));
                }
            }
            let canonical = DEFAULT_BUNDLE_MEMBERS
                .iter()
                .filter(|member| selected.contains(**member))
                .map(|member| (*member).to_string())
                .collect();
            Some(canonical)
        }
    };
    let mut plugins = Vec::new();
    let mut seen_plugins = BTreeSet::new();
    if let Some(raw) = value.get("plugins") {
        if !matches!(raw, JVal::Null) {
            let JVal::Arr(items) = raw else {
                return Err(format!("profile {label}: `plugins` must be an array"));
            };
            for item in items {
                let plugin = item
                    .as_str()
                    .ok_or_else(|| format!("profile {label}: `plugins` entries must be strings"))?;
                if !valid_local_plugin_name(plugin) {
                    return Err(format!("profile {label}: invalid plugin name {plugin:?}"));
                }
                if !seen_plugins.insert(plugin.to_string()) {
                    return Err(format!("profile {label}: duplicate plugin {plugin:?}"));
                }
                plugins.push(plugin.to_string());
            }
        }
    }
    plugins.sort();
    Ok(LocalProfile {
        name,
        base,
        members,
        plugins,
    })
}

fn read_profile_bytes(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("local profile {}: {error}", path.display())),
    };
    if !metadata.is_file() {
        return Err(format!(
            "local profile {}: not a regular file",
            path.display()
        ));
    }
    if metadata.len() > MAX_PROFILE_BYTES {
        return Err(format!(
            "local profile {}: {} bytes, limit is {MAX_PROFILE_BYTES}",
            path.display(),
            metadata.len()
        ));
    }
    let bytes = std::fs::read(path)
        .map_err(|error| format!("local profile {}: {error}", path.display()))?;
    if bytes.len() as u64 > MAX_PROFILE_BYTES {
        return Err(format!(
            "local profile {}: {} bytes, limit is {MAX_PROFILE_BYTES}",
            path.display(),
            bytes.len()
        ));
    }
    Ok(Some(bytes))
}

fn load_active_profile() -> Result<Option<ActiveProfile>, String> {
    let path = default_profile_path();
    let Some(bytes) = read_profile_bytes(&path)? else {
        return Ok(None);
    };
    let profile = parse_profile_bytes(&bytes, &path.display().to_string())?;
    Ok(Some(ActiveProfile { path, profile }))
}

fn load_candidate_profile(path: &Path) -> Result<(Vec<u8>, LocalProfile), String> {
    let bytes = read_profile_bytes(path)?
        .ok_or_else(|| format!("local profile {}: not found", path.display()))?;
    let profile = parse_profile_bytes(&bytes, &path.display().to_string())?;
    Ok((bytes, profile))
}

fn sync_parent(parent: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(parent)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = parent;
        Ok(())
    }
}

fn write_profile_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    std::fs::create_dir_all(&parent).map_err(|error| {
        format!(
            "local profile {}: cannot create directory {}: {error}",
            path.display(),
            parent.display()
        )
    })?;
    let base = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("loadout.json");
    for _ in 0..100 {
        let sequence = PROFILE_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{base}.tmp.{}.{sequence}", std::process::id()));
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = match options.open(&tmp) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!(
                    "local profile {}: cannot create temp file: {error}",
                    path.display()
                ));
            }
        };
        let result = (|| -> std::io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, path)?;
            sync_parent(&parent)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        return result.map_err(|error| format!("local profile {}: {error}", path.display()));
    }
    Err(format!(
        "local profile {}: temp file contention",
        path.display()
    ))
}

impl LoadoutName {
    pub(crate) fn parse(value: &str) -> Result<Self, String> {
        match value {
            "default" => Ok(Self::Default),
            "coding" => Ok(Self::Coding),
            other => Err(format!(
                "unknown loadout {other:?} (available: coding, default)"
            )),
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Coding => "coding",
        }
    }
}

/// Immutable status exposed to the session and `/status` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadoutStatus {
    pub(crate) name: String,
    pub(crate) abi: String,
    pub(crate) members: Vec<String>,
    pub(crate) tools: Vec<String>,
    pub(crate) active: bool,
    pub(crate) detail: String,
    pub(crate) explanations: Vec<String>,
    pub(crate) profile_label: String,
    pub(crate) profile_source: String,
    pub(crate) profile_active: bool,
    pub(crate) excluded: Vec<String>,
}

impl LoadoutStatus {
    /// The active composition's name: the local profile's label when one is
    /// active, otherwise the selected bundled name. The status strip,
    /// `/loadout`, `/doctor`, `/session`, and the capability state all read
    /// this so every surface names the same composition.
    pub(crate) fn effective_profile_label(&self) -> &str {
        if self.profile_active {
            &self.profile_label
        } else {
            &self.name
        }
    }
}

/// One preflighted subprocess member.
#[derive(Debug, Clone)]
struct PlannedMember {
    member_name: String,
    origin: MemberOrigin,
    id: PluginId,
    binary: PathBuf,
    args: Vec<String>,
    manifest: pluginapi::registry::PluginManifest,
    descriptors: Vec<ToolDescriptor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemberOrigin {
    Bundled,
    Local,
}

/// A member whose shape and placeholders have been checked but whose
/// executable has not been resolved yet. Keeping this separate makes
/// malformed manifests fail before any sibling-binary lookup.
#[derive(Debug, Clone)]
struct PendingMember {
    name: String,
    binary: String,
    args: Vec<String>,
    manifest: pluginapi::registry::PluginManifest,
    descriptors: Vec<ToolDescriptor>,
}

/// One member as exposed by the effective loadout report.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MemberExplanation {
    name: String,
    crate_name: String,
    version: String,
    kind: &'static str,
    binary: Option<PathBuf>,
    args: Vec<String>,
    calls: Vec<String>,
    source: String,
    trust: String,
    capabilities: String,
    compatibility: String,
    active: bool,
}

impl MemberExplanation {
    fn detail_line(&self) -> String {
        format!(
            "member {}: source={}; trust={}; capabilities={}; compatibility={}",
            self.name, self.source, self.trust, self.capabilities, self.compatibility
        )
    }
}

/// Fully resolved local composition. `conflicts` and `problems` are
/// deterministic sorted vectors; activation refuses before the first
/// spawn when either is non-empty.
#[derive(Debug, Clone, Default)]
struct Composition {
    profile_label: String,
    profile_source: String,
    profile_active: bool,
    selected_base: Vec<String>,
    selected_local: Vec<String>,
    members: Vec<MemberExplanation>,
    excluded: Vec<String>,
    conflicts: Vec<String>,
    problems: Vec<String>,
    planned: Vec<PlannedMember>,
}

impl Composition {
    fn valid(&self) -> bool {
        self.conflicts.is_empty() && self.problems.is_empty()
    }

    fn explanation_lines(&self) -> Vec<String> {
        self.members
            .iter()
            .map(MemberExplanation::detail_line)
            .collect()
    }

    fn active_member_names(&self) -> Vec<String> {
        self.members
            .iter()
            .filter(|member| member.active)
            .map(|member| member.name.clone())
            .collect()
    }

    fn tool_names(&self) -> Vec<String> {
        let mut names = BTreeSet::new();
        for member in &self.planned {
            for descriptor in &member.descriptors {
                names.insert(descriptor.name.clone());
            }
        }
        names.into_iter().collect()
    }

    fn refusals(&self) -> Vec<String> {
        let mut out = self.conflicts.clone();
        out.extend(self.problems.iter().cloned());
        out
    }
}

enum BundleShape {
    Library {
        name: String,
        crate_name: String,
        version: String,
    },
    Subprocess {
        pending: PendingMember,
        crate_name: String,
        version: String,
    },
}

impl BundleShape {
    fn name(&self) -> &str {
        match self {
            Self::Library { name, .. } => name,
            Self::Subprocess { pending, .. } => &pending.name,
        }
    }
}

/// A fully activated, session-owned loadout.
///
/// The registry and supervisor are kept together deliberately: dropping
/// this value unregisters the members and then shuts down every child.
#[derive(Debug)]
pub(crate) struct ActiveLoadout {
    registry: Registry,
    plugin_ids: Vec<PluginId>,
    supervisor: Arc<Mutex<Supervisor>>,
    catalog: ToolCatalog,
    status: LoadoutStatus,
}

/// The provider half of a loadout: the plugins that contribute a
/// provider, and the supervisor that calls them.
///
/// The loadout owns the children and shuts them down; the session
/// drives a contributed provider. One handle, two holders — the same
/// bargain the shared MCP and share maps keep, and the reason a
/// contributed provider is not a second owner of the loadout.
#[derive(Clone, Debug, Default)]
pub(crate) struct SharedProviders {
    /// The plugin that contributes each provider name.
    owners: BTreeMap<String, PluginId>,
    /// The static model catalog each contributed provider declared,
    /// in manifest order. Empty when the provider declared none —
    /// the model id then stays operator-typed.
    models: BTreeMap<String, Vec<String>>,
    /// The supervisor every plugin in the loadout runs under.
    supervisor: Option<Arc<Mutex<Supervisor>>>,
}

impl SharedProviders {
    /// Builds the handle from a loadout's own facts.
    pub(crate) fn new(
        owners: BTreeMap<String, PluginId>,
        models: BTreeMap<String, Vec<String>>,
        supervisor: Arc<Mutex<Supervisor>>,
    ) -> Self {
        SharedProviders {
            owners,
            models,
            supervisor: Some(supervisor),
        }
    }

    /// The plugin that contributes a provider name.
    ///
    /// The plugin declares the name; the operator types it, and the
    /// typed form is normalized (`lm-studio` → `lm_studio`). Both
    /// spellings must reach the same provider, so the comparison is
    /// made on the normalized forms.
    pub(crate) fn owner(&self, name: &str) -> Option<&PluginId> {
        if let Some(plugin) = self.owners.get(name) {
            return Some(plugin);
        }
        let wanted = config::credentials::normalize_provider(name);
        self.owners
            .iter()
            .find(|(declared, _)| {
                config::credentials::normalize_provider(declared).as_deref() == wanted.as_deref()
            })
            .map(|(_, plugin)| plugin)
    }

    /// The supervisor that calls the plugin.
    pub(crate) fn supervisor(&self) -> Option<Arc<Mutex<Supervisor>>> {
        self.supervisor.clone()
    }

    /// The static model catalog the provider declared, in manifest
    /// order. Empty when the provider declared none or is unknown —
    /// both mean the model id stays operator-typed. Names normalize
    /// the way [`Self::owner`] resolves them, so both spellings of a
    /// dashed provider reach the same catalog.
    pub(crate) fn models(&self, name: &str) -> Vec<String> {
        if let Some(models) = self.models.get(name) {
            return models.clone();
        }
        let wanted = config::credentials::normalize_provider(name);
        self.models
            .iter()
            .find(|(declared, _)| {
                config::credentials::normalize_provider(declared).as_deref() == wanted.as_deref()
            })
            .map(|(_, models)| models.clone())
            .unwrap_or_default()
    }

    /// Every contributed provider name with its declared catalog, in
    /// index order. The picker offers these rows beside the endpoint
    /// catalogs, with the owner as provenance.
    pub(crate) fn contributed(&self) -> Vec<(String, String, Vec<String>)> {
        self.owners
            .iter()
            .map(|(name, plugin)| {
                (
                    name.clone(),
                    plugin.to_string(),
                    self.models.get(name).cloned().unwrap_or_default(),
                )
            })
            .collect()
    }
}

impl ActiveLoadout {
    pub(crate) fn status(&self) -> &LoadoutStatus {
        &self.status
    }

    pub(crate) fn catalog(&self) -> &ToolCatalog {
        &self.catalog
    }

    /// The committed registry: hook chains resolve subscription
    /// names through it, so a configured hook answers only when a
    /// loadout member actually contributes it.
    pub(crate) fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The supervisor the loadout's children run under: hook chains
    /// call through it, sharing the lock with tool dispatch, so a
    /// hook call and a tool call never interleave mid-frame.
    pub(crate) fn supervisor_handle(&self) -> Arc<Mutex<Supervisor>> {
        Arc::clone(&self.supervisor)
    }

    /// The provider half of this loadout.
    ///
    /// A contributed provider is a plugin that answers in its own
    /// shape: the registry says which plugin owns the name, and that
    /// plugin is the provider.
    pub(crate) fn shared_providers(&self) -> SharedProviders {
        let owners = self
            .registry
            .provider_names()
            .filter_map(|name| {
                self.registry
                    .provider_owner(name)
                    .map(|plugin| (name.clone(), plugin.clone()))
            })
            .collect();
        // Snapshotted here because the registry moves into the
        // executor with the loadout: the session keeps this handle,
        // not the registry.
        let models = self
            .registry
            .provider_names()
            .map(|name| (name.clone(), self.registry.provider_models(name)))
            .collect();
        SharedProviders::new(owners, models, Arc::clone(&self.supervisor))
    }

    pub(crate) fn call(
        &self,
        plugin: &PluginId,
        method: &str,
        params: &[u8],
        live: &mut dyn FnMut() -> bool,
    ) -> Result<Result<Vec<u8>, supervise::CallFailure>, supervise::SuperviseError> {
        let mut supervisor = self
            .supervisor
            .lock()
            .expect("coding loadout supervisor lock is not poisoned");
        // The wait yields: the hook repaints the surface and reads the
        // keyboard while the child is quiet, and a true answer stops
        // the call before it ends.
        let mut control = YieldControl { live };
        supervisor.call_with_control(
            plugin,
            method,
            params,
            std::time::Duration::from_secs(30),
            &mut control,
        )
    }
}

/// The surface's side of a supervised call's wait.
///
/// The supervisor asks on every poll; the answer is the surface's:
/// true means the operator wants the call stopped.
struct YieldControl<'a> {
    live: &'a mut dyn FnMut() -> bool,
}

impl supervise::CallControl for YieldControl<'_> {
    fn on_yield(&mut self) -> bool {
        (self.live)()
    }
}

impl Drop for ActiveLoadout {
    fn drop(&mut self) {
        // Remove registry contributions first, so no callable name can
        // outlive its child.  Disposal errors are intentionally not
        // surfaced from Drop; the child shutdown below is the final
        // lifetime bound.
        for id in self.plugin_ids.iter().rev() {
            let _ = self.registry.unregister(id);
        }
        if let Ok(mut supervisor) = self.supervisor.lock() {
            supervisor.shutdown_all();
        }
    }
}

#[derive(Debug)]
struct SupervisedResource {
    supervisor: Arc<Mutex<Supervisor>>,
    plugin: PluginId,
}

impl Disposable for SupervisedResource {
    fn describe(&self) -> String {
        format!("supervised plugin {}", self.plugin)
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        let mut supervisor = self
            .supervisor
            .lock()
            .map_err(|_| "coding loadout supervisor lock poisoned".to_string())?;
        supervisor.shutdown_plugin(&self.plugin);
        Ok(())
    }
}

#[derive(Debug)]
struct NoopResource {
    description: &'static str,
}

impl Disposable for NoopResource {
    fn describe(&self) -> String {
        self.description.to_string()
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

pub(crate) fn production_supervise_config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: std::time::Duration::from_secs(5),
        shutdown_grace: std::time::Duration::from_secs(1),
        stderr_cap_bytes: 64 * 1024,
        // Startup is transactional.  Retrying a bad binary here would
        // make a precise preflight/activation error arrive late.
        max_restarts: 0,
        restart_base: std::time::Duration::from_millis(10),
        restart_max: std::time::Duration::from_millis(50),
    }
}

/// Load the user and project layers: local plugin paths and
/// allow names are an operator trust decision (user layer), and
/// the project layer may suggest plugins but those suggestions
/// never execute unless the user layer also allowlists them
/// (`docs/design/config-secrets-v0.md`, "No automatic execution
/// of repo-suggested plugins"). A missing project file is an
/// empty layer (the same fail-closed default as a missing user
/// file), so callers treat a missing project file as "no project
/// config" without erroring. Provider resolution and credentials
/// are intentionally not part of this inert read.
pub(crate) fn load_local_plugin_config(
    config_path: &Path,
) -> Result<Option<LocalPluginConfig>, String> {
    let mut config = Config::default();
    config
        .load(config_path, LayerKind::User)
        .map_err(|error| format!("user plugin config failed: {error}"))?;
    config
        .load(&config::default_project_config_path(), LayerKind::Project)
        .map_err(|error| format!("project plugin config failed: {error}"))?;
    let settings = config
        .user_plugin_settings()
        .map_err(|error| format!("user plugin config failed: {error}"))?;
    Ok(settings.dir.map(|dir| LocalPluginConfig {
        dir,
        allow: settings.allow.into_iter().collect(),
    }))
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub(crate) fn resolve_git_binary() -> Result<PathBuf, String> {
    if let Some(value) = std::env::var_os("WISP_GIT_BINARY") {
        let path = PathBuf::from(value);
        if !path.is_absolute() {
            return Err(format!(
                "coding loadout git binary {:?} must be absolute",
                path.display()
            ));
        }
        if !is_executable(&path) {
            return Err(format!(
                "coding loadout git binary {} is missing or not executable",
                path.display()
            ));
        }
        return Ok(path);
    }
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("git");
        if is_executable(&candidate) {
            return Ok(candidate);
        }
    }
    Err("coding loadout requires an executable git binary on PATH (or WISP_GIT_BINARY)".to_string())
}

pub(crate) fn resolve_member_binary(name: &str, binary: &str) -> Result<PathBuf, String> {
    if binary.is_empty()
        || binary.contains('/')
        || binary.contains('\\')
        || binary == ".."
        || binary == "."
    {
        return Err(format!(
            "coding loadout member {name:?} binary {binary:?} must be a plain file name"
        ));
    }
    let path = resolve_loadout_binary(binary).ok_or_else(|| {
        format!(
            "coding loadout member {name:?} binary {binary:?} is missing beside the wisp executable"
        )
    })?;
    if !path.is_absolute() {
        return Err(format!(
            "coding loadout member {name:?} binary {} is not absolute",
            path.display()
        ));
    }
    if !is_executable(&path) {
        return Err(format!(
            "coding loadout member {name:?} binary {} is not executable",
            path.display()
        ));
    }
    Ok(path)
}

struct ExpectedSubprocess {
    crate_name: &'static str,
    binary: &'static str,
    args: &'static [&'static str],
    descriptors: Vec<ToolDescriptor>,
    manifest: pluginapi::registry::PluginManifest,
}

fn expected_subprocess(name: &str) -> Option<ExpectedSubprocess> {
    match name {
        "fs" => Some(ExpectedSubprocess {
            crate_name: "fs",
            binary: "wisp-fs",
            args: &["<root>"],
            descriptors: fs::descriptors(),
            manifest: fs::manifest(),
        }),
        "bash" => Some(ExpectedSubprocess {
            crate_name: "bash",
            binary: "wisp-bash",
            args: &[],
            descriptors: bash::descriptors(),
            manifest: bash::manifest(),
        }),
        "git" => Some(ExpectedSubprocess {
            crate_name: "git",
            binary: "wisp-git",
            args: &["<git-binary>"],
            descriptors: git::descriptors(),
            manifest: git::manifest(),
        }),
        _ => None,
    }
}

fn expected_library_crate(name: &str) -> Option<&'static str> {
    match name {
        "core" => Some("corelib"),
        "provider" => Some("provider"),
        "skills" => Some("skills"),
        _ => None,
    }
}

fn check_bundle_header(loadout: &Loadout) -> Result<(), String> {
    if loadout.bundle != "default" {
        return Err(format!(
            "coding loadout requires bundle `default`, found {:?}",
            loadout.bundle
        ));
    }
    if loadout.abi != "v0" {
        return Err(format!(
            "coding loadout requires ABI v0, found {:?}",
            loadout.abi
        ));
    }
    Ok(())
}

fn validate_root(root: &Path) -> Result<PathBuf, String> {
    if !root.is_absolute() {
        return Err(format!(
            "coding loadout root {} must be an absolute directory",
            root.display()
        ));
    }
    let root = std::fs::canonicalize(root).map_err(|error| {
        format!(
            "coding loadout root {} cannot be resolved: {error}",
            root.display()
        )
    })?;
    if !root.is_dir() {
        return Err(format!(
            "coding loadout root {} must be an absolute directory",
            root.display()
        ));
    }
    Ok(root)
}

fn validate_bundle_members(loadout: &Loadout) -> Result<Vec<BundleShape>, String> {
    let expected = DEFAULT_BUNDLE_MEMBERS;
    if loadout.members.len() != expected.len() {
        return Err(format!(
            "coding loadout must contain exactly {} members, found {}",
            expected.len(),
            loadout.members.len()
        ));
    }
    let mut shapes = Vec::with_capacity(loadout.members.len());
    let mut seen = BTreeSet::new();
    for member in &loadout.members {
        if !expected.contains(&member.name.as_str()) {
            return Err(format!(
                "coding loadout names unknown member {:?}",
                member.name
            ));
        }
        if !seen.insert(member.name.as_str()) {
            return Err(format!(
                "coding loadout member {:?} is duplicated",
                member.name
            ));
        }
        if member.version != env!("CARGO_PKG_VERSION") {
            return Err(format!(
                "coding loadout member {:?} pins version {}, workspace is {}",
                member.name,
                member.version,
                env!("CARGO_PKG_VERSION")
            ));
        }
        match member.kind.as_str() {
            "library" => {
                let expected_crate = expected_library_crate(&member.name).ok_or_else(|| {
                    format!(
                        "coding loadout library member {:?} has no linked crate",
                        member.name
                    )
                })?;
                if member.crate_name != expected_crate {
                    return Err(format!(
                        "coding loadout member {:?} names crate {:?}, expected {:?}",
                        member.name, member.crate_name, expected_crate
                    ));
                }
                if !member.args.is_empty() || !member.methods.is_empty() || member.binary.is_some()
                {
                    return Err(format!(
                        "coding loadout library member {:?} must not name args, a binary, or ABI methods",
                        member.name
                    ));
                }
                shapes.push(BundleShape::Library {
                    name: member.name.clone(),
                    crate_name: member.crate_name.clone(),
                    version: member.version.clone(),
                });
            }
            "subprocess" => {
                let expected = expected_subprocess(&member.name).ok_or_else(|| {
                    format!(
                        "coding loadout member {:?} has no linked implementation",
                        member.name
                    )
                })?;
                let expected_crate = expected.crate_name;
                if member.crate_name != expected_crate {
                    return Err(format!(
                        "coding loadout member {:?} names crate {:?}, expected {:?}",
                        member.name, member.crate_name, expected_crate
                    ));
                }
                let manifest_names: Vec<String> = expected
                    .manifest
                    .contributions
                    .iter()
                    .map(|contribution| contribution.name.clone())
                    .collect();
                if member.methods != manifest_names {
                    return Err(format!(
                        "coding loadout member {:?} methods do not match its ABI manifest",
                        member.name
                    ));
                }
                let binary = member.binary.clone().ok_or_else(|| {
                    format!(
                        "coding loadout member {:?} is subprocess but names no binary",
                        member.name
                    )
                })?;
                if binary != expected.binary {
                    return Err(format!(
                        "coding loadout member {:?} names binary {:?}, expected {:?}",
                        member.name, binary, expected.binary
                    ));
                }
                if binary.is_empty()
                    || binary.contains('/')
                    || binary.contains('\\')
                    || binary == ".."
                    || binary == "."
                {
                    return Err(format!(
                        "coding loadout member {:?} binary {binary:?} must be a plain file name",
                        member.name
                    ));
                }
                for arg in &member.args {
                    match arg.as_str() {
                        "<root>" => {}
                        "<git-binary>" if member.name == "git" => {}
                        value if value.starts_with('<') && value.ends_with('>') => {
                            return Err(format!(
                                "coding loadout member {:?} names unknown placeholder {value:?}",
                                member.name
                            ));
                        }
                        _ => {}
                    }
                }
                if member
                    .args
                    .iter()
                    .map(String::as_str)
                    .ne(expected.args.iter().copied())
                {
                    return Err(format!(
                        "coding loadout member {:?} args do not match its ABI manifest",
                        member.name
                    ));
                }
                shapes.push(BundleShape::Subprocess {
                    pending: PendingMember {
                        name: member.name.clone(),
                        binary,
                        args: member.args.clone(),
                        manifest: expected.manifest,
                        descriptors: expected.descriptors,
                    },
                    crate_name: member.crate_name.clone(),
                    version: member.version.clone(),
                });
            }
            other => {
                return Err(format!(
                    "coding loadout member {:?} has unknown kind {other:?}",
                    member.name
                ));
            }
        }
    }
    let missing: Vec<&str> = expected
        .iter()
        .copied()
        .filter(|name| !seen.contains(name))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "coding loadout is missing member(s): {}",
            missing.join(", ")
        ));
    }
    Ok(shapes)
}

#[cfg(test)]
fn preflight(root: &Path, loadout: &Loadout) -> Result<(Vec<PlannedMember>, Vec<String>), String> {
    check_bundle_header(loadout)?;
    let root = validate_root(root)?;
    let shapes = validate_bundle_members(loadout)?;
    let mut names = Vec::new();
    let mut pending = Vec::new();
    for shape in shapes {
        match shape {
            BundleShape::Library { name, .. } => names.push(name),
            BundleShape::Subprocess {
                pending: member, ..
            } => {
                names.push(member.name.clone());
                pending.push(member);
            }
        }
    }
    let needs_git = pending
        .iter()
        .any(|member| member.args.iter().any(|arg| arg == "<git-binary>"));
    let git = needs_git.then(resolve_git_binary).transpose()?;
    let mut planned = Vec::with_capacity(pending.len());
    for member in pending {
        let args = member
            .args
            .iter()
            .map(|arg| match arg.as_str() {
                "<root>" => Ok(root.display().to_string()),
                "<git-binary>" if member.name == "git" => git
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .ok_or_else(|| {
                        "coding loadout git placeholder has no resolved binary".to_string()
                    }),
                value => Ok(value.to_string()),
            })
            .collect::<Result<Vec<_>, String>>()?;
        let binary = resolve_member_binary(&member.name, &member.binary)?;
        let id = member.manifest.id.clone();
        planned.push(PlannedMember {
            member_name: member.name.clone(),
            origin: MemberOrigin::Bundled,
            id,
            binary,
            args,
            manifest: member.manifest,
            descriptors: member.descriptors,
        });
    }
    Ok((planned, names))
}

fn contribution_kind_label(kind: pluginapi::registry::ContributionKind) -> &'static str {
    match kind {
        pluginapi::registry::ContributionKind::Tool => "tool",
        pluginapi::registry::ContributionKind::Provider => "provider",
        pluginapi::registry::ContributionKind::Hook(_) => "hook",
    }
}

fn contribution_rank(kind: pluginapi::registry::ContributionKind) -> u8 {
    match kind {
        pluginapi::registry::ContributionKind::Tool => 0,
        pluginapi::registry::ContributionKind::Provider => 1,
        pluginapi::registry::ContributionKind::Hook(_) => 2,
    }
}

fn capability_summary(
    contributions: &[pluginapi::registry::Contribution],
) -> (String, Vec<String>) {
    let mut tools = Vec::new();
    let mut providers = Vec::new();
    let mut hooks = Vec::new();
    for contribution in contributions {
        match contribution.kind {
            pluginapi::registry::ContributionKind::Tool => tools.push(contribution.name.clone()),
            pluginapi::registry::ContributionKind::Provider => {
                if contribution.models.is_empty() {
                    providers.push(contribution.name.clone());
                } else {
                    providers.push(format!(
                        "{} [{}]",
                        contribution.name,
                        contribution.models.join(", ")
                    ));
                }
            }
            pluginapi::registry::ContributionKind::Hook(_) => hooks.push(contribution.name.clone()),
        }
    }
    let mut parts = Vec::new();
    if !tools.is_empty() {
        parts.push(format!("tools {}", tools.join(", ")));
    }
    if !providers.is_empty() {
        parts.push(format!("providers {}", providers.join(", ")));
    }
    if !hooks.is_empty() {
        parts.push(format!("hooks {}", hooks.join(", ")));
    }
    let summary = if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join("; ")
    };
    (summary, tools)
}

fn member_label(member: &PlannedMember) -> String {
    match member.origin {
        MemberOrigin::Bundled => format!("{} ({})", member.member_name, member.id),
        MemberOrigin::Local => format!("{} (local plugin)", member.member_name),
    }
}

fn detect_conflicts(members: &[PlannedMember]) -> Vec<String> {
    let mut entries: BTreeMap<(u8, String), String> = BTreeMap::new();
    let mut ids: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut contributions: BTreeMap<(String, String), BTreeMap<String, usize>> = BTreeMap::new();
    let mut descriptors: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for member in members {
        let label = member_label(member);
        ids.entry(member.id.to_string())
            .or_default()
            .insert(label.clone());
        let mut tool_names = BTreeSet::new();
        for contribution in &member.manifest.contributions {
            let kind = contribution_kind_label(contribution.kind).to_string();
            contributions
                .entry((kind, contribution.name.clone()))
                .or_default()
                .entry(label.clone())
                .and_modify(|count| *count += 1)
                .or_insert(1);
            if contribution.kind == pluginapi::registry::ContributionKind::Tool {
                tool_names.insert(contribution.name.clone());
            }
        }
        for descriptor in &member.descriptors {
            descriptors
                .entry(descriptor.name.clone())
                .or_default()
                .entry(label.clone())
                .and_modify(|count| *count += 1)
                .or_insert(1);
            if !tool_names.contains(&descriptor.name) {
                entries.insert(
                    (3, format!("{}:{}", descriptor.name, label)),
                    format!(
                        "conflict: tool descriptor {:?} from {label} has no tool contribution",
                        descriptor.name
                    ),
                );
            }
        }
        for tool in &tool_names {
            if !member
                .descriptors
                .iter()
                .any(|descriptor| descriptor.name == *tool)
            {
                entries.insert(
                    (3, format!("{tool}:{label}")),
                    format!("conflict: tool {tool:?} from {label} has no descriptor"),
                );
            }
        }
    }
    for (id, owners) in ids {
        if owners.len() > 1 {
            entries.insert(
                (0, id.clone()),
                format!(
                    "conflict: plugin id {id:?} is claimed by {}",
                    owners.into_iter().collect::<Vec<_>>().join(", ")
                ),
            );
        }
    }
    for ((kind, name), owners) in contributions {
        let total: usize = owners.values().sum();
        if total > 1 {
            let owner_list = owners.keys().cloned().collect::<Vec<_>>().join(", ");
            let text = if owners.len() > 1 {
                format!("conflict: {kind} contribution {name:?} is claimed by {owner_list}")
            } else {
                format!("conflict: {kind} contribution {name:?} is repeated by {owner_list}")
            };
            entries.insert((1, format!("{kind}:{name}")), text);
        }
    }
    for (name, owners) in descriptors {
        let total: usize = owners.values().sum();
        if total > 1 {
            let owner_list = owners.keys().cloned().collect::<Vec<_>>().join(", ");
            let text = if owners.len() > 1 {
                format!("conflict: tool descriptor {name:?} is described by {owner_list}")
            } else {
                format!("conflict: tool descriptor {name:?} is described twice by {owner_list}")
            };
            entries.insert((2, name), text);
        }
    }
    entries.into_values().collect()
}

fn refused_local_member(
    name: &str,
    source: String,
    version: String,
    trust: String,
    capabilities: String,
    compatibility: String,
) -> MemberExplanation {
    MemberExplanation {
        name: name.to_string(),
        crate_name: "local".to_string(),
        version,
        kind: "local",
        binary: None,
        args: Vec::new(),
        calls: Vec::new(),
        source,
        trust,
        capabilities,
        compatibility,
        active: false,
    }
}

fn profile_label(path: Option<&Path>, profile: Option<&LocalProfile>) -> String {
    match profile {
        Some(profile) => profile.name.clone().unwrap_or_else(|| {
            path.and_then(|path| path.file_stem())
                .and_then(|stem| stem.to_str())
                .filter(|stem| !stem.is_empty())
                .unwrap_or("local")
                .to_string()
        }),
        None => "default".to_string(),
    }
}

/// What a linked library member contributes to the session. Linked crates
/// are compiled into `wisp` rather than spawned, so their capability line
/// names the role instead of ABI tools.
fn library_capabilities(crate_name: &str) -> String {
    let role = match crate_name {
        "corelib" => "journal, turn loop, context budget, and approval primitives",
        "provider" => "provider adapters, model catalog, and wire shapes",
        "skills" => "local SKILL.md catalog and script runner (`wisp skills`)",
        _ => return format!("linked library crate {crate_name}"),
    };
    format!("linked library crate {crate_name} ({role})")
}

fn resolve_composition(
    root: &Path,
    loadout: &Loadout,
    local: Option<&LocalPluginConfig>,
    active_profile: Option<&ActiveProfile>,
) -> Result<Composition, String> {
    check_bundle_header(loadout)?;
    let root = validate_root(root)?;
    let shapes = validate_bundle_members(loadout)?;
    let profile = active_profile.map(|active| &active.profile);
    let mut problems: BTreeSet<String> = BTreeSet::new();
    let mut members = Vec::new();
    let mut excluded = Vec::new();
    let mut planned = Vec::new();
    if let Some(profile) = profile {
        if profile.base != "default" {
            problems.insert(format!(
                "local profile requires base bundle `default`, found {:?}",
                profile.base
            ));
        }
    }
    let all_names: Vec<String> = shapes
        .iter()
        .map(|shape| shape.name().to_string())
        .collect();
    let selected_base: Vec<String> = match profile.and_then(|profile| profile.members.as_ref()) {
        Some(list) => {
            let mut set = BTreeSet::new();
            for name in list {
                if !all_names.iter().any(|known| known == name) {
                    problems.insert(format!(
                        "local profile names unknown bundled member {name:?}"
                    ));
                } else if !set.insert(name.clone()) {
                    problems.insert(format!("local profile repeats bundled member {name:?}"));
                }
            }
            all_names
                .iter()
                .filter(|name| set.contains(*name))
                .cloned()
                .collect()
        }
        None => all_names.clone(),
    };
    let git_needed = shapes.iter().any(|shape| {
        selected_base.iter().any(|name| name == shape.name())
            && matches!(
                shape,
                BundleShape::Subprocess { pending, .. }
                    if pending.args.iter().any(|arg| arg == "<git-binary>")
            )
    });
    let git = git_needed.then(resolve_git_binary);
    let workspace_version = env!("CARGO_PKG_VERSION");
    for shape in &shapes {
        let name = shape.name().to_string();
        let selected = selected_base.iter().any(|selected| selected == &name);
        if !selected {
            if profile.is_some() {
                excluded.push(format!(
                    "{name}: bundled member not selected by local profile"
                ));
            }
            continue;
        }
        match shape {
            BundleShape::Library {
                crate_name,
                version,
                ..
            } => {
                members.push(MemberExplanation {
                    name: name.clone(),
                    crate_name: crate_name.clone(),
                    version: version.clone(),
                    kind: "library",
                    binary: None,
                    args: Vec::new(),
                    calls: Vec::new(),
                    source: "embedded dist/loadout/default.json (bundle default)".to_string(),
                    trust: format!(
                        "linked first-party crate {crate_name} (built into wisp; not replaceable through the protocol)"
                    ),
                    capabilities: library_capabilities(crate_name),
                    compatibility: format!(
                        "ABI v0; version pin {version} matches workspace {workspace_version}"
                    ),
                    active: true,
                });
            }
            BundleShape::Subprocess {
                pending,
                crate_name,
                version,
            } => {
                let (capabilities, calls) = capability_summary(&pending.manifest.contributions);
                let mut invalid: Option<String> = None;
                let mut resolved_args = Vec::new();
                for arg in &pending.args {
                    match arg.as_str() {
                        "<root>" => resolved_args.push(root.display().to_string()),
                        "<git-binary>" if pending.name == "git" => match &git {
                            Some(Ok(path)) => resolved_args.push(path.display().to_string()),
                            Some(Err(error)) => {
                                problems.insert(error.clone());
                                invalid = Some(error.clone());
                            }
                            None => {
                                let error = "coding loadout git placeholder has no resolved binary"
                                    .to_string();
                                problems.insert(error.clone());
                                invalid = Some(error);
                            }
                        },
                        value => resolved_args.push(value.to_string()),
                    }
                }
                let mut resolved_binary = None;
                if invalid.is_none() {
                    match resolve_member_binary(&pending.name, &pending.binary) {
                        Ok(path) => resolved_binary = Some(path),
                        Err(error) => {
                            problems.insert(error.clone());
                            invalid = Some(error);
                        }
                    }
                }
                let active = invalid.is_none();
                let compatibility = match &invalid {
                    Some(reason) => format!("invalid: {reason}"),
                    None => format!(
                        "ABI v0; version pin {version} matches workspace {workspace_version}; binary executable"
                    ),
                };
                let trust = if active {
                    "bundled first-party sibling (not user-allowlisted); runs with ambient user authority".to_string()
                } else {
                    "bundled first-party sibling; missing or unusable binary refused before spawn; runs with ambient user authority".to_string()
                };
                members.push(MemberExplanation {
                    name: pending.name.clone(),
                    crate_name: crate_name.clone(),
                    version: version.clone(),
                    kind: "subprocess",
                    binary: resolved_binary.clone(),
                    args: pending.args.clone(),
                    calls: calls.clone(),
                    source: "embedded dist/loadout/default.json (bundle default)".to_string(),
                    trust,
                    capabilities,
                    compatibility,
                    active,
                });
                if active {
                    if let Some(binary) = resolved_binary {
                        planned.push(PlannedMember {
                            member_name: pending.name.clone(),
                            origin: MemberOrigin::Bundled,
                            id: pending.manifest.id.clone(),
                            binary,
                            args: resolved_args,
                            manifest: pending.manifest.clone(),
                            descriptors: pending.descriptors.clone(),
                        });
                    }
                }
            }
        }
    }
    let mut selected_local = Vec::new();
    match local {
        None => {
            if let Some(profile) = profile {
                for name in &profile.plugins {
                    selected_local.push(name.clone());
                    problems.insert(format!(
                        "local plugin {name:?} is selected by the local profile but plugins.dir is not set in the user layer"
                    ));
                    members.push(refused_local_member(
                        name,
                        "local plugin store <unset> (plugins.dir is not set in the user layer)"
                            .to_string(),
                        "?".to_string(),
                        "not trusted: no local plugin store configured".to_string(),
                        "unavailable: no local plugin store configured".to_string(),
                        "invalid: plugins.dir is not set in the user layer".to_string(),
                    ));
                }
            }
        }
        Some(config) => {
            let inspector = PluginInspector::new(&config.dir);
            let mut enabled_set: Option<BTreeSet<String>> = None;
            match inspector.enabled_names() {
                Ok(set) => enabled_set = Some(set),
                Err(error) => {
                    problems.insert(format!("local plugin {error}"));
                }
            }
            let selected_for_run: Vec<String> = match profile {
                Some(profile) => profile.plugins.clone(),
                None => {
                    let mut names: Vec<String> = enabled_set
                        .as_ref()
                        .map(|set| {
                            set.iter()
                                .filter(|name| config.allow.contains(*name))
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    names.sort();
                    names
                }
            };
            selected_local = selected_for_run.clone();
            for status in inspector.list() {
                if selected_for_run.iter().any(|name| name == &status.name) {
                    continue;
                }
                if status.enabled && config.allow.contains(&status.name) {
                    if profile.is_some() {
                        excluded.push(format!(
                            "{}: local plugin not selected by local profile",
                            status.name
                        ));
                    }
                } else if status.enabled && !config.allow.contains(&status.name) {
                    excluded.push(format!(
                        "{}: enabled in store but not allowlisted in user layer (plugins.allow)",
                        status.name
                    ));
                }
            }
            for name in selected_for_run {
                if let Err(error) = PluginId::new(name.clone()) {
                    problems.insert(format!("local plugin name {name:?} is invalid: {error}"));
                    members.push(refused_local_member(
                        &name,
                        format!("local plugin store {}", config.dir.display()),
                        "?".to_string(),
                        "refused: invalid plugin name".to_string(),
                        "unavailable".to_string(),
                        format!("invalid: {error}"),
                    ));
                    continue;
                }
                let status = match inspector.status(&name) {
                    Ok(status) => status,
                    Err(error) => {
                        problems.insert(format!("local plugin {error}"));
                        members.push(refused_local_member(
                            &name,
                            format!("local plugin store {}", config.dir.display()),
                            "?".to_string(),
                            format!(
                                "not trusted: installation or static ABI unreadable; {}; subprocess runs with ambient user authority",
                                if config.allow.contains(&name) {
                                    "user-allowlisted (plugins.allow)"
                                } else {
                                    "not allowlisted (plugins.allow)"
                                }
                            ),
                            "unavailable: plugin manifest unreadable".to_string(),
                            format!("invalid: {error}"),
                        ));
                        continue;
                    }
                };
                let enabled_ok = enabled_set
                    .as_ref()
                    .map(|set| set.contains(&name))
                    .unwrap_or(true);
                let allowed = config.allow.contains(&name);
                let mut member_problems = false;
                if !enabled_ok {
                    problems.insert(format!("local plugin {name:?} is not enabled in the store"));
                    member_problems = true;
                }
                if !allowed {
                    problems.insert(format!(
                        "local plugin {name:?} is not allowlisted in the user layer (plugins.allow)"
                    ));
                    member_problems = true;
                }
                let trust = format!(
                    "{}; {}; subprocess runs with ambient user authority",
                    if enabled_ok {
                        "enabled in store"
                    } else {
                        "not enabled in the store"
                    },
                    if allowed {
                        "user-allowlisted (plugins.allow)"
                    } else {
                        "not allowlisted (plugins.allow)"
                    }
                );
                let source = format!(
                    "local plugin store {} (installed root {})",
                    config.dir.display(),
                    config.dir.join(&name).display()
                );
                match inspector.runtime_plugin(&name) {
                    Ok(runtime) => {
                        let Ok(id) = PluginId::new(runtime.name.clone()) else {
                            problems
                                .insert(format!("local plugin id {:?} is invalid", runtime.name));
                            continue;
                        };
                        let mut manifest = pluginapi::registry::PluginManifest {
                            id,
                            contributions: runtime.abi.contributions.clone(),
                        };
                        manifest.contributions.sort_by(|left, right| {
                            (contribution_rank(left.kind), left.name.as_str())
                                .cmp(&(contribution_rank(right.kind), right.name.as_str()))
                        });
                        let mut descriptors = runtime.abi.tools.clone();
                        descriptors.sort_by(|left, right| left.name.cmp(&right.name));
                        let (capabilities, calls) = capability_summary(&manifest.contributions);
                        let active = !member_problems;
                        let compatibility = format!(
                            "static ABI descriptor protocol {} valid; checksum verified; entry executable; version {}",
                            runtime.abi.protocol, runtime.version
                        );
                        members.push(MemberExplanation {
                            name: name.clone(),
                            crate_name: "local".to_string(),
                            version: runtime.version.clone(),
                            kind: "local",
                            binary: Some(runtime.entry.clone()),
                            args: runtime.args.clone(),
                            calls,
                            source: source.clone(),
                            trust: trust.clone(),
                            capabilities,
                            compatibility,
                            active,
                        });
                        if active {
                            planned.push(PlannedMember {
                                member_name: name.clone(),
                                origin: MemberOrigin::Local,
                                id: manifest.id.clone(),
                                binary: runtime.entry,
                                args: runtime.args,
                                manifest,
                                descriptors,
                            });
                        }
                    }
                    Err(error) => {
                        problems.insert(format!("local plugin {error}"));
                        let capabilities = if status.abi.is_some() {
                            format!(
                                "static ABI {} declared with {} tool(s); runtime refused",
                                status.abi.as_deref().unwrap_or("?"),
                                status.tool_count
                            )
                        } else {
                            "unavailable: no valid static ABI descriptor".to_string()
                        };
                        members.push(refused_local_member(
                            &name,
                            source,
                            status.version,
                            trust,
                            capabilities,
                            format!("refused: {error}"),
                        ));
                    }
                }
            }
        }
    }
    let conflicts = detect_conflicts(&planned);
    if conflicts.is_empty() {
        if let Err(error) = preflight_registry(&planned) {
            problems.insert(error);
        }
    }
    let label = profile_label(active_profile.map(|active| active.path.as_path()), profile);
    let profile_source = match active_profile {
        Some(active) => active.path.display().to_string(),
        None => "built-in default bundle (no local profile active)".to_string(),
    };
    // Every refusal is a discovery-stage diagnosis: the member names
    // are already in each line, and the stage suffix makes the
    // lifecycle attribution explicit wherever the report is shown.
    let conflicts: Vec<String> = conflicts
        .into_iter()
        .map(|line| format!("{line} [stage=discovery]"))
        .collect();
    let problems: Vec<String> = problems
        .into_iter()
        .map(|line| format!("{line} [stage=discovery]"))
        .collect();
    Ok(Composition {
        profile_label: label,
        profile_source,
        profile_active: active_profile.is_some(),
        selected_base,
        selected_local,
        members,
        excluded,
        conflicts,
        problems,
        planned,
    })
}

fn noop_activator(description: &'static str) -> Activator {
    Box::new(move || Ok(Box::new(NoopResource { description }) as Box<dyn Disposable>))
}

fn preflight_registry(members: &[PlannedMember]) -> Result<(), String> {
    let mut registry = Registry::new();
    for member in members {
        let staged = registry
            .stage(member.id.clone(), member.manifest.contributions.clone())
            .map_err(|error| format!("loadout registry preflight failed: {error}"))?;
        let activators = member
            .manifest
            .contributions
            .iter()
            .map(|_| noop_activator("loadout registry preflight"))
            .collect();
        registry
            .activate(staged, activators)
            .map_err(|error| format!("loadout registry preflight failed: {error}"))?;
    }
    let descriptors = members
        .iter()
        .flat_map(|member| member.descriptors.clone())
        .collect();
    ToolCatalog::build(&registry, descriptors)
        .map_err(|error| format!("loadout catalog preflight failed: {error}"))?;
    Ok(())
}

fn rollback_activation(
    registry: &mut Registry,
    supervisor: &Arc<Mutex<Supervisor>>,
    activated: &[PluginId],
) -> String {
    let mut errors = Vec::new();
    for id in activated.iter().rev() {
        if let Err(error) = registry.unregister(id) {
            errors.push(error.to_string());
        }
    }
    if let Ok(mut supervisor) = supervisor.lock() {
        supervisor.shutdown_all();
    } else {
        errors.push("coding loadout supervisor lock poisoned".to_string());
    }
    if errors.is_empty() {
        if activated.is_empty() {
            "activation rollback completed".to_string()
        } else {
            let rolled: Vec<&str> = activated.iter().map(PluginId::as_str).collect();
            format!(
                "activation rollback completed (rolled back: {})",
                rolled.join(", ")
            )
        }
    } else {
        format!("activation rollback reported: {}", errors.join("; "))
    }
}

fn spawn_activator(
    supervisor: Arc<Mutex<Supervisor>>,
    id: PluginId,
    binary: PathBuf,
    args: Vec<String>,
) -> Activator {
    let member = id.as_str().to_string();
    Box::new(move || {
        let resource = SupervisedResource {
            supervisor: Arc::clone(&supervisor),
            plugin: id.clone(),
        };
        let mut child_supervisor = supervisor
            .lock()
            .map_err(|_| "coding loadout supervisor lock poisoned".to_string())?;
        child_supervisor
            .spawn(id.clone(), &binary, &args)
            .map_err(|error| {
                plugin_lifecycle::diagnostic(
                    &member,
                    plugin_lifecycle::supervise_stage(&error),
                    &error.to_string(),
                )
            })?;
        drop(child_supervisor);
        Ok(Box::new(resource) as Box<dyn Disposable>)
    })
}

/// The planned member that owns the tool named by a catalog refusal.
/// Unknown or duplicate descriptors are attributed by descriptor owner
/// first, then by the registry's committed owner.
fn catalog_error_member(
    registry: &Registry,
    planned: &[PlannedMember],
    error: &CatalogError,
) -> Option<String> {
    let tool = match error {
        CatalogError::UnknownTool { name }
        | CatalogError::UndescribedTool { name }
        | CatalogError::DuplicateTool { name }
        | CatalogError::InvalidDescriptor { name, .. } => name,
    };
    if let Some(owner) = registry.tool_owner(tool) {
        if let Some(member) = planned.iter().find(|member| &member.id == owner) {
            return Some(member.member_name.clone());
        }
        return Some(owner.as_str().to_string());
    }
    planned
        .iter()
        .find(|member| {
            member
                .descriptors
                .iter()
                .any(|descriptor| &descriptor.name == tool)
        })
        .map(|member| member.member_name.clone())
}

/// Resolves and activates the named coding profile.
///
/// `coding` and `default` intentionally resolve to the same embedded
/// manifest.  All validation happens before the first spawn; after a
/// member is committed, later failure unregisters the already committed
/// members and the `ActiveLoadout` drop shuts down their children.
/// Production startup variant. The optional user-layer policy is
/// resolved before this function; enabled names outside its allowlist
/// remain inert and are never passed to the supervisor.
pub(crate) fn activate_with_local_plugins(
    name: LoadoutName,
    root: &Path,
    local: Option<&LocalPluginConfig>,
) -> Result<ActiveLoadout, String> {
    ensure_source_tree_companions()?;
    let loadout = load_default_loadout()?;
    let active_profile = load_active_profile()?;
    // Hold the installer mutation lock across local verification and every
    // subsequent child spawn. Without this guard a cooperating update could
    // replace a checksum-verified entrypoint in the handoff window.
    let _local_lock = if let Some(config) = local {
        Some(
            PluginInspector::new(&config.dir)
                .lock()
                .map_err(|error| format!("local plugin lock failed: {error}"))?,
        )
    } else {
        None
    };
    // All registry ids, contribution names, descriptors, executable
    // paths, and checksums are known before the first child exists.
    let composition = resolve_composition(root, &loadout, local, active_profile.as_ref())?;
    if !composition.valid() {
        return Err(composition.refusals().join("; "));
    }
    let members = composition.active_member_names();
    let local_count = composition
        .members
        .iter()
        .filter(|member| member.kind == "local" && member.active)
        .count();
    let explanations = composition.explanation_lines();
    let profile_note = if composition.profile_active {
        format!("local profile {}", composition.profile_label)
    } else {
        "built-in default (no local profile)".to_string()
    };
    let planned = composition.planned;
    let supervisor = Arc::new(Mutex::new(Supervisor::new(production_supervise_config())));
    let mut registry = Registry::new();
    let mut plugin_ids = Vec::new();

    for member in &planned {
        let mut activators = Vec::with_capacity(member.manifest.contributions.len());
        for (index, contribution) in member.manifest.contributions.iter().enumerate() {
            if index == 0 {
                activators.push(spawn_activator(
                    Arc::clone(&supervisor),
                    member.id.clone(),
                    member.binary.clone(),
                    member.args.clone(),
                ));
            } else {
                activators.push(noop_activator("coding loadout contribution"));
            }
            let _ = contribution;
        }
        let staged = match registry.stage(member.id.clone(), member.manifest.contributions.clone())
        {
            Ok(staged) => staged,
            Err(error) => {
                let rollback = rollback_activation(&mut registry, &supervisor, &plugin_ids);
                return Err(plugin_lifecycle::diagnostic(
                    &member.member_name,
                    LifecycleStage::Activation,
                    &format!("coding loadout stage failed: {error}; {rollback}"),
                ));
            }
        };
        if let Err(error) = registry.activate(staged, activators) {
            let rollback = rollback_activation(&mut registry, &supervisor, &plugin_ids);
            return Err(plugin_lifecycle::diagnostic(
                &member.member_name,
                LifecycleStage::Activation,
                &format!("coding loadout activation failed: {error}; {rollback}"),
            ));
        }
        plugin_ids.push(member.id.clone());
    }

    let descriptors: Vec<ToolDescriptor> = planned
        .iter()
        .flat_map(|member| member.descriptors.clone())
        .collect();
    let catalog = match ToolCatalog::build(&registry, descriptors) {
        Ok(catalog) => catalog,
        Err(error) => {
            let member = catalog_error_member(&registry, &planned, &error);
            let rollback = rollback_activation(&mut registry, &supervisor, &plugin_ids);
            let detail = format!("coding loadout catalog failed: {error}; {rollback}");
            return Err(plugin_lifecycle::diagnostic(
                member.as_deref().unwrap_or("coding loadout"),
                LifecycleStage::Activation,
                &detail,
            ));
        }
    };
    let tools = catalog.names();
    let status = LoadoutStatus {
        name: name.as_str().to_string(),
        abi: loadout.abi,
        members,
        tools,
        active: true,
        detail: format!(
            "bundle default (abi v0); {profile_note}; {local_count} local plugin(s) active; subprocess members run with ambient user authority"
        ),
        explanations,
        profile_label: composition.profile_label.clone(),
        profile_source: composition.profile_source.clone(),
        profile_active: composition.profile_active,
        excluded: composition.excluded.clone(),
    };
    Ok(ActiveLoadout {
        registry,
        plugin_ids,
        supervisor,
        catalog,
        status,
    })
}

const COMPANIONS: [(&str, &str); 3] = [
    ("fs", "wisp-fs"),
    ("bash", "wisp-bash"),
    ("git", "wisp-git"),
];

/// Only build companions beside a CLI in its own checkout. A copied
/// installation must pass normal sibling preflight even under target/debug.
fn companion_build(bin_dir: &Path) -> Option<std::process::Command> {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2)?;
    let target = workspace.join("target");
    let profile = match bin_dir.strip_prefix(&target).ok()?.to_str()? {
        "debug" => "dev",
        "release" => "release",
        _ => return None,
    };
    if !workspace.join("Cargo.toml").is_file()
        || !workspace.join("dist/loadout/default.json").is_file()
    {
        return None;
    }

    let mut cargo = std::process::Command::new("cargo");
    cargo
        .current_dir(workspace)
        .args([
            "build",
            "--locked",
            "--offline",
            "--profile",
            profile,
            "--target-dir",
        ])
        .arg(target);
    for (package, _) in COMPANIONS {
        cargo.args(["-p", package]);
    }
    cargo.stdout(Stdio::null()).stderr(Stdio::null());
    Some(cargo)
}

/// Cargo run builds only the selected binary. Leave permission errors to preflight.
fn ensure_source_tree_companions() -> Result<(), String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("coding loadout cannot locate the running executable: {error}"))?;
    let Some(bin_dir) = executable.parent() else {
        return Ok(());
    };
    if !COMPANIONS
        .iter()
        .any(|(_, binary)| matches!(bin_dir.join(binary).try_exists(), Ok(false)))
    {
        return Ok(());
    }
    let Some(mut cargo) = companion_build(bin_dir) else {
        return Ok(());
    };
    let status = cargo
        .status()
        .map_err(|error| format!("coding loadout could not build companion binaries: {error}"))?;
    if !status.success() {
        return Err(format!(
            "coding loadout could not build companion binaries (cargo exited {status})"
        ));
    }
    Ok(())
}

fn format_composition(composition: &Composition) -> String {
    let mut out = String::from("default loadout (abi v0):\n");
    out.push_str(&format!(
        "profile: {}{}\n",
        composition.profile_label,
        if composition.profile_active {
            format!(" (source: {})", composition.profile_source)
        } else {
            format!(" (built-in; {})", composition.profile_source)
        }
    ));
    for member in &composition.members {
        match member.kind {
            "library" => {
                out.push_str(&format!(
                    "  {} {} {} (library, linked)\n    source: {}\n    trust: {}\n    capabilities: {}\n    compatibility: {}\n",
                    member.name,
                    member.crate_name,
                    member.version,
                    member.source,
                    member.trust,
                    member.capabilities,
                    member.compatibility
                ));
            }
            "subprocess" => {
                let target = match &member.binary {
                    Some(path) => path.display().to_string(),
                    None => "MISSING (expected beside the wisp binary)".to_string(),
                };
                let argv = if member.args.is_empty() {
                    "(none)".to_string()
                } else {
                    member.args.join(" ")
                };
                let calls = if member.calls.is_empty() {
                    "(none)".to_string()
                } else {
                    member.calls.join(", ")
                };
                out.push_str(&format!(
                    "  {} {} {} -> {}\n    argv: {argv}; calls: {calls}\n    source: {}\n    trust: {}\n    capabilities: {}\n    compatibility: {}\n",
                    member.name,
                    member.crate_name,
                    member.version,
                    target,
                    member.source,
                    member.trust,
                    member.capabilities,
                    member.compatibility
                ));
            }
            _ => {
                let target = match &member.binary {
                    Some(path) => path.display().to_string(),
                    None => "MISSING (local plugin unavailable)".to_string(),
                };
                let argv = if member.args.is_empty() {
                    "(none)".to_string()
                } else {
                    member.args.join(" ")
                };
                let calls = if member.calls.is_empty() {
                    "(none)".to_string()
                } else {
                    member.calls.join(", ")
                };
                out.push_str(&format!(
                    "  {} {} -> {} (local)\n    argv: {argv}; calls: {calls}\n    source: {}\n    trust: {}\n    capabilities: {}\n    compatibility: {}\n",
                    member.name,
                    member.version,
                    target,
                    member.source,
                    member.trust,
                    member.capabilities,
                    member.compatibility
                ));
            }
        }
    }
    if !composition.excluded.is_empty() {
        out.push_str("excluded:\n");
        for line in &composition.excluded {
            out.push_str(&format!("  {line}\n"));
        }
    }
    if composition.conflicts.is_empty() {
        out.push_str("conflicts: none\n");
    } else {
        out.push_str("conflicts:\n");
        for line in &composition.conflicts {
            out.push_str(&format!("  {line}\n"));
        }
    }
    if !composition.problems.is_empty() {
        out.push_str("problems:\n");
        for line in &composition.problems {
            out.push_str(&format!("  {line}\n"));
        }
    }
    out
}

fn current_cli_root() -> Result<PathBuf, String> {
    std::env::current_dir().map_err(|error| format!("cannot resolve current directory: {error}"))
}

fn effective_report() -> Result<(String, Option<String>), String> {
    let loadout = load_default_loadout()?;
    let local = load_local_plugin_config(&config::default_config_path())?;
    let active = load_active_profile()?;
    let root = current_cli_root()?;
    let composition = resolve_composition(&root, &loadout, local.as_ref(), active.as_ref())?;
    let report = format_composition(&composition);
    let tail = if composition.valid() {
        None
    } else if composition.problems.iter().any(|problem| {
        problem.contains("missing beside the wisp executable")
            || problem.contains("is missing or not executable")
    }) {
        Some("loadout incomplete: ship the member binaries beside wisp".to_string())
    } else if !composition.conflicts.is_empty() {
        Some("loadout has conflicts".to_string())
    } else {
        Some("loadout has problems".to_string())
    };
    Ok((report, tail))
}

fn diff_selection(label: &str, active: &[String], candidate: &[String]) -> String {
    let active_set: BTreeSet<&str> = active.iter().map(String::as_str).collect();
    let candidate_set: BTreeSet<&str> = candidate.iter().map(String::as_str).collect();
    let added: Vec<&str> = candidate_set.difference(&active_set).copied().collect();
    let removed: Vec<&str> = active_set.difference(&candidate_set).copied().collect();
    let unchanged: Vec<&str> = active_set.intersection(&candidate_set).copied().collect();
    format!(
        "{label}: added=[{}] removed=[{}] unchanged=[{}]\n",
        added.join(", "),
        removed.join(", "),
        unchanged.join(", ")
    )
}

fn member_signature(member: &MemberExplanation) -> String {
    format!(
        "{} {} {}; source={}; trust={}; capabilities={}; compatibility={}",
        member.kind,
        member.version,
        member.crate_name,
        member.source,
        member.trust,
        member.capabilities,
        member.compatibility
    )
}

fn preview_changes(active: &Composition, candidate: &Composition) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "profile preview: active {} -> candidate {}\n",
        active.profile_label, candidate.profile_label
    ));
    out.push_str(&diff_selection(
        "bundled members",
        &active.selected_base,
        &candidate.selected_base,
    ));
    out.push_str(&diff_selection(
        "local plugins",
        &active.selected_local,
        &candidate.selected_local,
    ));
    let old_map: BTreeMap<&str, &MemberExplanation> = active
        .members
        .iter()
        .map(|member| (member.name.as_str(), member))
        .collect();
    let new_map: BTreeMap<&str, &MemberExplanation> = candidate
        .members
        .iter()
        .map(|member| (member.name.as_str(), member))
        .collect();
    let names: BTreeSet<&str> = old_map.keys().chain(new_map.keys()).copied().collect();
    for name in names {
        match (old_map.get(name).copied(), new_map.get(name).copied()) {
            (None, Some(new)) => {
                out.push_str(&format!(
                    "  + {name}: {}; source: {}; trust: {}\n",
                    new.capabilities, new.source, new.trust
                ));
            }
            (Some(old), None) => {
                out.push_str(&format!(
                    "  - {name}: {}; source: {}\n",
                    old.capabilities, old.source
                ));
            }
            (Some(old), Some(new)) if member_signature(old) != member_signature(new) => {
                out.push_str(&format!(
                    "  ~ {name}: {} [{}] -> {} [{}]; compatibility: {}\n",
                    old.version, old.capabilities, new.version, new.capabilities, new.compatibility
                ));
            }
            _ => {}
        }
    }
    if candidate.valid() {
        out.push_str(&format!(
            "candidate valid: {} member(s), {} tool(s)\n",
            candidate
                .members
                .iter()
                .filter(|member| member.active)
                .count(),
            candidate.tool_names().len()
        ));
    } else {
        out.push_str("candidate refused:\n");
        for line in &candidate.conflicts {
            out.push_str(&format!("  {line}\n"));
        }
        for line in &candidate.problems {
            out.push_str(&format!("  problem: {line}\n"));
        }
    }
    out
}

fn preview_profile(path: &Path) -> Result<(String, bool), String> {
    let active_profile = load_active_profile()?;
    let (_bytes, candidate_profile) = load_candidate_profile(path)?;
    let local = load_local_plugin_config(&config::default_config_path())?;
    let loadout = load_default_loadout()?;
    let root = current_cli_root()?;
    let active = resolve_composition(&root, &loadout, local.as_ref(), active_profile.as_ref())?;
    let candidate_active = ActiveProfile {
        path: path.to_path_buf(),
        profile: candidate_profile,
    };
    let candidate = resolve_composition(&root, &loadout, local.as_ref(), Some(&candidate_active))?;
    let mut report = preview_changes(&active, &candidate);
    if !active.valid() {
        report.push_str("active problems:\n");
        for line in active.conflicts.iter().chain(active.problems.iter()) {
            report.push_str(&format!("  {line}\n"));
        }
    }
    Ok((report, candidate.valid()))
}

fn activate_profile(path: &Path) -> Result<String, String> {
    let (bytes, profile) = load_candidate_profile(path)?;
    let local = load_local_plugin_config(&config::default_config_path())?;
    let loadout = load_default_loadout()?;
    let root = current_cli_root()?;
    let candidate = ActiveProfile {
        path: path.to_path_buf(),
        profile,
    };
    let composition = resolve_composition(&root, &loadout, local.as_ref(), Some(&candidate))?;
    if !composition.valid() {
        return Err(composition.refusals().join("; "));
    }
    let target = default_profile_path();
    write_profile_atomic(&target, &bytes)?;
    let members = composition
        .members
        .iter()
        .filter(|member| member.active)
        .count();
    let tools = composition.tool_names();
    let mut out = format!(
        "activated local profile {} at {}\n",
        composition.profile_label,
        target.display()
    );
    out.push_str(&format!(
        "bundled members: {}\n",
        composition.selected_base.join(", ")
    ));
    out.push_str(&format!(
        "local plugins: {}\n",
        if composition.selected_local.is_empty() {
            "(none)".to_string()
        } else {
            composition.selected_local.join(", ")
        }
    ));
    out.push_str(&format!(
        "members: {members}; tools: {}\n",
        if tools.is_empty() {
            "(none)".to_string()
        } else {
            tools.join(", ")
        }
    ));
    Ok(out)
}

/// Entry point for `wisp plugin loadout [preview <file> | activate <file>]`.
pub(crate) fn run_plugin_loadout(args: impl Iterator<Item = String>) -> ! {
    let rest: Vec<String> = args.collect();
    match rest.as_slice() {
        [] => match effective_report() {
            Ok((report, tail)) => {
                if let Some(tail) = tail {
                    eprint!("{report}");
                    eprintln!("{tail}");
                    std::process::exit(1);
                }
                print!("{report}");
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("loadout failed: {error}");
                std::process::exit(1);
            }
        },
        [verb, file] if verb == "preview" => match preview_profile(Path::new(file)) {
            Ok((report, valid)) => {
                print!("{report}");
                if valid {
                    std::process::exit(0);
                }
                eprintln!("profile preview refused");
                std::process::exit(1);
            }
            Err(error) => {
                eprintln!("profile preview failed: {error}");
                std::process::exit(1);
            }
        },
        [verb, file] if verb == "activate" => match activate_profile(Path::new(file)) {
            Ok(report) => {
                print!("{report}");
                std::process::exit(0);
            }
            Err(error) => {
                eprintln!("profile activation refused: {error}");
                std::process::exit(1);
            }
        },
        [flag] if matches!(flag.as_str(), "--help" | "-h") => {
            println!(
                "usage: wisp plugin loadout [preview <profile-file> | activate <profile-file>]"
            );
            std::process::exit(0);
        }
        _ => {
            eprintln!(
                "usage: wisp plugin loadout [preview <profile-file> | activate <profile-file>]"
            );
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn companion_build_is_locked_offline_and_scoped_to_the_checkout_profile() {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        for (dir, profile) in [("debug", "dev"), ("release", "release")] {
            let command = companion_build(&workspace.join("target").join(dir)).unwrap();
            assert_eq!(command.get_current_dir(), Some(workspace));
            let args: Vec<_> = command
                .get_args()
                .map(|arg| arg.to_str().unwrap())
                .collect();
            assert_eq!(
                &args[..5],
                ["build", "--locked", "--offline", "--profile", profile]
            );
            assert_eq!(&args[7..], ["-p", "fs", "-p", "bash", "-p", "git"]);
        }
        for dir in ["bin", "other/target/debug", "target/debug/deps"] {
            assert!(companion_build(&workspace.join(dir)).is_none());
        }
    }

    #[test]
    fn companion_preflight_checks_the_shipped_binary_names() {
        let loadout = load_default_loadout().expect("manifest parses");
        for (name, binary) in COMPANIONS {
            let member = loadout
                .members
                .iter()
                .find(|member| member.name == name)
                .expect("the default loadout member exists");
            assert_eq!(
                member.binary.as_deref(),
                Some(binary),
                "preflight must look for the binary the manifest names"
            );
        }
    }

    #[test]
    fn coding_is_a_named_alias_for_default() {
        assert_eq!(LoadoutName::parse("coding").unwrap(), LoadoutName::Coding);
        assert_eq!(LoadoutName::parse("default").unwrap(), LoadoutName::Default);
        assert!(LoadoutName::parse("other").is_err());
    }

    /// RD-35: lifecycle diagnostics never widen the supervision bounds
    /// production startup runs with.
    #[test]
    fn production_supervise_config_preserves_documented_bounds() {
        let config = production_supervise_config();
        assert_eq!(config.handshake_deadline, std::time::Duration::from_secs(5));
        assert_eq!(config.shutdown_grace, std::time::Duration::from_secs(1));
        assert_eq!(config.stderr_cap_bytes, 64 * 1024);
        assert_eq!(
            config.max_restarts, 0,
            "startup is transactional; retrying would delay a precise refusal"
        );
    }

    #[test]
    fn manifest_is_the_existing_default_bundle() {
        let loadout = load_default_loadout().expect("manifest parses");
        assert_eq!(loadout.bundle, "default");
        assert_eq!(loadout.abi, "v0");
        assert_eq!(loadout.members.len(), 6);
    }

    #[test]
    fn relative_root_is_rejected_before_canonicalization() {
        let loadout = load_default_loadout().expect("manifest parses");
        let error = preflight(Path::new("."), &loadout).expect_err("relative root refuses");
        assert!(error.contains("must be an absolute directory"), "{error}");
    }

    #[test]
    fn unknown_placeholder_is_rejected_before_member_resolution() {
        let loadout = load_default_loadout().expect("manifest parses");
        let root = std::env::current_dir().expect("cwd");
        let mut changed = loadout;
        if let Some(member) = changed
            .members
            .iter_mut()
            .find(|member| member.name == "fs")
        {
            member.args = vec!["<not-a-placeholder>".to_string()];
        }
        let error = preflight(&root, &changed).expect_err("placeholder refuses");
        assert!(error.contains("unknown placeholder"), "{error}");
    }

    #[test]
    fn sibling_binary_resolution_rejects_non_plain_names() {
        let error = resolve_member_binary("fs", "../wisp-fs")
            .expect_err("path syntax is rejected before lookup");
        assert!(error.contains("plain file name"), "{error}");
    }

    /// The "sibling binaries are absolute and executable" half of the
    /// preflight list is enforced entirely by `is_executable`, and it
    /// had no fixture. The existing
    /// `sibling_binary_resolution_rejects_non_plain_names` covers the
    /// *other* half — rejecting `../wisp-fs` before any lookup happens —
    /// so the executable bit itself was never asserted anywhere in the
    /// workspace.
    ///
    /// That is a quiet failure mode rather than a loud one. If the
    /// executable check were relaxed, a non-executable file sitting
    /// beside the binary would pass preflight, the plugin would be
    /// registered, and the failure would surface much later as a spawn
    /// error from the supervisor — with nothing connecting it back to a
    /// manifest that should never have been accepted.
    ///
    /// The gate has three distinct refusal reasons and each is pinned
    /// separately, because they fail for different reasons and a later
    /// `metadata.is_file()` check would mask a broken mode test.
    #[test]
    fn a_sibling_binary_must_be_a_file_with_the_executable_bit() {
        let dir = std::env::temp_dir().join(format!(
            "wisp-loadout-exec-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("scratch directory");

        // Absent: a name that resolves to nothing is not a binary.
        let missing = dir.join("not-here");
        assert!(
            !is_executable(&missing),
            "a path that does not exist is never an executable sibling"
        );

        // Present but not a file. A directory beside the binary is the
        // case that a file-only check has to catch, because metadata
        // succeeds and the mode could plausibly look executable.
        let as_dir = dir.join("a-directory");
        std::fs::create_dir_all(&as_dir).expect("directory created");
        assert!(
            !is_executable(&as_dir),
            "a directory is not an executable sibling, however its mode reads"
        );

        // Present, a regular file, but with no executable bit. This is
        // the case the preflight list actually names.
        let plain = dir.join("plain-file");
        std::fs::write(&plain, b"#!/bin/sh\n").expect("file written");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644))
                .expect("mode is set");
            assert!(
                !is_executable(&plain),
                "a readable file with no executable bit is refused"
            );

            // And the same file becomes acceptable with the bit set, so
            // the refusal above is about the mode and not about the
            // file, the path, or the shebang.
            std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o755))
                .expect("mode is set");
            assert!(
                is_executable(&plain),
                "the same file with the executable bit is accepted"
            );

            // A directory can carry the bit too, so the file check and
            // the mode check are genuinely independent.
            std::fs::set_permissions(&as_dir, std::fs::Permissions::from_mode(0o755))
                .expect("mode is set");
            assert!(
                !is_executable(&as_dir),
                "an executable *directory* is still refused: the file check \
                 is not redundant with the mode check"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linked_library_crate_is_validated_without_subprocess_shape() {
        let loadout = load_default_loadout().expect("manifest parses");
        let root = std::env::current_dir().expect("cwd");
        let mut changed = loadout;
        let core = changed
            .members
            .iter_mut()
            .find(|member| member.name == "core")
            .expect("core member");
        assert!(core.binary.is_none());
        assert!(core.methods.is_empty());
        core.crate_name = "not-corelib".to_string();
        let error = preflight(&root, &changed).expect_err("wrong linked crate refuses");
        assert!(error.contains("expected \"corelib\""), "{error}");
    }

    #[test]
    fn subprocess_args_are_exact_profile_shape() {
        let loadout = load_default_loadout().expect("manifest parses");
        let root = std::env::current_dir().expect("cwd");
        let mut changed = loadout;
        let bash = changed
            .members
            .iter_mut()
            .find(|member| member.name == "bash")
            .expect("bash member");
        bash.args = vec!["--unexpected".to_string()];
        let error = preflight(&root, &changed).expect_err("extra argv refuses");
        assert!(error.contains("args do not match"), "{error}");
    }

    #[test]
    fn local_profile_parser_accepts_selection_and_refuses_typos() {
        let parsed = parse_profile_bytes(
            br#"{"profile":"coding-lite","base":"coding","members":["skills","core","fs"],"plugins":["zeta","alpha"]}"#,
            "profile.json",
        )
        .expect("valid profile");
        assert_eq!(parsed.name.as_deref(), Some("coding-lite"));
        assert_eq!(parsed.base, "default");
        assert_eq!(
            parsed.members,
            Some(vec![
                "core".to_string(),
                "fs".to_string(),
                "skills".to_string()
            ])
        );
        assert_eq!(
            parsed.plugins,
            vec!["alpha".to_string(), "zeta".to_string()]
        );

        let minimal = parse_profile_bytes(br#"{}"#, "profile.json").expect("empty profile");
        assert!(minimal.name.is_none());
        assert_eq!(minimal.base, "default");
        assert!(minimal.members.is_none());
        assert!(minimal.plugins.is_empty());

        for (candidate, needle) in [
            (r#"{"profile":"Bad Name"}"#, "invalid profile name"),
            (r#"{"base":"other"}"#, "unsupported base bundle"),
            (r#"{"members":["core","core"]}"#, "duplicate member"),
            (r#"{"members":["fs","nope"]}"#, "unknown bundled member"),
            (r#"{"plugins":["alpha","alpha"]}"#, "duplicate plugin"),
            (r#"{"plugins":["../escape"]}"#, "invalid plugin name"),
            (r#"{"extra":true}"#, "unknown field"),
            (r#"{"base":"default","base":"coding"}"#, "duplicate field"),
            (r#"{"members":"core"}"#, "`members` must be an array"),
        ] {
            let error = parse_profile_bytes(candidate.as_bytes(), "profile.json")
                .expect_err("invalid profile refused");
            assert!(
                error.contains(needle),
                "{candidate} should mention {needle:?}: {error}"
            );
        }
    }

    fn planned_for_conflicts(member_name: &str, id: &str, tools: &[&str]) -> PlannedMember {
        let plugin_id = PluginId::new(id).expect("test plugin id");
        PlannedMember {
            member_name: member_name.to_string(),
            origin: MemberOrigin::Local,
            id: plugin_id.clone(),
            binary: PathBuf::from("/bin/fixture"),
            args: Vec::new(),
            manifest: pluginapi::registry::PluginManifest {
                id: plugin_id,
                contributions: tools
                    .iter()
                    .map(|tool| pluginapi::registry::Contribution {
                        kind: pluginapi::registry::ContributionKind::Tool,
                        name: (*tool).to_string(),
                        models: Vec::new(),
                    })
                    .collect(),
            },
            descriptors: tools
                .iter()
                .map(|tool| ToolDescriptor {
                    name: (*tool).to_string(),
                    description: "fixture".to_string(),
                    params: pluginapi::approval::ParamSchema {
                        required: Vec::new(),
                        optional: Vec::new(),
                    },
                    shaping: Default::default(),
                })
                .collect(),
        }
    }

    #[test]
    fn conflicts_are_sorted_and_owners_are_deterministic() {
        let alpha = planned_for_conflicts("alpha", "alpha", &["fixture/dup"]);
        let zeta = planned_for_conflicts("zeta", "zeta", &["fixture/dup"]);
        let forward = detect_conflicts(&[alpha.clone(), zeta.clone()]);
        let reverse = detect_conflicts(&[zeta, alpha]);
        assert_eq!(forward, reverse, "member order must not change the report");
        assert_eq!(forward.len(), 2, "{forward:?}");
        assert!(
            forward[0].contains(
                "tool contribution \"fixture/dup\" is claimed by alpha (local plugin), zeta (local plugin)"
            ),
            "{forward:?}"
        );
        assert!(
            forward[1].contains("tool descriptor \"fixture/dup\" is described by"),
            "{forward:?}"
        );

        let bundled = PlannedMember {
            member_name: "fs".to_string(),
            origin: MemberOrigin::Bundled,
            id: PluginId::new("eve-fs").expect("static id"),
            binary: PathBuf::from("/bin/wisp-fs"),
            args: Vec::new(),
            manifest: pluginapi::registry::PluginManifest {
                id: PluginId::new("eve-fs").expect("static id"),
                contributions: vec![pluginapi::registry::Contribution {
                    kind: pluginapi::registry::ContributionKind::Tool,
                    name: "fs/read".to_string(),
                    models: Vec::new(),
                }],
            },
            descriptors: vec![ToolDescriptor {
                name: "fs/read".to_string(),
                description: "read".to_string(),
                params: pluginapi::approval::ParamSchema {
                    required: Vec::new(),
                    optional: Vec::new(),
                },
                shaping: Default::default(),
            }],
        };
        let collide = planned_for_conflicts("collide", "collide", &["fs/read"]);
        let mixed = detect_conflicts(&[bundled.clone(), collide.clone()]);
        let mixed_reverse = detect_conflicts(&[collide, bundled]);
        assert_eq!(mixed, mixed_reverse);
        assert!(
            mixed[0].contains(
                "tool contribution \"fs/read\" is claimed by collide (local plugin), fs (eve-fs)"
            ),
            "{mixed:?}"
        );
    }

    #[test]
    fn descriptor_mismatches_are_conflicts_too() {
        let mut broken = planned_for_conflicts("broken", "broken", &["fixture/real"]);
        broken.descriptors = vec![ToolDescriptor {
            name: "fixture/ghost".to_string(),
            description: "ghost".to_string(),
            params: pluginapi::approval::ParamSchema {
                required: Vec::new(),
                optional: Vec::new(),
            },
            shaping: Default::default(),
        }];
        let conflicts = detect_conflicts(&[broken]);
        assert!(
            conflicts
                .iter()
                .any(|line| line.contains("from broken (local plugin) has no tool contribution")),
            "{conflicts:?}"
        );
        assert!(
            conflicts
                .iter()
                .any(|line| line.contains("has no descriptor")),
            "{conflicts:?}"
        );
    }

    #[test]
    fn linked_library_capabilities_name_what_they_contribute() {
        for (crate_name, role) in [
            ("corelib", "journal, turn loop"),
            ("provider", "provider adapters"),
            ("skills", "local SKILL.md catalog"),
        ] {
            let line = library_capabilities(crate_name);
            assert!(
                line.starts_with(&format!("linked library crate {crate_name} (")),
                "{line}"
            );
            assert!(line.contains(role), "{crate_name}: {line}");
        }
        assert_eq!(
            library_capabilities("unknown"),
            "linked library crate unknown"
        );
    }
}
