//! Executable coding-loadout preflight and activation.
//!
//! The named `coding` profile is an alias over the existing
//! `dist/loadout/default.json` bundle.  This module owns the boundary
//! between that manifest and the already-existing registry, supervisor,
//! and approval catalog.  It deliberately does not introduce a second
//! manifest or a second protocol.

use super::plugin::{load_default_loadout, resolve_loadout_binary, Loadout};
use config::{Config, LayerKind};
use corelib::ids::PluginId;
use install::PluginInspector;
use pluginapi::approval::{ToolCatalog, ToolDescriptor};
use pluginapi::registry::{Activator, Disposable, Registry};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use supervise::{SuperviseConfig, Supervisor};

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
}

/// One preflighted subprocess member.
#[derive(Debug, Clone)]
struct PlannedMember {
    id: PluginId,
    binary: PathBuf,
    args: Vec<String>,
    manifest: pluginapi::registry::PluginManifest,
    descriptors: Vec<ToolDescriptor>,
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

/// One enabled + user-allowlisted local plugin after checksumming and
/// absolute entrypoint resolution. No subprocess exists yet.
#[derive(Debug, Clone)]
struct PlannedLocalMember {
    runtime: install::RuntimePlugin,
    manifest: pluginapi::registry::PluginManifest,
    descriptors: Vec<ToolDescriptor>,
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

fn preflight(root: &Path, loadout: &Loadout) -> Result<(Vec<PlannedMember>, Vec<String>), String> {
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

    let expected = ["core", "fs", "bash", "git", "provider", "skills"];
    if loadout.members.len() != expected.len() {
        return Err(format!(
            "coding loadout must contain exactly {} members, found {}",
            expected.len(),
            loadout.members.len()
        ));
    }

    let mut pending = Vec::new();
    let mut members = Vec::new();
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
                pending.push(PendingMember {
                    name: member.name.clone(),
                    binary,
                    args: member.args.clone(),
                    manifest: expected.manifest,
                    descriptors: expected.descriptors,
                });
            }
            other => {
                return Err(format!(
                    "coding loadout member {:?} has unknown kind {other:?}",
                    member.name
                ));
            }
        }
        members.push(member.name.clone());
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
            id,
            binary,
            args,
            manifest: member.manifest,
            descriptors: member.descriptors,
        });
    }
    Ok((planned, members))
}

fn noop_activator(description: &'static str) -> Activator {
    Box::new(move || Ok(Box::new(NoopResource { description }) as Box<dyn Disposable>))
}

fn preflight_local_plugins(
    config: Option<&LocalPluginConfig>,
) -> Result<Vec<PlannedLocalMember>, String> {
    let Some(config) = config else {
        return Ok(Vec::new());
    };
    let inspector = PluginInspector::new(&config.dir);
    let runtimes = inspector
        .enabled_runtime(&config.allow)
        .map_err(|error| format!("local plugin {error}"))?;
    let mut ids = BTreeSet::new();
    let mut contributions: BTreeSet<(u8, String)> = BTreeSet::new();
    let mut planned = Vec::with_capacity(runtimes.len());
    for runtime in runtimes {
        let id = PluginId::new(runtime.name.clone())
            .map_err(|error| format!("local plugin id {:?} is invalid: {error}", runtime.name))?;
        if !ids.insert(id.to_string()) {
            return Err(format!("local plugin id {:?} is duplicated", runtime.name));
        }
        let mut manifest = pluginapi::registry::PluginManifest {
            id: id.clone(),
            contributions: runtime.abi.contributions.clone(),
        };
        manifest
            .contributions
            .sort_by(|left, right| left.name.cmp(&right.name));
        for contribution in &manifest.contributions {
            let namespace = match contribution.kind {
                pluginapi::registry::ContributionKind::Tool => 0,
                pluginapi::registry::ContributionKind::Provider => 1,
                pluginapi::registry::ContributionKind::Hook(_) => 2,
            };
            if !contributions.insert((namespace, contribution.name.clone())) {
                return Err(format!(
                    "local plugins collide on contribution {:?}",
                    contribution.name
                ));
            }
        }
        let mut descriptors = runtime.abi.tools.clone();
        descriptors.sort_by(|left, right| left.name.cmp(&right.name));
        planned.push(PlannedLocalMember {
            runtime,
            manifest,
            descriptors,
        });
    }
    Ok(planned)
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
        "activation rollback completed".to_string()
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
            .map_err(|error| error.to_string())?;
        drop(child_supervisor);
        Ok(Box::new(resource) as Box<dyn Disposable>)
    })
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
    let _profile = name.as_str();
    let loadout = load_default_loadout()?;
    let (mut planned, mut members) = preflight(root, &loadout)?;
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
    let local_members = preflight_local_plugins(local)?;
    let local_count = local_members.len();
    for member in local_members {
        members.push(member.runtime.name.clone());
        let PlannedLocalMember {
            runtime,
            manifest,
            descriptors,
        } = member;
        planned.push(PlannedMember {
            id: manifest.id.clone(),
            binary: runtime.entry,
            args: runtime.args,
            manifest,
            descriptors,
        });
    }
    // All registry ids, contribution names, descriptors, executable
    // paths, and checksums are known before the first child exists.
    preflight_registry(&planned)?;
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
                return Err(format!("coding loadout stage failed: {error}; {rollback}"));
            }
        };
        if let Err(error) = registry.activate(staged, activators) {
            let rollback = rollback_activation(&mut registry, &supervisor, &plugin_ids);
            return Err(format!(
                "coding loadout activation failed: {error}; {rollback}"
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
            let rollback = rollback_activation(&mut registry, &supervisor, &plugin_ids);
            return Err(format!(
                "coding loadout catalog failed: {error}; {rollback}"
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
            "default manifest aliases coding; bundled fs/bash/git plus {local_count} enabled+allowlisted local plugin(s) supervised"
        ),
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
}
