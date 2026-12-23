//! EVE-48 curated local catalog validation.
//!
//! A catalog is a local JSON file the operator curates by hand (see
//! `docs/community/catalog-format.md`). It is not a registry: nothing
//! serves it and nothing in it implies review or certification.
//! This crate checks the documented shape using the workspace bounded
//! JSON reader (`provider::parse_json`) and the shared identifier
//! validator (`corelib::ids::PluginId`).

use std::path::Component;

use corelib::ids::{IdError, PluginId};

/// Required `catalog_version` value.
pub const CATALOG_VERSION: u64 = 1;
/// Largest accepted plugin list.
pub const MAX_PLUGINS: usize = 256;
/// Largest accepted `version` field in bytes.
pub const MAX_VERSION_BYTES: usize = 64;
/// Largest accepted `description` field in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 1024;
/// Largest accepted path-like field in bytes.
pub const MAX_PATH_BYTES: usize = 1024;
/// Largest accepted `files` list.
pub const MAX_FILES: usize = 1024;

/// Why a catalog file was refused. Every variant names the decisive
/// fact; remote output never appears here (a catalog is local data).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    NotJson(String),
    DuplicateKey(String),
    Version { got: String },
    NoPlugins,
    TooManyPlugins { count: usize },
    DuplicateName { name: String },
    Name { name: String, reason: IdError },
    VersionField { name: String },
    Description { name: String },
    SourceKind { name: String },
    LocalPath { name: String, reason: String },
    Entry { name: String, reason: String },
    EntryNotListed { name: String, entry: String },
    Files { name: String, reason: String },
    FilePath { name: String, path: String },
    Sha256 { name: String, path: String },
}

impl core::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotJson(reason) => write!(f, "catalog is not JSON: {reason}"),
            Self::DuplicateKey(key) => write!(f, "catalog has duplicate key {key:?}"),
            Self::Version { got } => {
                write!(f, "catalog_version must be {CATALOG_VERSION}, got {got}")
            }
            Self::NoPlugins => write!(f, "catalog lists no plugins"),
            Self::TooManyPlugins { count } => {
                write!(f, "catalog lists {count} plugins, limit {MAX_PLUGINS}")
            }
            Self::DuplicateName { name } => write!(f, "duplicate plugin name {name:?}"),
            Self::Name { name, reason } => write!(f, "plugin {name:?}: bad name: {reason}"),
            Self::VersionField { name } => write!(f, "plugin {name:?}: bad version field"),
            Self::Description { name } => write!(f, "plugin {name:?}: bad description"),
            Self::SourceKind { name } => write!(f, "plugin {name:?}: unknown source kind"),
            Self::LocalPath { name, reason } => {
                write!(f, "plugin {name:?}: bad local-path: {reason}")
            }
            Self::Entry { name, reason } => write!(f, "plugin {name:?}: bad entry: {reason}"),
            Self::EntryNotListed { name, entry } => {
                write!(f, "plugin {name:?}: entry {entry:?} not listed in files")
            }
            Self::Files { name, reason } => write!(f, "plugin {name:?}: bad files: {reason}"),
            Self::FilePath { name, path } => {
                write!(f, "plugin {name:?}: bad file path {path:?}")
            }
            Self::Sha256 { name, path } => {
                write!(f, "plugin {name:?}: bad sha256 for {path:?}")
            }
        }
    }
}

impl std::error::Error for CatalogError {}

/// A validated catalog entry (provenance facts only — no trust badge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogEntry {
    pub name: String,
    pub version: String,
    pub description: String,
    pub entry: String,
}

/// A validated catalog: the entry list in file order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedCatalog {
    pub entries: Vec<CatalogEntry>,
}

