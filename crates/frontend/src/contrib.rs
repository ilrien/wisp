//! Declarative UI contributions v0 (EVE-45): panels, status items,
//! and prompt widgets under host-owned rendering.
//!
//! A contribution is declarative content plus typed update events —
//! never a draw loop. The host validates schema, enforces per-plugin
//! item/byte budgets before display, projects every contribution into
//! each surface mode itself, and disposes contributions with their
//! owning plugin in reverse registration order. See
//! `docs/design/ui-contrib-v0.md`.

use std::collections::BTreeMap;

use corelib::ids::PluginId;

use crate::FrontendKind;

/// UI schema version. Bumped only with negotiation; v1 tags stay
/// frozen, same rule as `CONTRACT_VERSION`.
pub const UI_SCHEMA_VERSION: u32 = 1;
/// Upper bound on a spec or update body; past it the call fails
/// `QuotaExceeded` and committed state never changes.
pub const MAX_SPEC_BYTES: usize = 4096;
/// Upper bound on contributions per plugin.
pub const MAX_ITEMS_PER_PLUGIN: usize = 16;
/// Upper bound on contributions host-wide.
pub const MAX_CONTRIBUTIONS: usize = 128;
/// Upper bound on a title or badge line.
pub const MAX_TITLE_CHARS: usize = 64;

/// Contribution class. Wire tags pinned by the schema test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiKind {
    Panel,
    StatusItem,
    PromptWidget,
}

impl UiKind {
    /// Exact wire tag. A bump means a new schema version, never a
    /// silent rename.
    pub fn wire_tag(self) -> &'static str {
        match self {
            Self::Panel => "panel",
            Self::StatusItem => "status-item",
            Self::PromptWidget => "prompt-widget",
        }
    }

    /// Parses a plugin-supplied tag. Anything else is refused visibly.
    pub fn parse(tag: &str) -> Result<Self, UiError> {
        match tag {
            "panel" => Ok(Self::Panel),
            "status-item" => Ok(Self::StatusItem),
            "prompt-widget" => Ok(Self::PromptWidget),
            _ => Err(UiError::UnknownKind(tag.to_string())),
        }
    }
}

/// Validated contribution content: a short title plus a bounded body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiSpec {
    pub title: String,
    pub body: Vec<u8>,
}

/// Typed update event. `SetBadge` is a `StatusItem`-only update;
/// `SetTitle` is a `Panel`/`PromptWidget`-only update; `SetBody`
/// applies to all three. Mistyped updates fail visibly, never as
/// silent no-ops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiUpdate {
    SetBody(Vec<u8>),
    SetTitle(String),
    SetBadge(String),
}

/// One host-projected row. Plain data, no widget handles: the web
/// lays rows into its viewport, RPC serializes them into dialog
/// payloads, and every row carries its owner so cross-plugin names
/// can never collide visually.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiRow {
    pub owner: PluginId,
    pub name: String,
    pub kind: &'static str,
    pub title: String,
    pub body: Vec<u8>,
}

/// Host-owned projection of the contribution set for one surface
/// mode. Headless is explicit absence (`Null`), never an empty row
/// list that could be mistaken for "no contributions".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModeView {
    Rows(Vec<UiRow>),
    Null,
}

impl ModeView {
    /// Schema version of the projection; frontends match it exactly.
    pub fn version(&self) -> u32 {
        UI_SCHEMA_VERSION
    }
}

/// Disposal notice, emitted in disposal order (reverse commit order).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiDisposed {
    pub plugin: PluginId,
    pub name: String,
}

/// Every way the host can refuse a contribution call. Fail-visible by
/// construction: refused calls change nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiError {
    UnknownKind(String),
    /// Names follow the protocol method discipline shared with
    /// `registry.rs`: 1–128 bytes, printable ASCII minus
    /// quote/backslash.
    InvalidName {
        plugin: PluginId,
        name: String,
    },
    /// The spec breaks a named rule (title length/printability, body
    /// bytes); the rule travels with the error for log attribution.
    InvalidSpec {
        plugin: PluginId,
        name: String,
        rule: &'static str,
    },
    /// The `(plugin, name)` pair is already committed.
    DuplicateContribution {
        plugin: PluginId,
        name: String,
    },
    /// The plugin id has no committed plugin: orphaned plugins can
    /// never contribute. The host checks membership through the
    /// `is_registered` predicate supplied at construction, so this
    /// module takes no dependency on the plugin registry.
    UnknownPlugin {
        plugin: PluginId,
    },
    /// A spec, item, or host cap would be exceeded; committed state
    /// is unchanged.
    QuotaExceeded {
        what: &'static str,
        limit: usize,
    },
    /// The update class does not apply to the contribution kind.
    MistypedUpdate {
        plugin: PluginId,
        name: String,
        kind: &'static str,
        update: &'static str,
    },
    /// Update or removal for a `(plugin, name)` pair that is not
    /// committed. Orphaned updates are refused, never buffered.
    UnknownContribution {
        plugin: PluginId,
        name: String,
    },
}

