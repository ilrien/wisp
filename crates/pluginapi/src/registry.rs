//! Transactional plugin registration (EVE-15).
//!
//! Contributions stage validated-but-inert, activate in manifest order,
//! and commit only after every activation succeeds with no name
//! collision. Owned resources dispose in reverse registration order,
//! each exactly once. Unregistration removes contributions from every
//! index before disposing, so a failing disposer cannot leave a callable
//! ghost. Every failure carries the plugin id first.
//!
//! Real subprocess supervision is EVE-16: handles here are an opaque
//! [`Disposable`] seam (a child-process handle is one such resource),
//! and tests use fakes — no real processes.

use corelib::ids::PluginId;
use std::collections::BTreeMap;

/// Contribution class. Hook classes ride along as data for provenance and
/// future per-class dispatch semantics; staging/disposal treats every
/// hook as one subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContributionKind {
    Tool,
    Provider,
    Hook(HookClass),
}

/// Mutating-hook failure class (authoritative dispatch semantics live in
/// the protocol spec; carried here for provenance).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookClass {
    Permission,
    Advisory,
    Observer,
}

/// One staged contribution: a validated name plus its class.
///
/// A provider contribution may carry its static model catalog: the
/// model ids the plugin answers for, declared in its manifest. The
/// picker and `wisp models` read them without spawning the plugin;
/// an empty catalog means the model id is the plugin's business
/// and stays operator-typed. Tool and hook contributions carry no
/// models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contribution {
    pub kind: ContributionKind,
    pub name: String,
    pub models: Vec<String>,
}

/// Validated registration manifest: one plugin, unique contribution
/// names. Built by [`Registry::stage`], which checks shape only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginManifest {
    pub id: PluginId,
    pub contributions: Vec<Contribution>,
}

/// An owned activation resource. Consumed exactly once by disposal, in
/// reverse registration order; a failing dispose is reported with
/// [`Disposable::describe`] provenance, never retried, never skipped.
pub trait Disposable: std::fmt::Debug {
    /// Human provenance for failure reports (e.g. `"child process 4242"`).
    fn describe(&self) -> String;
    /// Releases the resource. Runs exactly once per activation.
    fn dispose(self: Box<Self>) -> Result<(), String>;
}

/// One contribution's activation step. Yields the owned resource or a
/// bounded reason string for the failure report.
pub type Activator = Box<dyn FnOnce() -> Result<Box<dyn Disposable>, String>>;

/// Staged (validated, inert) plugin awaiting [`Registry::activate`].
#[derive(Debug)]
pub struct StagedPlugin {
    manifest: PluginManifest,
}

impl StagedPlugin {
    pub fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
}

/// Committed plugin: published contributions plus owned resources in
/// registration order (disposal iterates the reverse).
#[derive(Debug)]
struct CommittedPlugin {
    contributions: Vec<Contribution>,
    resources: Vec<Box<dyn Disposable>>,
}

/// Typed registration failures. Every variant carries the plugin id;
/// `Display` renders it first for log attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// A contribution name breaks the 1–128 printable-ASCII
    /// (minus quote/backslash) rule.
    InvalidContribution { plugin: PluginId, name: String },
    /// A contribution name repeats within one manifest.
    DuplicateContribution { plugin: PluginId, name: String },
    /// A staged name is already committed to another plugin.
    NameCollision {
        plugin: PluginId,
        name: String,
        owner: PluginId,
    },
    /// Activator `contribution` failed; staged resources already rolled
    /// back in reverse order.
    ActivationFailed {
        plugin: PluginId,
        contribution: String,
        reason: String,
    },
    /// Unregistration removed every contribution, but these resource
    /// descriptions failed disposal (each disposer still ran exactly
    /// once, in reverse order).
    DisposalFailed {
        plugin: PluginId,
        failures: Vec<String>,
    },
    /// No such committed plugin.
    UnknownPlugin { plugin: PluginId },
    /// The plugin id is already committed. Unregister before
    /// re-registering: overwriting would orphan the prior entry's
    /// resources and index rows.
    AlreadyRegistered { plugin: PluginId },
    /// Activator count differs from staged contribution count. Checked
    /// before any activator runs: nothing activates, nothing disposes.
    ArityMismatch {
        plugin: PluginId,
        expected: usize,
        given: usize,
    },
}