fn no_dupes(value: &provider::JVal) -> Result<(), CatalogError> {
    match value {
        provider::JVal::Obj(members) => {
            let mut seen = std::collections::HashSet::new();
            for (key, _) in members {
                if !seen.insert(key) {
                    return Err(CatalogError::DuplicateKey(key.clone()));
                }
            }
            for (_, child) in members {
                no_dupes(child)?;
            }
            Ok(())
        }
        provider::JVal::Arr(items) => {
            for item in items {
                no_dupes(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn printable_capped(text: &str, cap: usize) -> bool {
    !text.is_empty() && text.len() <= cap && text.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

/// Relative `Component::Normal`-only path (mirrors the installer rule).
fn relative_normal(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err("empty or over-long path".to_string());
    }
    if std::path::Path::new(path).is_absolute() {
        return Err("path must be relative".to_string());
    }
    let mut normal = 0usize;
    for component in std::path::Path::new(path).components() {
        match component {
            Component::Normal(_) => normal += 1,
            _ => return Err("only normal segments allowed".to_string()),
        }
    }
    if normal == 0 {
        return Err("no normal segments".to_string());
    }
    Ok(())
}

fn absolute_normal(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > MAX_PATH_BYTES {
        return Err("empty or over-long path".to_string());
    }
    if !std::path::Path::new(path).is_absolute() {
        return Err("path must be absolute".to_string());
    }
    for component in std::path::Path::new(path).components() {
        match component {
            Component::RootDir | Component::Prefix(_) | Component::Normal(_) => {}
            _ => return Err("only normal segments allowed".to_string()),
        }
    }
    Ok(())
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Validates a catalog file against `docs/community/catalog-format.md`.
pub fn validate_catalog(bytes: &[u8]) -> Result<ValidatedCatalog, CatalogError> {
    let root =
        provider::parse_json(bytes).map_err(|error| CatalogError::NotJson(error.to_string()))?;
    no_dupes(&root)?;
    let version = root
        .get("catalog_version")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| CatalogError::Version {
            got: "<missing>".to_string(),
        })?;
    if version != CATALOG_VERSION {
        return Err(CatalogError::Version {
            got: version.to_string(),
        });
    }
    let plugins = root.get("plugins").ok_or(CatalogError::NoPlugins)?;
    let provider::JVal::Arr(plugins) = plugins else {
        return Err(CatalogError::NoPlugins);
    };
    if plugins.is_empty() {
        return Err(CatalogError::NoPlugins);
    }
    if plugins.len() > MAX_PLUGINS {
        return Err(CatalogError::TooManyPlugins {
            count: plugins.len(),
        });
    }
    let mut names = std::collections::HashSet::new();
    let mut entries = Vec::with_capacity(plugins.len());
    for plugin in plugins {
        let provider::JVal::Obj(_) = plugin else {
            return Err(CatalogError::Name {
                name: "<non-object>".to_string(),
                reason: IdError::Empty,
            });
        };
        let name = plugin.get("name").and_then(|v| v.as_str()).unwrap_or("");
        PluginId::new(name).map_err(|reason| CatalogError::Name {
            name: name.to_string(),
            reason,
        })?;
        if !names.insert(name.to_string()) {
            return Err(CatalogError::DuplicateName {
                name: name.to_string(),
            });
        }
        let version = plugin.get("version").and_then(|v| v.as_str()).unwrap_or("");
        if !printable_capped(version, MAX_VERSION_BYTES) {
            return Err(CatalogError::VersionField {
                name: name.to_string(),
            });
        }
        let description = plugin
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if description.len() > MAX_DESCRIPTION_BYTES
            || description
                .bytes()
                .any(|b| b == 0 || b == b'\n' || b == b'\r')
        {
            return Err(CatalogError::Description {
                name: name.to_string(),
            });
        }
        let source = plugin.get("source").ok_or(CatalogError::SourceKind {
            name: name.to_string(),
        })?;
        let kind = source.get("kind").and_then(|v| v.as_str()).unwrap_or("");
        match kind {
            "local-path" => {
                let path = source.get("path").and_then(|v| v.as_str()).unwrap_or("");
                absolute_normal(path).map_err(|reason| CatalogError::LocalPath {
                    name: name.to_string(),
                    reason,
                })?;
            }
            _ => {
                return Err(CatalogError::SourceKind {
                    name: name.to_string(),
                });
            }
        }
        let entry = plugin.get("entry").and_then(|v| v.as_str()).unwrap_or("");
        relative_normal(entry).map_err(|reason| CatalogError::Entry {
            name: name.to_string(),
            reason,
        })?;
        let files = plugin.get("files").ok_or(CatalogError::Files {
            name: name.to_string(),
            reason: "missing files".to_string(),
        })?;
        let provider::JVal::Arr(files) = files else {
            return Err(CatalogError::Files {
                name: name.to_string(),
                reason: "files must be an array".to_string(),
            });
        };
        if files.is_empty() || files.len() > MAX_FILES {
            return Err(CatalogError::Files {
                name: name.to_string(),
                reason: "files list out of bounds".to_string(),
            });
        }
        let mut listed = std::collections::HashSet::new();
        for file in files {
            let path = file.get("path").and_then(|v| v.as_str()).unwrap_or("");
            relative_normal(path).map_err(|_| CatalogError::FilePath {
                name: name.to_string(),
                path: path.to_string(),
            })?;
            listed.insert(path.to_string());
            let sha = file.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
            if !is_hex(sha, 64) {
                return Err(CatalogError::Sha256 {
                    name: name.to_string(),
                    path: path.to_string(),
                });
            }
        }
        if !listed.contains(entry) {
            return Err(CatalogError::EntryNotListed {
                name: name.to_string(),
                entry: entry.to_string(),
            });
        }
        entries.push(CatalogEntry {
            name: name.to_string(),
            version: version.to_string(),
            description: description.to_string(),
            entry: entry.to_string(),
        });
    }
    Ok(ValidatedCatalog { entries })
}