impl core::fmt::Display for UiError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::UnknownKind(tag) => write!(f, "unknown UI kind {tag:?}"),
            Self::InvalidName { plugin, name } => {
                write!(f, "plugin {plugin}: invalid UI name {name:?}")
            }
            Self::InvalidSpec { plugin, name, rule } => {
                write!(f, "plugin {plugin}: UI {name:?} breaks rule: {rule}")
            }
            Self::DuplicateContribution { plugin, name } => {
                write!(f, "plugin {plugin}: duplicate UI contribution {name:?}")
            }
            Self::UnknownPlugin { plugin } => {
                write!(f, "plugin {plugin}: not registered; cannot contribute UI")
            }
            Self::QuotaExceeded { what, limit } => {
                write!(f, "UI quota exceeded: {what} past {limit}")
            }
            Self::MistypedUpdate {
                plugin,
                name,
                kind,
                update,
            } => {
                write!(
                    f,
                    "plugin {plugin}: {update} does not apply to {kind} {name:?}"
                )
            }
            Self::UnknownContribution { plugin, name } => {
                write!(f, "plugin {plugin}: unknown UI contribution {name:?}")
            }
        }
    }
}

impl std::error::Error for UiError {}

fn valid_name(name: &str) -> bool {
    // The identifier syntax, not a second copy of it: this is the same
    // rule the plugin registry enforces, and `MAX_ID_LEN` is its one
    // definition.
    corelib::ids::is_valid_id_syntax(name)
}

fn valid_title(title: &str) -> bool {
    let count = title.chars().count();
    if count == 0 || count > MAX_TITLE_CHARS {
        return false;
    }
    title.chars().all(|c| !c.is_control())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    kind: UiKind,
    spec: UiSpec,
    /// Commit sequence: disposal iterates the reverse.
    seq: u64,
}

/// Host-owned registry of declarative UI contributions.
///
/// The host checks plugin membership through the `is_registered`
/// predicate supplied at construction (a `&Registry::is_registered`
/// bound method reference in production, a test set in fixtures), so
/// this module validates ownership without depending on the plugin
/// registry crate.
pub struct UiRegistry<'a> {
    entries: BTreeMap<(PluginId, String), Entry>,
    next_seq: u64,
    is_registered: Box<dyn Fn(&PluginId) -> bool + 'a>,
}

impl<'a> core::fmt::Debug for UiRegistry<'a> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("UiRegistry")
            .field("entries", &self.entries)
            .field("next_seq", &self.next_seq)
            .field("is_registered", &"<membership predicate>")
            .finish()
    }
}

impl<'a> UiRegistry<'a> {
    pub fn new(is_registered: impl Fn(&PluginId) -> bool + 'a) -> Self {
        Self {
            entries: BTreeMap::new(),
            next_seq: 0,
            is_registered: Box::new(is_registered),
        }
    }

    /// Committed contribution count (bounded metadata for tests).
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn check_spec(plugin: &PluginId, name: &str, spec: &UiSpec) -> Result<(), UiError> {
        if !valid_title(&spec.title) {
            return Err(UiError::InvalidSpec {
                plugin: plugin.clone(),
                name: name.to_string(),
                rule: "title must be 1-64 printable chars",
            });
        }
        if spec.body.len() > MAX_SPEC_BYTES {
            return Err(UiError::QuotaExceeded {
                what: "spec body bytes",
                limit: MAX_SPEC_BYTES,
            });
        }
        Ok(())
    }