impl core::fmt::Display for RegistryError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidContribution { plugin, name } => {
                write!(f, "plugin {plugin}: invalid contribution name {name:?}")
            }
            Self::DuplicateContribution { plugin, name } => {
                write!(f, "plugin {plugin}: duplicate contribution {name:?}")
            }
            Self::NameCollision {
                plugin,
                name,
                owner,
            } => {
                write!(
                    f,
                    "plugin {plugin}: contribution {name:?} already owned by plugin {owner}"
                )
            }
            Self::ActivationFailed {
                plugin,
                contribution,
                reason,
            } => {
                write!(
                    f,
                    "plugin {plugin}: activation of {contribution:?} failed: {reason}"
                )
            }
            Self::DisposalFailed { plugin, failures } => {
                write!(
                    f,
                    "plugin {plugin}: disposal failed for {} resource(s): {}",
                    failures.len(),
                    failures.join("; ")
                )
            }
            Self::UnknownPlugin { plugin } => {
                write!(f, "plugin {plugin}: not registered")
            }
            Self::AlreadyRegistered { plugin } => {
                write!(
                    f,
                    "plugin {plugin}: already registered; unregister before re-registering"
                )
            }
            Self::ArityMismatch {
                plugin,
                expected,
                given,
            } => {
                write!(
                    f,
                    "plugin {plugin}: {given} activators for {expected} contributions"
                )
            }
        }
    }
}
impl std::error::Error for RegistryError {}

/// Transactional registry of committed plugins. Tools, providers, and
/// hooks resolve to their owning plugin; resources dispose in reverse
/// registration order.
#[derive(Debug, Default)]
pub struct Registry {
    plugins: BTreeMap<PluginId, CommittedPlugin>,
    tools: BTreeMap<String, PluginId>,
    providers: BTreeMap<String, PluginId>,
    hooks: BTreeMap<String, PluginId>,
}