    /// Validates and commits one contribution. Every refusal leaves
    /// the committed set unchanged.
    pub fn register(
        &mut self,
        plugin: PluginId,
        name: &str,
        kind: UiKind,
        spec: UiSpec,
    ) -> Result<(), UiError> {
        if !(self.is_registered)(&plugin) {
            return Err(UiError::UnknownPlugin {
                plugin: plugin.clone(),
            });
        }
        if !valid_name(name) {
            return Err(UiError::InvalidName {
                plugin: plugin.clone(),
                name: name.to_string(),
            });
        }
        let key = (plugin.clone(), name.to_string());
        if self.entries.contains_key(&key) {
            return Err(UiError::DuplicateContribution {
                plugin,
                name: name.to_string(),
            });
        }
        Self::check_spec(&plugin, name, &spec)?;
        if self.entries.len() >= MAX_CONTRIBUTIONS {
            return Err(UiError::QuotaExceeded {
                what: "host contributions",
                limit: MAX_CONTRIBUTIONS,
            });
        }
        let owned = self
            .entries
            .keys()
            .filter(|(owner, _)| *owner == plugin)
            .count();
        if owned >= MAX_ITEMS_PER_PLUGIN {
            return Err(UiError::QuotaExceeded {
                what: "per-plugin contributions",
                limit: MAX_ITEMS_PER_PLUGIN,
            });
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.insert(key, Entry { kind, spec, seq });
        Ok(())
    }

    /// Applies one typed update. Re-runs the byte quota; the old
    /// content is kept on any refusal.
    pub fn update(
        &mut self,
        plugin: &PluginId,
        name: &str,
        update: UiUpdate,
    ) -> Result<(), UiError> {
        let key = (plugin.clone(), name.to_string());
        let entry = self.entries.get(&key).ok_or(UiError::UnknownContribution {
            plugin: plugin.clone(),
            name: name.to_string(),
        })?;
        let kind_tag = entry.kind.wire_tag();
        match (&update, entry.kind) {
            (UiUpdate::SetBadge(_), UiKind::StatusItem) => {}
            (UiUpdate::SetBadge(_), _) => {
                return Err(UiError::MistypedUpdate {
                    plugin: plugin.clone(),
                    name: name.to_string(),
                    kind: kind_tag,
                    update: "SetBadge",
                });
            }
            (UiUpdate::SetTitle(_), UiKind::StatusItem) => {
                return Err(UiError::MistypedUpdate {
                    plugin: plugin.clone(),
                    name: name.to_string(),
                    kind: kind_tag,
                    update: "SetTitle",
                });
            }
            (UiUpdate::SetTitle(_), _) => {}
            (UiUpdate::SetBody(_), _) => {}
        }
        // Validate the payload before touching committed state.
        match &update {
            UiUpdate::SetBody(body) if body.len() > MAX_SPEC_BYTES => {
                return Err(UiError::QuotaExceeded {
                    what: "update body bytes",
                    limit: MAX_SPEC_BYTES,
                });
            }
            UiUpdate::SetTitle(title) | UiUpdate::SetBadge(title) => {
                if !valid_title(title) {
                    return Err(UiError::InvalidSpec {
                        plugin: plugin.clone(),
                        name: name.to_string(),
                        rule: "title must be 1-64 printable chars",
                    });
                }
            }
            UiUpdate::SetBody(_) => {}
        }
        let entry = self.entries.get_mut(&key).expect("checked above");
        match update {
            UiUpdate::SetBody(body) => entry.spec.body = body,
            UiUpdate::SetTitle(title) | UiUpdate::SetBadge(title) => entry.spec.title = title,
        }
        Ok(())
    }

    /// Removes one contribution. Unknown pairs fail visibly.
    pub fn remove(&mut self, plugin: &PluginId, name: &str) -> Result<(), UiError> {
        let key = (plugin.clone(), name.to_string());
        if self.entries.remove(&key).is_none() {
            return Err(UiError::UnknownContribution {
                plugin: plugin.clone(),
                name: name.to_string(),
            });
        }
        Ok(())
    }

    /// Disposes every contribution owned by `plugin` in reverse
    /// commit order (mirror of `registry.rs`), each exactly once,
    /// returning one notice per entry in disposal order. Unknown
    /// plugins dispose nothing and report nothing.
    pub fn unregister_plugin(&mut self, plugin: &PluginId) -> Vec<UiDisposed> {
        let mut owned: Vec<((PluginId, String), u64)> = self
            .entries
            .iter()
            .filter(|((owner, _), _)| owner == plugin)
            .map(|(key, entry)| (key.clone(), entry.seq))
            .collect();
        owned.sort_by_key(|(_, seq)| *seq);
        owned.reverse();
        owned
            .into_iter()
            .map(|((owner, name), _)| {
                self.entries.remove(&(owner.clone(), name.clone()));
                UiDisposed {
                    plugin: owner,
                    name,
                }
            })
            .collect()
    }

    /// Host-owned projection for one frontend kind. RPC and the
    /// compatibility-only TUI tag receive rows in commit order;
    /// headless receives explicit absence. Infallible: rows project
    /// already-validated state.
    ///
    /// The TUI tag keeps its historical row projection for v2
    /// compatibility fixtures; no active renderer consumes it. Headless
    /// retains explicit absence as the frozen distinction this match
    /// encodes.
    pub fn render(&self, kind: FrontendKind) -> ModeView {
        match kind {
            FrontendKind::Headless => ModeView::Null,
            FrontendKind::Rpc | FrontendKind::Tui => {
                let mut ordered: Vec<(&(PluginId, String), &Entry)> = self.entries.iter().collect();
                ordered.sort_by_key(|(_, entry)| entry.seq);
                ModeView::Rows(
                    ordered
                        .into_iter()
                        .map(|((owner, name), entry)| UiRow {
                            owner: owner.clone(),
                            name: name.clone(),
                            kind: entry.kind.wire_tag(),
                            title: entry.spec.title.clone(),
                            body: entry.spec.body.clone(),
                        })
                        .collect(),
                )
            }
        }
    }
}