pub(crate) fn valid_name(name: &str) -> bool {
    // Protocol method discipline: 1–`MAX_ID_LEN` bytes, printable ASCII
    // minus quote and backslash — the identifier syntax itself, not a
    // copy of it. A contribution name is a method name, and a second
    // hand-written copy of the rule is a second claim nobody pins.
    corelib::ids::is_valid_id_syntax(name)
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates a manifest's shape only: names well-formed and unique
    /// within the manifest. Runs nothing, touches no global state.
    pub fn stage(
        &self,
        id: PluginId,
        contributions: Vec<Contribution>,
    ) -> Result<StagedPlugin, RegistryError> {
        for contribution in &contributions {
            if !valid_name(&contribution.name) {
                return Err(RegistryError::InvalidContribution {
                    plugin: id,
                    name: contribution.name.clone(),
                });
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for contribution in &contributions {
            if !seen.insert(contribution.name.clone()) {
                return Err(RegistryError::DuplicateContribution {
                    plugin: id,
                    name: contribution.name.clone(),
                });
            }
        }
        Ok(StagedPlugin {
            manifest: PluginManifest { id, contributions },
        })
    }

    /// Activates a staged plugin in manifest order and commits only after
    /// every activation succeeds collision-free. A failed activator rolls
    /// back completed resources in reverse order and commits nothing; a
    /// name collision against a committed plugin disposes all staged
    /// resources in reverse order and commits nothing.
    pub fn activate(
        &mut self,
        staged: StagedPlugin,
        activators: Vec<Activator>,
    ) -> Result<PluginId, RegistryError> {
        let manifest = staged.manifest;
        if activators.len() != manifest.contributions.len() {
            return Err(RegistryError::ArityMismatch {
                plugin: manifest.id,
                expected: manifest.contributions.len(),
                given: activators.len(),
            });
        }
        let mut resources: Vec<Box<dyn Disposable>> = Vec::with_capacity(activators.len());
        for (contribution, activate) in manifest.contributions.iter().zip(activators) {
            match activate() {
                Ok(resource) => resources.push(resource),
                Err(reason) => {
                    dispose_reverse(&mut resources);
                    return Err(RegistryError::ActivationFailed {
                        plugin: manifest.id,
                        contribution: contribution.name.clone(),
                        reason,
                    });
                }
            }
        }
        // Commit gate: no staged name may collide with a committed one,
        // and the plugin id itself must be fresh (re-registration would
        // orphan the prior entry). Checked after activation (registry
        // state may have moved since stage) but before any index
        // mutation: one batch, no halves. Every refusal below disposes
        // the staged resources in reverse order first.
        if self.plugins.contains_key(&manifest.id) {
            let mut staged_resources = resources;
            dispose_reverse(&mut staged_resources);
            return Err(RegistryError::AlreadyRegistered {
                plugin: manifest.id,
            });
        }
        for contribution in &manifest.contributions {
            let index = match contribution.kind {
                ContributionKind::Tool => &self.tools,
                ContributionKind::Provider => &self.providers,
                ContributionKind::Hook(_) => &self.hooks,
            };
            if let Some(owner) = index.get(&contribution.name) {
                let mut staged_resources = resources;
                dispose_reverse(&mut staged_resources);
                return Err(RegistryError::NameCollision {
                    plugin: manifest.id,
                    name: contribution.name.clone(),
                    owner: owner.clone(),
                });
            }
        }
        for contribution in &manifest.contributions {
            let index = match contribution.kind {
                ContributionKind::Tool => &mut self.tools,
                ContributionKind::Provider => &mut self.providers,
                ContributionKind::Hook(_) => &mut self.hooks,
            };
            index.insert(contribution.name.clone(), manifest.id.clone());
        }
        let id = manifest.id.clone();
        self.plugins.insert(
            id.clone(),
            CommittedPlugin {
                contributions: manifest.contributions,
                resources,
            },
        );
        Ok(id)
    }

    /// Unregisters a plugin: contributions leave every index first (no
    /// callable ghosts even when disposers fail), then owned resources
    /// dispose in reverse order, each exactly once. Disposal failures are
    /// collected into one provenanced error.
    pub fn unregister(&mut self, id: &PluginId) -> Result<(), RegistryError> {
        let Some(mut committed) = self.plugins.remove(id) else {
            return Err(RegistryError::UnknownPlugin { plugin: id.clone() });
        };
        for contribution in &committed.contributions {
            let index = match contribution.kind {
                ContributionKind::Tool => &mut self.tools,
                ContributionKind::Provider => &mut self.providers,
                ContributionKind::Hook(_) => &mut self.hooks,
            };
            index.remove(&contribution.name);
        }
        let mut failures = Vec::new();
        while let Some(resource) = committed.resources.pop() {
            let description = resource.describe();
            if let Err(reason) = resource.dispose() {
                failures.push(format!("{description}: {reason}"));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(RegistryError::DisposalFailed {
                plugin: id.clone(),
                failures,
            })
        }
    }

    /// Owning plugin of a committed tool, if any.
    pub fn tool_owner(&self, name: &str) -> Option<&PluginId> {
        self.tools.get(name)
    }

    /// Committed tool names in index order (EVE-18 catalog coverage).
    pub fn tool_names(&self) -> impl Iterator<Item = &String> {
        self.tools.keys()
    }

    /// Owning plugin of a committed provider, if any.
    pub fn provider_owner(&self, name: &str) -> Option<&PluginId> {
        self.providers.get(name)
    }

    /// Committed provider names in index order.
    ///
    /// The counterpart of [`Self::tool_names`]: a caller that offers
    /// the operator a choice needs the names, and a caller that drives
    /// one needs the owner it resolves to.
    pub fn provider_names(&self) -> impl Iterator<Item = &String> {
        self.providers.keys()
    }

    /// The static model catalog a committed provider declared, in
    /// manifest order. Empty when the provider declared none or is
    /// unknown: both mean the model id stays operator-typed, and
    /// unregister drops the catalog with the plugin because the
    /// contributions go with it.
    pub fn provider_models(&self, name: &str) -> Vec<String> {
        let Some(owner) = self.providers.get(name) else {
            return Vec::new();
        };
        let Some(committed) = self.plugins.get(owner) else {
            return Vec::new();
        };
        committed
            .contributions
            .iter()
            .find(|contribution| {
                contribution.kind == ContributionKind::Provider && contribution.name == name
            })
            .map(|contribution| contribution.models.clone())
            .unwrap_or_default()
    }

    /// Owning plugin of a committed hook subscription, if any.
    pub fn hook_owner(&self, name: &str) -> Option<&PluginId> {
        self.hooks.get(name)
    }

    /// Registered class of a committed hook subscription, if any
    /// (EVE-28): resolves the owner, then reads the class from
    /// the owner's manifest. The class is authoritative
    /// provenance for host-side failure semantics; read-only,
    /// no index changes.
    pub fn hook_class(&self, name: &str) -> Option<HookClass> {
        let owner = self.hooks.get(name)?;
        let committed = self.plugins.get(owner)?;
        committed.contributions.iter().find_map(|c| match c.kind {
            ContributionKind::Hook(class) if c.name == name => Some(class),
            _ => None,
        })
    }

    /// True while the plugin holds committed contributions.
    pub fn is_registered(&self, id: &PluginId) -> bool {
        self.plugins.contains_key(id)
    }

    /// Committed plugin count (bounded metadata for tests/diagnostics).
    pub fn len(&self) -> usize {
        self.plugins.len()
    }

    pub fn is_empty(&self) -> bool {
        self.plugins.is_empty()
    }
}

/// Disposes every resource in reverse registration order, collecting (and
/// discarding, by rollback contract) individual failures: rollback must
/// itself never fail to unwind.
fn dispose_reverse(resources: &mut Vec<Box<dyn Disposable>>) {
    while let Some(resource) = resources.pop() {
        let _ = resource.dispose();
    }
}
