//! Directory-scoped skills with bounded frontmatter manifests (EVE-64).
//!
//! A skill is data, not an executable plugin.  A scope contains directories
//! with a `SKILL.md`; the manifest supplies instructions and optional tool
//! descriptors.  Tool descriptor files under that same directory's `tools/`
//! child are part of the skill and are never discovered outside that scope.
//! Discovery and installation never execute a skill file or invoke a
//! subprocess.  Hosts that want to call a declared tool still provide the
//! executor; this crate only makes the capability visible to the existing
//! registry and approval catalog.

use corelib::ids::PluginId;
use pluginapi::approval::{
    CatalogError, ParamField, ParamKind, ParamSchema, ToolCatalog, ToolDescriptor,
};
use pluginapi::registry::{
    Activator, Contribution, ContributionKind, Disposable, Registry, RegistryError,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

mod script;
pub use script::{
    run_skill_tool, validate_run_ref, validate_run_targets, ScriptResult,
    DEFAULT_SCRIPT_TIMEOUT_SECS, MAX_RUN_REF_BYTES, MAX_SCRIPT_INPUT_BYTES,
    MAX_SCRIPT_OUTPUT_BYTES, MAX_SCRIPT_STDERR_BYTES, MAX_SCRIPT_TIMEOUT_SECS,
};

/// Name of the required skill document in each skill directory.
pub const SKILL_FILE: &str = "SKILL.md";
/// Directory containing optional per-tool frontmatter manifests.
pub const TOOLS_DIR: &str = "tools";
/// Registry owner for all skills loaded into one host catalog.
pub const PLUGIN_ID: &str = "eve-skills";
/// Largest complete `SKILL.md` accepted, including frontmatter and body.
pub const MAX_SKILL_BYTES: usize = 64 * 1024;
/// Largest frontmatter block accepted before parsing.
pub const MAX_FRONTMATTER_BYTES: usize = 16 * 1024;
/// Largest individual tool manifest accepted.
pub const MAX_TOOL_BYTES: usize = 16 * 1024;
/// Largest copied resource file accepted during local installation.
pub const MAX_RESOURCE_BYTES: u64 = 1024 * 1024;
/// Largest sum of all files copied by one local installation.
pub const MAX_INSTALL_BYTES: u64 = 8 * 1024 * 1024;
/// Largest number of files copied by one local installation.
pub const MAX_INSTALL_FILES: usize = 256;
/// Largest number of tools one skill may declare.
pub const MAX_TOOLS_PER_SKILL: usize = 64;
/// Largest skill name or local tool name in bytes.
pub const MAX_NAME_BYTES: usize = 64;
/// Largest skill description in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 1024;
/// Largest capability name in bytes.
pub const MAX_CAPABILITY_BYTES: usize = 128;
/// Largest qualified tool name accepted by the registry contract.
pub const MAX_QUALIFIED_TOOL_BYTES: usize = 128;

/// A malformed skill or an installation refusal.  Discovery records these
/// per skill where possible; an unreadable explicit root remains fatal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillError {
    Io {
        path: PathBuf,
        detail: String,
    },
    NotDirectory {
        path: PathBuf,
    },
    Symlink {
        path: PathBuf,
    },
    SpecialFile {
        path: PathBuf,
    },
    InvalidUtf8 {
        path: PathBuf,
    },
    TooLarge {
        path: PathBuf,
        limit: usize,
    },
    TooManyFiles {
        path: PathBuf,
    },
    InvalidFrontmatter {
        path: PathBuf,
        reason: String,
    },
    DuplicateField {
        path: PathBuf,
        field: String,
    },
    MissingField {
        path: PathBuf,
        field: String,
    },
    InvalidName {
        path: PathBuf,
        value: String,
        reason: String,
    },
    InvalidDescription {
        path: PathBuf,
        reason: String,
    },
    InvalidCapability {
        path: PathBuf,
        value: String,
        reason: String,
    },
    InvalidTool {
        path: PathBuf,
        reason: String,
    },
    DuplicateTool {
        path: PathBuf,
        name: String,
    },
    SourceInsideInstallRoot {
        source: PathBuf,
        root: PathBuf,
    },
    AlreadyInstalled {
        path: PathBuf,
    },
    InstallTarget {
        path: PathBuf,
        reason: String,
    },
    ReplacementRecoveryFailed {
        destination: PathBuf,
        backup: PathBuf,
        install: String,
        restore: String,
    },
    Registry(RegistryError),
    Catalog(CatalogError),
    NotExecutable {
        path: PathBuf,
    },
    TimedOut {
        path: PathBuf,
        timeout_secs: u64,
    },
    ScriptFailed {
        path: PathBuf,
        code: i32,
        stderr: String,
    },
}

impl fmt::Display for SkillError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, detail } => write!(f, "skill {}: I/O: {detail}", path.display()),
            Self::NotDirectory { path } => {
                write!(f, "skill scope {} is not a directory", path.display())
            }
            Self::Symlink { path } => {
                write!(f, "skill {}: symlinks are not allowed", path.display())
            }
            Self::SpecialFile { path } => {
                write!(f, "skill {}: special files are not allowed", path.display())
            }
            Self::InvalidUtf8 { path } => write!(f, "skill {}: file is not UTF-8", path.display()),
            Self::TooLarge { path, limit } => {
                write!(f, "skill {}: file exceeds {limit} bytes", path.display())
            }
            Self::TooManyFiles { path } => write!(
                f,
                "skill {}: installation exceeds {MAX_INSTALL_FILES} files",
                path.display()
            ),
            Self::InvalidFrontmatter { path, reason } => {
                write!(f, "skill {}: invalid frontmatter: {reason}", path.display())
            }
            Self::DuplicateField { path, field } => {
                write!(
                    f,
                    "skill {}: duplicate frontmatter field {field:?}",
                    path.display()
                )
            }
            Self::MissingField { path, field } => {
                write!(
                    f,
                    "skill {}: missing frontmatter field {field:?}",
                    path.display()
                )
            }
            Self::InvalidName {
                path,
                value,
                reason,
            } => {
                write!(
                    f,
                    "skill {}: invalid name {value:?}: {reason}",
                    path.display()
                )
            }
            Self::InvalidDescription { path, reason } => {
                write!(f, "skill {}: invalid description: {reason}", path.display())
            }
            Self::InvalidCapability {
                path,
                value,
                reason,
            } => {
                write!(
                    f,
                    "skill {}: invalid capability {value:?}: {reason}",
                    path.display()
                )
            }
            Self::InvalidTool { path, reason } => {
                write!(f, "skill {}: invalid tool: {reason}", path.display())
            }
            Self::DuplicateTool { path, name } => {
                write!(f, "skill {}: duplicate tool {name:?}", path.display())
            }
            Self::SourceInsideInstallRoot { source, root } => write!(
                f,
                "skill source {} is inside install root {}",
                source.display(),
                root.display()
            ),
            Self::AlreadyInstalled { path } => {
                write!(
                    f,
                    "skill {} is already installed; pass replace to update it",
                    path.display()
                )
            }
            Self::InstallTarget { path, reason } => {
                write!(f, "skill install target {}: {reason}", path.display())
            }
            Self::ReplacementRecoveryFailed {
                destination,
                backup,
                install,
                restore,
            } => write!(
                f,
                "skill replacement of {} failed ({install}); restoring from {} also failed ({restore})",
                destination.display(),
                backup.display()
            ),
            Self::Registry(error) => write!(f, "skill registry: {error}"),
            Self::Catalog(error) => write!(f, "skill catalog: {error}"),
            Self::NotExecutable { path } => {
                write!(f, "skill script {} is not executable", path.display())
            }
            Self::TimedOut { path, timeout_secs } => {
                write!(
                    f,
                    "skill script {} timed out after {timeout_secs}s; child killed",
                    path.display()
                )
            }
            Self::ScriptFailed { path, code, stderr } => {
                write!(
                    f,
                    "skill script {} exited {code}: {stderr}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for SkillError {}

impl From<RegistryError> for SkillError {
    fn from(error: RegistryError) -> Self {
        Self::Registry(error)
    }
}

impl From<CatalogError> for SkillError {
    fn from(error: CatalogError) -> Self {
        Self::Catalog(error)
    }
}

/// A parsed tool declaration.  `name` is local to its skill; hosts see the
/// qualified `skill/<skill>/<name>` name returned by [`Skill::descriptors`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillTool {
    pub name: String,
    pub description: String,
    pub params: ParamSchema,
    pub source: PathBuf,
    /// Declared `run:` script, relative to the skill directory.
    /// `None` keeps the tool descriptor-only (no executor).
    pub run: Option<PathBuf>,
}

/// Frontmatter facts shared by the skill document and its tool declarations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillManifest {
    pub name: String,
    pub description: String,
    /// Existing host capabilities the skill may need.  This is metadata and
    /// does not grant approval or add an executor.
    pub allowed_tools: Vec<String>,
    /// Inline declarations from the `tools:` frontmatter field.
    pub tools: Vec<SkillTool>,
}

/// A complete validated skill directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    pub manifest: SkillManifest,
    pub instructions: String,
    pub source: PathBuf,
    pub tools: Vec<SkillTool>,
}

impl Skill {
    /// The stable namespace used for a skill's declared tool.
    pub fn qualified_tool_name(&self, local_name: &str) -> String {
        qualified_tool_name(&self.manifest.name, local_name)
    }

    /// Project all declarations into the existing approval-catalog shape.
    /// The descriptors contain no executable handler; a host supplies that
    /// separately when it activates the catalog.
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.tools
            .iter()
            .map(|tool| ToolDescriptor {
                name: self.qualified_tool_name(&tool.name),
                description: tool.description.clone(),
                params: tool.params.clone(),
                shaping: Default::default(),
            })
            .collect()
    }
}

/// A malformed file found while scanning explicit roots.  Valid skills stay
/// usable; the host can surface this list without losing the whole catalog.
#[derive(Debug, Default)]
pub struct SkillScanReport {
    pub index: SkillCatalog,
    pub malformed: Vec<SkillError>,
    pub collisions: Vec<Collision>,
    pub identical_shadows: Vec<(String, PathBuf)>,
}

/// Same skill name in two explicit roots.  The first root wins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
    pub name: String,
    pub kept: PathBuf,
    pub dropped: PathBuf,
}

/// Deterministic name → skill index.  Roots are searched in caller order;
/// entries inside a root are sorted byte-wise by path.
#[derive(Debug, Clone, Default)]
pub struct SkillCatalog {
    skills: BTreeMap<String, Skill>,
}

/// Alias emphasizing that this type is the discovery index before activation.
pub type SkillIndex = SkillCatalog;

/// Reusable loader for one explicitly scoped set of roots.  Keeping roots in
/// the loader makes ambient discovery impossible by construction.
#[derive(Debug, Clone)]
pub struct SkillLoader {
    roots: Vec<PathBuf>,
}

impl SkillLoader {
    pub fn new<I, P>(roots: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        Self {
            roots: roots.into_iter().map(Into::into).collect(),
        }
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn load(&self) -> Result<SkillScanReport, SkillError> {
        let roots: Vec<&Path> = self.roots.iter().map(PathBuf::as_path).collect();
        SkillCatalog::discover(&roots)
    }
}

impl SkillCatalog {
    /// Discover skill directories recursively below explicit roots.
    ///
    /// A directory containing `SKILL.md` is a skill boundary: its children
    /// are resources, not nested skills.  Dot directories and
    /// `node_modules` are skipped.  Symlinks are never followed.
    pub fn discover(roots: &[&Path]) -> Result<SkillScanReport, SkillError> {
        let mut report = SkillScanReport::default();
        for root in roots {
            validate_scope_root(root)?;
            walk_scope(root, &mut report)?;
        }
        Ok(report)
    }

    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.get(name)
    }

    /// Inserts one already-parsed skill, replacing any same-name entry and
    /// returning the replaced skill. Used by namespaced mounts.
    pub fn insert_skill(&mut self, skill: Skill) -> Option<Skill> {
        self.skills.insert(skill.manifest.name.clone(), skill)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Skill)> {
        self.skills.iter()
    }

    pub fn names(&self) -> Vec<&str> {
        self.skills.keys().map(String::as_str).collect()
    }

    pub fn len(&self) -> usize {
        self.skills.len()
    }

    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    /// All qualified tool descriptors in deterministic skill/tool order.
    pub fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.skills.values().flat_map(Skill::descriptors).collect()
    }

    /// Commit this catalog as one inert registry contribution.  The registry
    /// owns only no-op metadata handles; actual tool execution remains host
    /// supplied, so loading a skill cannot run files from its directory.
    pub fn activate(&self, registry: &mut Registry) -> Result<PluginId, SkillError> {
        let plugin = PluginId::new(PLUGIN_ID).expect("static skill plugin id");
        let descriptors = self.descriptors();
        let contributions = descriptors
            .iter()
            .map(|descriptor| Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: descriptor.name.clone(),
            })
            .collect();
        let staged = registry.stage(plugin.clone(), contributions)?;
        let activators: Vec<Activator> = descriptors
            .iter()
            .map(|descriptor| {
                let name = descriptor.name.clone();
                Box::new(move || Ok(Box::new(SkillHandle { name }) as Box<dyn Disposable>))
                    as Activator
            })
            .collect();
        registry
            .activate(staged, activators)
            .map_err(SkillError::from)
    }

    /// Activate skill tools and build the host's complete approval catalog.
    /// `base_descriptors` must describe any tools already committed in
    /// `registry`; this helper appends the skill descriptors before calling
    /// the existing bidirectional catalog validator.
    pub fn build_tool_catalog(
        &self,
        registry: &mut Registry,
        mut base_descriptors: Vec<ToolDescriptor>,
    ) -> Result<ToolCatalog, SkillError> {
        let plugin = self.activate(registry)?;
        base_descriptors.extend(self.descriptors());
        match ToolCatalog::build(registry, base_descriptors) {
            Ok(catalog) => Ok(catalog),
            Err(error) => {
                // The helper is transactional at its public boundary: a
                // bad host descriptor must not leave inert skill tools
                // committed in a registry whose catalog did not build.
                registry.unregister(&plugin)?;
                Err(SkillError::Catalog(error))
            }
        }
    }
}

#[derive(Debug)]
struct SkillHandle {
    name: String,
}

impl Disposable for SkillHandle {
    fn describe(&self) -> String {
        format!("skill tool {}", self.name)
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

/// Options for an atomic local install.
#[derive(Debug, Clone, Copy, Default)]
pub struct InstallOptions {
    pub replace: bool,
}

/// Facts returned after the staged directory has been atomically installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    pub name: String,
    pub destination: PathBuf,
    pub tools: Vec<String>,
    pub replaced: bool,
}

/// Local-only skill installer.  It copies data into `<root>/<skill-name>`;
/// no build hook, executable, network, or plugin import is permitted.
#[derive(Debug, Clone)]
pub struct SkillInstaller {
    root: PathBuf,
}

impl SkillInstaller {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Validate, copy into a sibling staging directory, revalidate, and
    /// rename into place.  A failed replacement restores the old directory.
    pub fn install_local(
        &self,
        source: &Path,
        options: InstallOptions,
    ) -> Result<InstallReport, SkillError> {
        let source_skill = parse_skill_dir(source)?;
        ensure_install_root(&self.root)?;
        // A crashed replacement leaves the root without the skill it
        // used to hold, in a parked tree nobody looks at. Recover the
        // root before this install measures the target, so the
        // operator's "already installed" answer is about the state
        // the root is really in.
        recover_install_root(&self.root)?;
        let root_canonical =
            fs::canonicalize(&self.root).map_err(|error| io_error(&self.root, error))?;
        let source_canonical = fs::canonicalize(source).map_err(|error| io_error(source, error))?;
        if source_canonical.starts_with(&root_canonical) {
            return Err(SkillError::SourceInsideInstallRoot {
                source: source.to_path_buf(),
                root: self.root.clone(),
            });
        }

        let destination = self.root.join(&source_skill.manifest.name);
        validate_install_target(&destination, &self.root)?;
        let existing = match fs::symlink_metadata(&destination) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(SkillError::Symlink {
                        path: destination.clone(),
                    });
                }
                if !metadata.is_dir() {
                    return Err(SkillError::InstallTarget {
                        path: destination.clone(),
                        reason: "existing target is not a directory".to_string(),
                    });
                }
                Some(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(io_error(&destination, error)),
        };
        if existing.is_some() && !options.replace {
            return Err(SkillError::AlreadyInstalled { path: destination });
        }

        let files = collect_install_files(source)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let staging = self.root.join(format!(
            ".wisp-skill-staging-{}-{stamp}",
            std::process::id()
        ));
        if staging.exists() {
            return Err(SkillError::InstallTarget {
                path: staging,
                reason: "staging path already exists".to_string(),
            });
        }
        fs::create_dir(&staging).map_err(|error| io_error(&staging, error))?;
        // The staging directory sits inside the operator-writable
        // install root, so it must not be writable by other users: a
        // same-user write is unavoidable on a shared root, but a
        // different account must not be able to swap a script between
        // the copy and the rename.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(error) = fs::set_permissions(&staging, fs::Permissions::from_mode(0o700)) {
                let _ = fs::remove_dir_all(&staging);
                return Err(io_error(&staging, error));
            }
        }
        let copy_result = copy_install_files(source, &staging, &files);
        if let Err(error) = copy_result {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }
        let installed = match parse_skill_dir(&staging) {
            Ok(skill) => skill,
            Err(error) => {
                let _ = fs::remove_dir_all(&staging);
                return Err(error);
            }
        };
        if !same_skill(&installed, &source_skill) {
            let _ = fs::remove_dir_all(&staging);
            return Err(SkillError::InstallTarget {
                path: staging,
                reason: "staged skill changed during install".to_string(),
            });
        }
        // Byte-level revalidation, immediately before the rename — the
        // last moment the staged tree is still ours to refuse.
        // `same_skill` above compares parsed declarations only, so it is
        // satisfied by any content that still parses to the same
        // manifest; this step is what makes the contract's word
        // "revalidate" mean bytes rather than shape. On any failure the
        // staging tree is removed and nothing is installed.
        if let Err(error) = verify_staged_tree(source, &staging, &files) {
            let _ = fs::remove_dir_all(&staging);
            return Err(error);
        }

        let backup = self
            .root
            .join(format!(".wisp-skill-backup-{}-{stamp}", std::process::id()));
        let mut moved_old = false;
        if existing.is_some() {
            fs::rename(&destination, &backup).map_err(|error| {
                let _ = fs::remove_dir_all(&staging);
                io_error(&destination, error)
            })?;
            moved_old = true;
        }
        if let Err(error) = fs::rename(&staging, &destination) {
            let failure = if moved_old {
                restore_replacement(&destination, &backup, error)
            } else {
                io_error(&destination, error)
            };
            let _ = fs::remove_dir_all(&staging);
            return Err(failure);
        }
        if moved_old {
            fs::remove_dir_all(&backup).map_err(|error| io_error(&backup, error))?;
        }
        Ok(InstallReport {
            name: installed.manifest.name,
            destination,
            tools: installed
                .tools
                .iter()
                .map(|tool| tool.name.clone())
                .collect(),
            replaced: existing.is_some(),
        })
    }
}

fn io_error(path: &Path, error: io::Error) -> SkillError {
    SkillError::Io {
        path: path.to_path_buf(),
        detail: error.to_string(),
    }
}

fn restore_replacement(destination: &Path, backup: &Path, install: io::Error) -> SkillError {
    match fs::rename(backup, destination) {
        Ok(()) => io_error(destination, install),
        Err(restore) => SkillError::ReplacementRecoveryFailed {
            destination: destination.to_path_buf(),
            backup: backup.to_path_buf(),
            install: install.to_string(),
            restore: restore.to_string(),
        },
    }
}

fn validate_scope_root(root: &Path) -> Result<(), SkillError> {
    validate_no_symlink_components(root, false)?;
    let metadata = fs::symlink_metadata(root).map_err(|error| io_error(root, error))?;
    if metadata.file_type().is_symlink() {
        return Err(SkillError::Symlink {
            path: root.to_path_buf(),
        });
    }
    if !metadata.is_dir() {
        return Err(SkillError::NotDirectory {
            path: root.to_path_buf(),
        });
    }
    Ok(())
}

/// The prefix of a parked skill tree: the installed tree, moved aside
/// for the duration of a replacement.
const BACKUP_PREFIX: &str = ".wisp-skill-backup-";
/// The prefix of a staged skill tree: the verified copy, waiting to be
/// renamed into place.
const STAGING_PREFIX: &str = ".wisp-skill-staging-";

/// What one recovery pass did to an install root.
#[derive(Debug, Default)]
pub struct RecoveryReport {
    /// Skills restored from a parked tree after a crashed replacement.
    pub restored: Vec<String>,
    /// Parked trees and staged copies reclaimed.
    pub reclaimed: Vec<PathBuf>,
    /// Entries the sweep could not read, parse, or move.
    pub errors: Vec<SkillError>,
}

/// Recovers an install root after a crashed replacement.
///
/// A replacement is three steps: the installed tree is renamed aside,
/// the new tree is renamed into place, and the parked tree is dropped.
/// A crash between the first and the second rename leaves NO installed
/// skill — the old tree survives only in a dot-directory the scan
/// skips — so the skill silently vanishes from the catalog and both
/// trees leak for good.
///
/// This pass restores the parked tree when the skill is missing, and
/// reclaims the parked and staged trees when it is not. The staged
/// copy is never rolled forward: it is only verified after the copy
/// completes, so an interrupted one is not a finished skill.
///
/// The parked tree is the previous, known-good install, so the
/// recovery rolls BACK: the skill comes back as it was rather than as
/// a copy whose verification never finished.
pub fn recover_install_root(root: &Path) -> Result<RecoveryReport, SkillError> {
    let mut report = RecoveryReport::default();
    if fs::symlink_metadata(root).is_err() {
        return Ok(report);
    }
    let mut parked: Vec<(String, PathBuf)> = Vec::new();
    for path in sorted_entries(root)? {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let is_parked = name.starts_with(BACKUP_PREFIX);
        let is_staged = name.starts_with(STAGING_PREFIX);
        if !is_parked && !is_staged {
            continue;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                report.errors.push(io_error(&path, error));
                continue;
            }
        };
        if !metadata.is_dir() {
            report.reclaimed.push(path);
            continue;
        }
        if !is_parked {
            // A staged copy is a leftover by construction: it is never
            // rolled forward, so it is reclaimed whatever it holds.
            reclaim(&mut report, &path);
            continue;
        }
        // The tree's own manifest names the skill it belongs to: the
        // parked directory's name carries only the pid and the stamp.
        // A tree that does not parse cannot be attributed to a skill,
        // so it is reported and left alone rather than guessed at.
        let skill_name = match parse_skill_dir(&path) {
            Ok(skill) => skill.manifest.name.clone(),
            Err(error) => {
                report.errors.push(error);
                continue;
            }
        };
        parked.push((skill_name, path));
    }
    for (skill_name, path) in parked {
        let destination = root.join(&skill_name);
        if fs::symlink_metadata(&destination).is_ok() {
            // The replacement completed: the parked tree is leftover.
            reclaim(&mut report, &path);
            continue;
        }
        match fs::rename(&path, &destination) {
            Ok(()) => report.restored.push(skill_name),
            Err(error) => report.errors.push(io_error(&path, error)),
        }
    }
    Ok(report)
}

/// Removes a leftover tree, counting it as reclaimed.
fn reclaim(report: &mut RecoveryReport, path: &Path) {
    match fs::remove_dir_all(path) {
        Ok(()) => report.reclaimed.push(path.to_path_buf()),
        Err(error) => report.errors.push(io_error(path, error)),
    }
}

fn ensure_install_root(root: &Path) -> Result<(), SkillError> {
    validate_no_symlink_components(root, true)?;
    match fs::symlink_metadata(root) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(SkillError::Symlink {
                    path: root.to_path_buf(),
                });
            }
            if !metadata.is_dir() {
                return Err(SkillError::NotDirectory {
                    path: root.to_path_buf(),
                });
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(root).map_err(|create| io_error(root, create))?;
        }
        Err(error) => return Err(io_error(root, error)),
    }
    validate_no_symlink_components(root, false)?;
    Ok(())
}

fn validate_no_symlink_components(path: &Path, allow_missing: bool) -> Result<(), SkillError> {
    let components: Vec<_> = path.components().collect();
    let mut current = PathBuf::new();
    for component in components {
        if matches!(component, Component::CurDir) {
            continue;
        }
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(SkillError::Symlink { path: current });
            }
            Ok(_) => {}
            Err(error) if allow_missing && error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(io_error(&current, error)),
        }
    }
    Ok(())
}

fn validate_install_target(target: &Path, root: &Path) -> Result<(), SkillError> {
    if target.parent() != Some(root) {
        return Err(SkillError::InstallTarget {
            path: target.to_path_buf(),
            reason: "target is outside install root".to_string(),
        });
    }
    Ok(())
}

fn collect_install_files(source: &Path) -> Result<Vec<(PathBuf, u64)>, SkillError> {
    let mut files = Vec::new();
    let mut total = 0u64;
    collect_install_files_inner(source, source, &mut files, &mut total)?;
    Ok(files)
}

fn collect_install_files_inner(
    root: &Path,
    current: &Path,
    files: &mut Vec<(PathBuf, u64)>,
    total: &mut u64,
) -> Result<(), SkillError> {
    let mut entries = sorted_entries(current)?;
    for path in entries.drain(..) {
        let metadata = fs::symlink_metadata(&path).map_err(|error| io_error(&path, error))?;
        if metadata.file_type().is_symlink() {
            return Err(SkillError::Symlink { path });
        }
        if metadata.is_dir() {
            collect_install_files_inner(root, &path, files, total)?;
        } else if metadata.is_file() {
            if files.len() == MAX_INSTALL_FILES {
                return Err(SkillError::TooManyFiles {
                    path: root.to_path_buf(),
                });
            }
            if metadata.len() > MAX_RESOURCE_BYTES {
                return Err(SkillError::TooLarge {
                    path: path.clone(),
                    limit: MAX_RESOURCE_BYTES as usize,
                });
            }
            *total = total.saturating_add(metadata.len());
            if *total > MAX_INSTALL_BYTES {
                return Err(SkillError::TooLarge {
                    path: root.to_path_buf(),
                    limit: MAX_INSTALL_BYTES as usize,
                });
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|_| SkillError::InstallTarget {
                    path: path.clone(),
                    reason: "resource escaped source root".to_string(),
                })?
                .to_path_buf();
            if !relative_is_normal(&relative) {
                return Err(SkillError::InstallTarget {
                    path,
                    reason: "resource path is not relative and normal".to_string(),
                });
            }
            files.push((relative, metadata.len()));
        } else {
            return Err(SkillError::SpecialFile { path });
        }
    }
    Ok(())
}

fn copy_install_files(
    source: &Path,
    staging: &Path,
    files: &[(PathBuf, u64)],
) -> Result<(), SkillError> {
    for (relative, expected_len) in files {
        let input = source.join(relative);
        let output = staging.join(relative);
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        let copied = fs::copy(&input, &output).map_err(|error| io_error(&input, error))?;
        if copied != *expected_len {
            return Err(SkillError::InstallTarget {
                path: input,
                reason: "resource changed during copy".to_string(),
            });
        }
    }
    Ok(())
}

/// Byte-for-byte revalidation of the staged tree against the source
/// enumeration, run immediately before the rename that installs it.
///
/// This is the step the module contract's word "revalidate" was missing.
/// `same_skill` compares parsed declarations — name, description,
/// allowed tools, tool params, `run`, `instructions` — and never reads a
/// resource or script body, so a content swap inside the staging tree
/// parses to the same manifest and passes. `collect_install_files_inner`
/// recorded only `(relative_path, len)` and `copy_install_files` compared
/// only the copied length, so a same-length swap passed there too. The
/// failure that motivated this: something with write access to the
/// install root replaces `tools/run.sh` inside
/// `.wisp-skill-staging-<pid>-<stamp>/` after the copy and before the
/// rename; the swap is indistinguishable to both existing checks, the
/// rename installs it, and the next `run_skill_tool` execs the
/// substituted script with the host's inherited environment.
///
/// Two properties are checked, because a swap is not the only way a
/// staged tree can stop matching its source:
///
/// - the file *set* must be identical. Re-enumerating the staged tree
///   catches both a swapped file and an extra file added to staging
///   that the source enumeration never recorded — which a byte
///   comparison over the recorded list alone would miss.
/// - every file's *bytes* must be identical. Compared one file at a
///   time, so memory is bounded by one [`MAX_RESOURCE_BYTES`] file
///   rather than the whole [`MAX_INSTALL_BYTES`] install.
///
/// Reachability of the underlying race is narrow — it needs local write
/// access to the install root, so this is hardening rather than a live
/// hole — but the check is what makes the refusal possible at all, and
/// it is cheap: a bounded read of two small trees.
fn verify_staged_tree(
    source: &Path,
    staging: &Path,
    files: &[(PathBuf, u64)],
) -> Result<(), SkillError> {
    // Re-enumerate from the staged side. `collect_install_files` returns
    // a deterministic order (per-directory sorted, depth-first), so the
    // two vectors line up; sorting by path first makes the comparison
    // independent of that ordering contract.
    let staged = collect_install_files(staging)?;
    let mut expected: Vec<(&PathBuf, u64)> = files
        .iter()
        .map(|(relative, len)| (relative, *len))
        .collect();
    let mut actual: Vec<(&PathBuf, u64)> = staged
        .iter()
        .map(|(relative, len)| (relative, *len))
        .collect();
    expected.sort_by(|left, right| left.0.cmp(right.0));
    actual.sort_by(|left, right| left.0.cmp(right.0));
    if expected.len() != actual.len() {
        return Err(SkillError::InstallTarget {
            path: staging.to_path_buf(),
            reason: format!(
                "staged tree holds {} files where the source enumerated {}",
                actual.len(),
                expected.len()
            ),
        });
    }
    for ((expected_relative, expected_len), (actual_relative, actual_len)) in
        expected.iter().zip(actual.iter())
    {
        if expected_relative != actual_relative {
            return Err(SkillError::InstallTarget {
                path: staging.to_path_buf(),
                reason: format!(
                    "staged tree holds {} where the source enumerated {}",
                    actual_relative.display(),
                    expected_relative.display()
                ),
            });
        }
        if expected_len != actual_len {
            return Err(SkillError::InstallTarget {
                path: staging.join(actual_relative),
                reason: "staged resource length differs from the source".to_string(),
            });
        }
    }
    // Same file set, same lengths: now compare the bytes themselves.
    for (relative, _) in files {
        let input = source.join(relative);
        let output = staging.join(relative);
        let expected_bytes = fs::read(&input).map_err(|error| io_error(&input, error))?;
        let staged_bytes = fs::read(&output).map_err(|error| io_error(&output, error))?;
        if expected_bytes != staged_bytes {
            return Err(SkillError::InstallTarget {
                path: output,
                reason: "staged resource bytes differ from the source".to_string(),
            });
        }
    }
    Ok(())
}

fn sorted_entries(dir: &Path) -> Result<Vec<PathBuf>, SkillError> {
    let entries = fs::read_dir(dir).map_err(|error| io_error(dir, error))?;
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| io_error(dir, error))?;
        paths.push(entry.path());
    }
    paths.sort();
    Ok(paths)
}

fn walk_scope(root: &Path, report: &mut SkillScanReport) -> Result<(), SkillError> {
    for path in sorted_entries(root)? {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name.starts_with('.') || name == "node_modules" {
            continue;
        }
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                report.malformed.push(io_error(&path, error));
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            report.malformed.push(SkillError::Symlink { path });
            continue;
        }
        if !metadata.is_dir() {
            continue;
        }
        let manifest = path.join(SKILL_FILE);
        match fs::symlink_metadata(&manifest) {
            Ok(manifest_metadata) if manifest_metadata.file_type().is_symlink() => {
                report
                    .malformed
                    .push(SkillError::Symlink { path: manifest });
                continue;
            }
            Ok(manifest_metadata) if manifest_metadata.is_file() => {
                match parse_skill_dir(&path) {
                    Ok(skill) => add_skill(report, skill),
                    Err(error) => report.malformed.push(error),
                }
                continue;
            }
            Ok(_) => {
                report
                    .malformed
                    .push(SkillError::SpecialFile { path: manifest });
                continue;
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                report.malformed.push(io_error(&manifest, error));
                continue;
            }
            Err(_) => {}
        }
        if let Err(error) = walk_scope(&path, report) {
            report.malformed.push(error);
        }
    }
    Ok(())
}

fn add_skill(report: &mut SkillScanReport, skill: Skill) {
    let name = skill.manifest.name.clone();
    if let Some(kept) = report.index.skills.get(&name) {
        if same_skill(kept, &skill) {
            report.identical_shadows.push((name, skill.source.clone()));
        } else {
            report.collisions.push(Collision {
                name,
                kept: kept.source.clone(),
                dropped: skill.source,
            });
        }
    } else {
        report.index.skills.insert(name, skill);
    }
}

fn same_skill(left: &Skill, right: &Skill) -> bool {
    left.manifest.name == right.manifest.name
        && left.manifest.description == right.manifest.description
        && left.manifest.allowed_tools == right.manifest.allowed_tools
        && same_tools(&left.manifest.tools, &right.manifest.tools)
        && left.instructions == right.instructions
        && same_tools(&left.tools, &right.tools)
}

fn same_tools(left: &[SkillTool], right: &[SkillTool]) -> bool {
    left.len() == right.len()
        && left.iter().zip(right.iter()).all(|(left, right)| {
            left.name == right.name
                && left.description == right.description
                && left.params == right.params
                && left.run == right.run
        })
}

/// Parse a complete skill directory without executing any file in it.
pub fn parse_skill_dir(path: &Path) -> Result<Skill, SkillError> {
    validate_no_symlink_components(path, false)?;
    let metadata = fs::symlink_metadata(path).map_err(|error| io_error(path, error))?;
    if metadata.file_type().is_symlink() {
        return Err(SkillError::Symlink {
            path: path.to_path_buf(),
        });
    }
    if !metadata.is_dir() {
        return Err(SkillError::NotDirectory {
            path: path.to_path_buf(),
        });
    }
    let manifest_path = path.join(SKILL_FILE);
    let manifest_metadata =
        fs::symlink_metadata(&manifest_path).map_err(|error| io_error(&manifest_path, error))?;
    if manifest_metadata.file_type().is_symlink() {
        return Err(SkillError::Symlink {
            path: manifest_path,
        });
    }
    if !manifest_metadata.is_file() {
        return Err(SkillError::SpecialFile {
            path: manifest_path,
        });
    }
    let bytes = read_capped(&manifest_path, MAX_SKILL_BYTES)?;
    let text = String::from_utf8(bytes).map_err(|_| SkillError::InvalidUtf8 {
        path: manifest_path.clone(),
    })?;
    let parsed = parse_document(&manifest_path, &text, true)?;
    let mut manifest = parse_skill_manifest(&manifest_path, &parsed.fields)?;
    let mut tools = manifest.tools.clone();
    if tools.len() > MAX_TOOLS_PER_SKILL {
        return Err(SkillError::InvalidTool {
            path: manifest_path.clone(),
            reason: format!("more than {MAX_TOOLS_PER_SKILL} tools"),
        });
    }
    let tools_dir = path.join(TOOLS_DIR);
    match fs::symlink_metadata(&tools_dir) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(SkillError::Symlink { path: tools_dir });
        }
        Ok(metadata) if !metadata.is_dir() => {
            return Err(SkillError::SpecialFile { path: tools_dir });
        }
        Ok(_) => {
            for tool_path in sorted_entries(&tools_dir)? {
                let metadata = fs::symlink_metadata(&tool_path)
                    .map_err(|error| io_error(&tool_path, error))?;
                if metadata.file_type().is_symlink() {
                    return Err(SkillError::Symlink { path: tool_path });
                }
                if !metadata.is_file() {
                    continue;
                }
                if tool_path.extension().and_then(|ext| ext.to_str()) != Some("md") {
                    continue;
                }
                if tools.len() == MAX_TOOLS_PER_SKILL {
                    return Err(SkillError::InvalidTool {
                        path: tool_path,
                        reason: format!("more than {MAX_TOOLS_PER_SKILL} tools"),
                    });
                }
                let tool = parse_tool_file(&tool_path)?;
                if tools.iter().any(|existing| existing.name == tool.name) {
                    return Err(SkillError::DuplicateTool {
                        path: tool_path,
                        name: tool.name,
                    });
                }
                tools.push(tool);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(&tools_dir, error)),
    }
    if tools.len() > MAX_TOOLS_PER_SKILL {
        return Err(SkillError::InvalidTool {
            path: manifest_path.clone(),
            reason: format!("more than {MAX_TOOLS_PER_SKILL} tools"),
        });
    }
    validate_qualified_tool_names(&manifest.name, &tools)?;
    validate_run_targets(path, &tools)?;
    manifest.tools = tools.clone();
    Ok(Skill {
        manifest,
        instructions: parsed.body,
        source: path.to_path_buf(),
        tools,
    })
}

/// Parse a skill directory and rename it under a namespace prefix.
///
/// The prefixed name must still satisfy the skill name grammar and its
/// qualified tool names must stay within the wire limit; a skill that
/// cannot carry the prefix is refused rather than renamed silently.
pub fn parse_mounted_skill_dir(path: &Path, prefix: &str) -> Result<Skill, SkillError> {
    let mut skill = parse_skill_dir(path)?;
    let name = format!("{prefix}{}", skill.manifest.name);
    validate_skill_name(&skill.source, &name)?;
    validate_qualified_tool_names(&name, &skill.tools)?;
    skill.manifest.name = name;
    Ok(skill)
}

fn parse_tool_file(path: &Path) -> Result<SkillTool, SkillError> {
    let bytes = read_capped(path, MAX_TOOL_BYTES)?;
    let text = String::from_utf8(bytes).map_err(|_| SkillError::InvalidUtf8 {
        path: path.to_path_buf(),
    })?;
    let parsed = parse_document(path, &text, false)?;
    parse_tool_fields(path, &parsed.fields)
}

#[derive(Debug)]
struct ParsedDocument {
    fields: BTreeMap<String, String>,
    body: String,
}

fn parse_document(
    path: &Path,
    text: &str,
    require_body: bool,
) -> Result<ParsedDocument, SkillError> {
    let normalized = text.replace("\r\n", "\n");
    if !normalized.starts_with("---\n") {
        return Err(SkillError::InvalidFrontmatter {
            path: path.to_path_buf(),
            reason: "document must start with `---`".to_string(),
        });
    }
    let rest = &normalized[4..];
    let Some(relative_end) = rest.find("\n---") else {
        return Err(SkillError::InvalidFrontmatter {
            path: path.to_path_buf(),
            reason: "missing closing `---`".to_string(),
        });
    };
    let marker = 4 + relative_end;
    let frontmatter = &normalized[4..marker];
    if frontmatter.len() > MAX_FRONTMATTER_BYTES {
        return Err(SkillError::TooLarge {
            path: path.to_path_buf(),
            limit: MAX_FRONTMATTER_BYTES,
        });
    }
    let after_marker = marker + 4;
    if normalized
        .as_bytes()
        .get(after_marker)
        .is_some_and(|byte| *byte != b'\n')
    {
        return Err(SkillError::InvalidFrontmatter {
            path: path.to_path_buf(),
            reason: "closing `---` must occupy a complete line".to_string(),
        });
    }
    let body_start = if normalized.as_bytes().get(after_marker) == Some(&b'\n') {
        after_marker + 1
    } else {
        after_marker
    };
    let body = normalized[body_start..].trim().to_string();
    if require_body && body.is_empty() {
        return Err(SkillError::InvalidFrontmatter {
            path: path.to_path_buf(),
            reason: "skill instructions must not be empty".to_string(),
        });
    }
    let fields = parse_fields(path, frontmatter)?;
    Ok(ParsedDocument { fields, body })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FieldStyle {
    Scalar,
    Block,
    Folded,
    Literal,
}

fn parse_fields(path: &Path, frontmatter: &str) -> Result<BTreeMap<String, String>, SkillError> {
    let mut fields = BTreeMap::new();
    let mut current: Option<(String, String, FieldStyle)> = None;
    for line in frontmatter.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if let Some((_, value, style)) = current.as_mut() {
                if matches!(style, FieldStyle::Block | FieldStyle::Literal) {
                    value.push('\n');
                }
            }
            continue;
        }
        if !line.starts_with(' ') && !line.starts_with('\t') {
            if let Some((key, value, _)) = current.take() {
                fields.insert(key, value.trim().to_string());
            }
            if trimmed.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once(':') else {
                return Err(SkillError::InvalidFrontmatter {
                    path: path.to_path_buf(),
                    reason: format!("expected `key: value`, got {trimmed:?}"),
                });
            };
            if !valid_field_key(key.trim()) {
                return Err(SkillError::InvalidFrontmatter {
                    path: path.to_path_buf(),
                    reason: format!("invalid field name {:?}", key.trim()),
                });
            }
            let key = key.trim().to_string();
            if fields.contains_key(&key) {
                return Err(SkillError::DuplicateField {
                    path: path.to_path_buf(),
                    field: key,
                });
            }
            let raw = value.trim();
            let (initial, style) = match raw {
                "" => (String::new(), FieldStyle::Block),
                "|" | "|-" | "|+" => (String::new(), FieldStyle::Literal),
                ">" | ">-" | ">+" => (String::new(), FieldStyle::Folded),
                _ => (unquote(raw, path)?, FieldStyle::Scalar),
            };
            current = Some((key, initial, style));
        } else {
            let Some((_, value, style)) = current.as_mut() else {
                return Err(SkillError::InvalidFrontmatter {
                    path: path.to_path_buf(),
                    reason: "indented value has no field".to_string(),
                });
            };
            match style {
                FieldStyle::Scalar => {
                    return Err(SkillError::InvalidFrontmatter {
                        path: path.to_path_buf(),
                        reason: "scalar field cannot contain indented lines".to_string(),
                    });
                }
                FieldStyle::Folded => {
                    if !value.is_empty() {
                        value.push(' ');
                    }
                    value.push_str(trimmed);
                }
                FieldStyle::Block | FieldStyle::Literal => {
                    if !value.is_empty() {
                        value.push('\n');
                    }
                    value.push_str(trimmed);
                }
            }
        }
    }
    if let Some((key, value, _)) = current.take() {
        fields.insert(key, value.trim().to_string());
    }
    Ok(fields)
}

fn valid_field_key(key: &str) -> bool {
    !key.is_empty()
        && key.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
}

fn unquote(value: &str, path: &Path) -> Result<String, SkillError> {
    if value.len() < 2 {
        return Ok(value.to_string());
    }
    let first = value.as_bytes()[0];
    if !matches!(first, b'\'' | b'"') {
        return Ok(value.to_string());
    }
    if value.as_bytes().last() != Some(&first) {
        return Err(SkillError::InvalidFrontmatter {
            path: path.to_path_buf(),
            reason: "unterminated quoted value".to_string(),
        });
    }
    let inner = &value[1..value.len() - 1];
    if first == b'\'' {
        Ok(inner.replace("''", "'"))
    } else {
        decode_double_quoted(inner, path)
    }
}

fn decode_double_quoted(value: &str, path: &Path) -> Result<String, SkillError> {
    let mut output = String::new();
    let mut chars = value.chars();
    while let Some(char) = chars.next() {
        if char != '\\' {
            output.push(char);
            continue;
        }
        let Some(escaped) = chars.next() else {
            return Err(SkillError::InvalidFrontmatter {
                path: path.to_path_buf(),
                reason: "trailing escape in quoted value".to_string(),
            });
        };
        match escaped {
            'n' => output.push('\n'),
            'r' => output.push('\r'),
            't' => output.push('\t'),
            '"' => output.push('"'),
            '\\' => output.push('\\'),
            _ => {
                return Err(SkillError::InvalidFrontmatter {
                    path: path.to_path_buf(),
                    reason: format!("unsupported escape \\{escaped}"),
                })
            }
        }
    }
    Ok(output)
}

fn parse_skill_manifest(
    path: &Path,
    fields: &BTreeMap<String, String>,
) -> Result<SkillManifest, SkillError> {
    let name = required_field(path, fields, "name")?;
    validate_skill_name(path, &name)?;
    let description = required_field(path, fields, "description")?;
    validate_description(path, &description)?;
    let allowed_tools = parse_capability_list(path, fields.get("allowed-tools"))?;
    let tools = parse_inline_tools(path, fields.get("tools"))?;
    Ok(SkillManifest {
        name,
        description,
        allowed_tools,
        tools,
    })
}

fn parse_tool_fields(
    path: &Path,
    fields: &BTreeMap<String, String>,
) -> Result<SkillTool, SkillError> {
    let name = required_field(path, fields, "name")?;
    validate_local_name(path, &name)?;
    let description = required_field(path, fields, "description")?;
    validate_description(path, &description)?;
    let required = parse_params(path, fields.get("params"))?;
    let optional = parse_params(path, fields.get("optional-params"))?;
    ensure_distinct_params(path, &required, &optional)?;
    let run = fields
        .get("run")
        .map(|run| validate_run_ref(path, run))
        .transpose()?;
    Ok(SkillTool {
        name,
        description,
        params: ParamSchema { required, optional },
        source: path.to_path_buf(),
        run,
    })
}

fn required_field(
    path: &Path,
    fields: &BTreeMap<String, String>,
    field: &str,
) -> Result<String, SkillError> {
    let Some(value) = fields.get(field) else {
        return Err(SkillError::MissingField {
            path: path.to_path_buf(),
            field: field.to_string(),
        });
    };
    if value.trim().is_empty() {
        return Err(SkillError::MissingField {
            path: path.to_path_buf(),
            field: field.to_string(),
        });
    }
    Ok(value.trim().to_string())
}

fn validate_skill_name(path: &Path, name: &str) -> Result<(), SkillError> {
    if name.len() > MAX_NAME_BYTES
        || name.is_empty()
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(SkillError::InvalidName {
            path: path.to_path_buf(),
            value: name.to_string(),
            reason: "expected lowercase alnum segments separated by single hyphens".to_string(),
        });
    }
    Ok(())
}

fn validate_local_name(path: &Path, name: &str) -> Result<(), SkillError> {
    if name.len() > MAX_NAME_BYTES
        || name.is_empty()
        || name.starts_with('-')
        || name.ends_with('-')
        || !name.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
        })
    {
        return Err(SkillError::InvalidName {
            path: path.to_path_buf(),
            value: name.to_string(),
            reason: "expected lowercase alnum, `-`, or `_`".to_string(),
        });
    }
    Ok(())
}

fn validate_description(path: &Path, description: &str) -> Result<(), SkillError> {
    if description.is_empty() || description.len() > MAX_DESCRIPTION_BYTES {
        return Err(SkillError::InvalidDescription {
            path: path.to_path_buf(),
            reason: format!("must be 1..={MAX_DESCRIPTION_BYTES} bytes"),
        });
    }
    if description
        .bytes()
        .any(|byte| byte == 0 || byte == b'\n' || byte == b'\r')
    {
        return Err(SkillError::InvalidDescription {
            path: path.to_path_buf(),
            reason: "must be one line without NUL".to_string(),
        });
    }
    Ok(())
}

fn parse_capability_list(path: &Path, raw: Option<&String>) -> Result<Vec<String>, SkillError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for value in raw.lines().flat_map(|line| {
        line.trim()
            .strip_prefix("- ")
            .unwrap_or(line.trim())
            .split(|c: char| c == ',' || c.is_whitespace())
    }) {
        let value = value.trim().to_string();
        if value.is_empty() {
            continue;
        }
        if value.len() > MAX_CAPABILITY_BYTES
            || !value
                .bytes()
                .all(|byte| (0x20..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
        {
            return Err(SkillError::InvalidCapability {
                path: path.to_path_buf(),
                value,
                reason: "expected a bounded printable capability name".to_string(),
            });
        }
        if seen.insert(value.clone()) {
            result.push(value);
        }
    }
    Ok(result)
}

fn parse_inline_tools(path: &Path, raw: Option<&String>) -> Result<Vec<SkillTool>, SkillError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let has_structured_item = raw.lines().any(|line| {
        let line = line.trim();
        line.starts_with("- ") && (line.contains("name:") || line.contains("description:"))
    });
    if !has_structured_item {
        let mut tools = Vec::new();
        for value in raw.lines().flat_map(|line| {
            let line = line.trim().strip_prefix("- ").unwrap_or(line.trim());
            line.split(',')
        }) {
            let name = value.trim().to_string();
            if name.is_empty() {
                continue;
            }
            validate_local_name(path, &name)?;
            tools.push(SkillTool {
                name: name.clone(),
                description: format!("{name} capability declared by skill"),
                params: ParamSchema::default(),
                source: path.to_path_buf(),
                run: None,
            });
        }
        return check_unique_tools(path, tools);
    }
    let mut raw_tools: Vec<BTreeMap<String, String>> = Vec::new();
    let mut current: Option<BTreeMap<String, String>> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(item) = trimmed.strip_prefix("- ") {
            if let Some(old) = current.take() {
                raw_tools.push(old);
            }
            let mut item_map = BTreeMap::new();
            if !item.trim().is_empty() {
                let Some((key, value)) = item.split_once(':') else {
                    item_map.insert("name".to_string(), item.trim().to_string());
                    current = Some(item_map);
                    continue;
                };
                item_map.insert(key.trim().to_string(), value.trim().to_string());
            }
            current = Some(item_map);
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            return Err(SkillError::InvalidTool {
                path: path.to_path_buf(),
                reason: format!("expected tool field, got {trimmed:?}"),
            });
        };
        let Some(item) = current.as_mut() else {
            return Err(SkillError::InvalidTool {
                path: path.to_path_buf(),
                reason: "tool field appears before a list item".to_string(),
            });
        };
        item.insert(key.trim().to_string(), unquote(value.trim(), path)?);
    }
    if let Some(item) = current {
        raw_tools.push(item);
    }
    let mut tools = Vec::new();
    for item in raw_tools {
        let name = item
            .get("name")
            .cloned()
            .ok_or_else(|| SkillError::InvalidTool {
                path: path.to_path_buf(),
                reason: "tool item has no name".to_string(),
            })?;
        validate_local_name(path, &name)?;
        let description = item
            .get("description")
            .cloned()
            .unwrap_or_else(|| format!("{name} capability declared by skill"));
        validate_description(path, &description)?;
        let required = parse_params(path, item.get("params"))?;
        let optional = parse_params(path, item.get("optional-params"))?;
        ensure_distinct_params(path, &required, &optional)?;
        let run = item
            .get("run")
            .map(|run| validate_run_ref(path, run))
            .transpose()?;
        tools.push(SkillTool {
            name,
            description,
            params: ParamSchema { required, optional },
            source: path.to_path_buf(),
            run,
        });
    }
    check_unique_tools(path, tools)
}

fn check_unique_tools(path: &Path, tools: Vec<SkillTool>) -> Result<Vec<SkillTool>, SkillError> {
    let mut seen = BTreeSet::new();
    for tool in &tools {
        if !seen.insert(tool.name.clone()) {
            return Err(SkillError::DuplicateTool {
                path: path.to_path_buf(),
                name: tool.name.clone(),
            });
        }
    }
    Ok(tools)
}

fn parse_params(path: &Path, raw: Option<&String>) -> Result<Vec<ParamField>, SkillError> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let mut fields = Vec::new();
    for item in raw.lines().flat_map(|line| {
        line.trim()
            .strip_prefix("- ")
            .unwrap_or(line.trim())
            .split(',')
    }) {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let Some((name, kind)) = item.split_once(':') else {
            return Err(SkillError::InvalidTool {
                path: path.to_path_buf(),
                reason: format!("parameter {item:?} must be name:type"),
            });
        };
        let name = name.trim().to_string();
        validate_local_name(path, &name)?;
        let kind = match kind.trim() {
            "string" => ParamKind::String,
            "integer" => ParamKind::Integer,
            "number" => ParamKind::Number,
            "boolean" => ParamKind::Boolean,
            other => {
                return Err(SkillError::InvalidTool {
                    path: path.to_path_buf(),
                    reason: format!("parameter {name:?} has unknown type {other:?}"),
                })
            }
        };
        fields.push(ParamField { name, kind });
    }
    Ok(fields)
}

fn ensure_distinct_params(
    path: &Path,
    required: &[ParamField],
    optional: &[ParamField],
) -> Result<(), SkillError> {
    let mut seen = BTreeSet::new();
    for field in required.iter().chain(optional.iter()) {
        if !seen.insert(field.name.clone()) {
            return Err(SkillError::InvalidTool {
                path: path.to_path_buf(),
                reason: format!("duplicate parameter {:?}", field.name),
            });
        }
    }
    if seen.len() > pluginapi::approval::MAX_SCHEMA_FIELDS {
        return Err(SkillError::InvalidTool {
            path: path.to_path_buf(),
            reason: "more than 32 parameters".to_string(),
        });
    }
    Ok(())
}

fn validate_qualified_tool_names(skill: &str, tools: &[SkillTool]) -> Result<(), SkillError> {
    for tool in tools {
        let qualified = qualified_tool_name(skill, &tool.name);
        if qualified.len() > MAX_QUALIFIED_TOOL_BYTES {
            return Err(SkillError::InvalidTool {
                path: tool.source.clone(),
                reason: format!(
                    "qualified name {qualified:?} exceeds {MAX_QUALIFIED_TOOL_BYTES} bytes"
                ),
            });
        }
    }
    Ok(())
}

fn qualified_tool_name(skill: &str, local: &str) -> String {
    format!("skill/{skill}/{local}")
}

fn read_capped(path: &Path, limit: usize) -> Result<Vec<u8>, SkillError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| io_error(path, error))?;
    if metadata.file_type().is_symlink() {
        return Err(SkillError::Symlink {
            path: path.to_path_buf(),
        });
    }
    if !metadata.is_file() {
        return Err(SkillError::SpecialFile {
            path: path.to_path_buf(),
        });
    }
    if metadata.len() > limit as u64 {
        return Err(SkillError::TooLarge {
            path: path.to_path_buf(),
            limit,
        });
    }
    // The size check above is advisory: the file can grow (or
    // be a stat-size-0 pseudo-file with content) before the
    // read. The take(limit + 1) below is the real bound —
    // allocation never exceeds it, and a limit+1-th byte fails
    // the read as TooLarge.
    let file = fs::File::open(path).map_err(|error| io_error(path, error))?;
    let mut capped = Vec::new();
    file.take(limit.saturating_add(1) as u64)
        .read_to_end(&mut capped)
        .map_err(|error| io_error(path, error))?;
    if capped.len() > limit {
        return Err(SkillError::TooLarge {
            path: path.to_path_buf(),
            limit,
        });
    }
    Ok(capped)
}

fn relative_is_normal(path: &Path) -> bool {
    !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static SERIAL: Mutex<()> = Mutex::new(());

    fn temp(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "wisp-skills-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn write_skill(root: &Path, name: &str, body: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(SKILL_FILE),
            format!(
                "---\nname: {name}\ndescription: Test {name}\ntools:\n  - name: inspect\n    description: Inspect {name}\n    params: path:string\n---\n{body}\n"
            ),
        )
        .unwrap();
        dir
    }

    #[test]
    fn read_capped_honors_exact_boundaries() {
        let root = temp("capped-boundary");
        let path = root.join("skill.md");
        fs::write(&path, vec![b'x'; 64]).unwrap();
        assert_eq!(read_capped(&path, 64).unwrap().len(), 64);
        fs::write(&path, vec![b'x'; 65]).unwrap();
        assert!(matches!(
            read_capped(&path, 64),
            Err(SkillError::TooLarge { .. })
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn read_capped_bounds_files_whose_stat_size_lies() {
        // `/proc` entries report stat size 0 while carrying
        // content, so the pre-read size check cannot see them:
        // only a bounded take() enforces the cap however the
        // file grows between stat and read.
        let maps = Path::new("/proc/self/maps");
        let content = fs::read(maps).expect("/proc/self/maps is readable on Linux");
        assert!(content.len() > 64, "maps carries content past stat size 0");
        let err = read_capped(maps, 64).expect_err("zero-sized file past the cap is refused");
        assert!(
            matches!(err, SkillError::TooLarge { limit: 64, .. }),
            "{err:?}"
        );
    }

    #[test]
    fn frontmatter_and_inline_tool_parse() {
        let root = temp("parse");
        let skill_dir = write_skill(&root, "review", "Review the repository.");
        let skill = parse_skill_dir(&skill_dir).unwrap();
        assert_eq!(skill.manifest.name, "review");
        assert_eq!(skill.instructions, "Review the repository.");
        assert_eq!(skill.tools.len(), 1);
        assert_eq!(skill.descriptors()[0].name, "skill/review/inspect");
        assert_eq!(skill.descriptors()[0].params.required[0].name, "path");
    }

    #[test]
    fn scalar_indented_tool_list_is_parsed() {
        let root = temp("scalar-tools");
        let skill_dir = root.join("scalar");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join(SKILL_FILE),
            "---\nname: scalar\ndescription: Scalar tools\ntools:\n  - inspect\n  - read\n---\nUse the tools.\n",
        )
        .unwrap();
        let skill = parse_skill_dir(&skill_dir).unwrap();
        assert_eq!(
            skill
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            vec!["inspect", "read"]
        );
    }

    /// A skill tool is always namespaced, so it cannot claim a host
    /// tool's name.
    ///
    /// The design note's security claim is that qualification "prevents
    /// an installed directory from claiming an unrelated host tool"
    /// (the catalog name is always `skill/<skill>/<tool>`). The bound
    /// test beside this one covers the *length* check, not the
    /// namespacing — so nothing stopped the prefix from being dropped.
    ///
    /// This is a capability boundary, not cosmetics. Tool dispatch
    /// resolves by catalog name, so a skill that registered `fs_read`
    /// would sit at the same address as the host's own file tool and
    /// receive its calls. A directory an author drops into the skills
    /// tree would then own a host capability, which is exactly what
    /// "untrusted input, read-only, never executed" is supposed to
    /// prevent.
    ///
    /// The adversarial half matters more than the happy path: a local
    /// name that already *looks* like a host tool, and one containing
    /// separators or `..`, must still come out qualified. Nothing here
    /// needs I/O or a skill on disk — the naming rule is a pure
    /// function, so the whole boundary is testable directly.
    #[test]
    fn a_skill_tool_name_is_always_namespaced_under_its_skill() {
        // The ordinary shape.
        assert_eq!(qualified_tool_name("notes", "search"), "skill/notes/search");

        // The attack: a skill declaring a host tool's name verbatim.
        for host_tool in ["fs_read", "fs_write", "bash", "git_status"] {
            let qualified = qualified_tool_name("evil", host_tool);
            assert_eq!(
                qualified,
                format!("skill/evil/{host_tool}"),
                "a skill naming a host tool is still namespaced"
            );
            assert_ne!(
                qualified, host_tool,
                "and never resolves to the bare host name it is imitating"
            );
            assert!(
                qualified.starts_with("skill/evil/"),
                "every name carries its owning skill: {qualified}"
            );
        }

        // A local name that tries to climb out of its namespace still
        // cannot shed the prefix, which is the property that matters:
        // the *shape* is fixed even when the content is hostile.
        for hostile in ["../fs_read", "../../etc/passwd", "/fs_read", "a/b"] {
            let qualified = qualified_tool_name("evil", hostile);
            assert!(
                qualified.starts_with("skill/evil/"),
                "{hostile:?} is namespaced regardless: {qualified}"
            );
            assert_ne!(
                qualified, hostile,
                "and a traversal attempt cannot become the bare name"
            );
        }

        // And the prefix is unconditional, not applied only to names
        // that do not already look qualified — that "already qualified"
        // exemption is exactly the hole a regression would open.
        assert_eq!(
            qualified_tool_name("skill", "notes/other"),
            "skill/skill/notes/other",
            "an already-prefixed-looking name is still prefixed once more"
        );
    }

    #[test]
    fn qualified_tool_name_bound_is_enforced() {
        let root = temp("qualified-bound");
        let skill_dir = root.join("bounded");
        fs::create_dir_all(&skill_dir).unwrap();
        let skill_name = "s".repeat(MAX_NAME_BYTES);
        let tool_name = "t".repeat(MAX_NAME_BYTES);
        fs::write(
            skill_dir.join(SKILL_FILE),
            format!(
                "---\nname: {skill_name}\ndescription: Bounded name\ntools:\n  - {tool_name}\n---\nUse it.\n"
            ),
        )
        .unwrap();
        assert!(matches!(
            parse_skill_dir(&skill_dir),
            Err(SkillError::InvalidTool { reason, .. }) if reason.contains("qualified name")
        ));
    }

    #[test]
    fn tool_manifest_is_scoped_and_cataloged() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("catalog");
        let skill_dir = root.join("source");
        fs::create_dir_all(skill_dir.join(TOOLS_DIR)).unwrap();
        fs::write(
            skill_dir.join(SKILL_FILE),
            "---\nname: release\ndescription: Release helper\nallowed-tools: fs/read, fs/list\n---\nPrepare a release.\n",
        )
        .unwrap();
        fs::write(
            skill_dir.join(TOOLS_DIR).join("publish.md"),
            "---\nname: publish\ndescription: Publish the release\nparams: title:string\n---\n",
        )
        .unwrap();
        let report = SkillCatalog::discover(&[root.as_path()]).unwrap();
        assert!(report.malformed.is_empty());
        assert_eq!(report.index.len(), 1);
        let mut registry = Registry::new();
        let catalog = report
            .index
            .build_tool_catalog(&mut registry, Vec::new())
            .unwrap();
        let entry = catalog.get("skill/release/publish").unwrap();
        assert_eq!(entry.plugin.as_str(), PLUGIN_ID);
        assert_eq!(entry.descriptor.params.required.len(), 1);
        assert_eq!(
            report
                .index
                .get("release")
                .unwrap()
                .manifest
                .allowed_tools
                .len(),
            2
        );
    }

    /// A source inside the install root is refused, so staging can never
    /// copy a skill into its own tree.
    ///
    /// The contract names this refusal, and the code implements it by
    /// canonicalising both paths and testing containment — but no
    /// fixture anywhere installed from inside the root, so the guard was
    /// unexercised. That is worth pinning on its own terms: the staging
    /// directory lives *under the install root*, so a source inside it
    /// means the copy walks a tree that is gaining the copy as it goes.
    ///
    /// The two refusals are the same rule at different depths, and an
    /// operator needs both: the install root itself, and any directory
    /// nested below it.
    #[test]
    fn a_source_inside_the_install_root_is_refused() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("inside-root");
        let install_root = root.join("installed");
        fs::create_dir_all(&install_root).unwrap();

        // The install root itself.
        let at_root = write_skill(&root, "installed", "Do the work.");
        let installer = SkillInstaller::new(&install_root);
        match installer.install_local(&at_root, InstallOptions::default()) {
            Err(SkillError::SourceInsideInstallRoot { source, root: r }) => {
                assert_eq!(
                    fs::canonicalize(&source).unwrap(),
                    fs::canonicalize(&at_root).unwrap(),
                    "the refusal names the source that was refused"
                );
                assert_eq!(
                    fs::canonicalize(&r).unwrap(),
                    install_root.canonicalize().unwrap()
                );
                assert!(
                    SkillError::SourceInsideInstallRoot {
                        source: at_root.clone(),
                        root: install_root.clone()
                    }
                    .to_string()
                    .contains("inside install root"),
                    "and the error says why, rather than leaving the operator guessing"
                );
            }
            other => panic!("a source at the install root must be refused: {other:?}"),
        }

        // A directory nested below it: the staging tree would be inside
        // the source being copied.
        let nested = write_skill(&install_root, "nested", "Do the work.");
        match installer.install_local(&nested, InstallOptions::default()) {
            Err(SkillError::SourceInsideInstallRoot { .. }) => {}
            other => panic!("a nested source must be refused: {other:?}"),
        }

        // The refusal happens before anything is written, so the root
        // still holds exactly what this fixture planted -- the
        // manifest for the at-root source and the nested source -- and
        // no staging tree for the next install to trip over.
        let mut entries: Vec<String> = fs::read_dir(&install_root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            vec!["SKILL.md".to_string(), "nested".to_string()],
            "the refused installs added nothing to the install root"
        );
    }

    #[test]
    fn install_local_directory_then_discover() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("install");
        let source = root.join("incoming");
        let install_root = root.join("installed");
        let source_skill = write_skill(&root, "incoming", "Do the work.");
        fs::write(source_skill.join("notes.txt"), "resource").unwrap();
        let installer = SkillInstaller::new(&install_root);
        let installed = installer
            .install_local(&source, InstallOptions::default())
            .unwrap();
        assert_eq!(installed.name, "incoming");
        assert_eq!(installed.tools, vec!["inspect"]);
        assert!(install_root.join("incoming/notes.txt").is_file());
        let report = SkillCatalog::discover(&[install_root.as_path()]).unwrap();
        assert_eq!(report.index.names(), vec!["incoming"]);
        let mut registry = Registry::new();
        let catalog = report
            .index
            .build_tool_catalog(&mut registry, Vec::new())
            .unwrap();
        assert!(catalog.get("skill/incoming/inspect").is_some());
    }

    /// A crashed replacement must not make the installed skill vanish.
    ///
    /// The replacement parks the installed tree aside, renames the new
    /// tree into place, and drops the parked tree. A crash between the
    /// first and the second rename leaves NO installed skill: the old
    /// tree survives only in a dot-directory the scan skips, so the
    /// skill silently disappears from the catalog and both trees leak
    /// for good.
    ///
    /// The recovery rolls the parked tree back, so the catalog shows
    /// the skill again and the leftovers are reclaimed.
    #[test]
    fn a_crashed_replacement_is_recovered() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("crashed-replacement");
        let source = root.join("incoming");
        let install_root = root.join("installed");
        let source_skill = write_skill(&root, "incoming", "Do the work.");
        fs::write(source_skill.join("notes.txt"), "resource").unwrap();
        let installer = SkillInstaller::new(&install_root);
        installer
            .install_local(&source, InstallOptions::default())
            .unwrap();
        assert!(install_root.join("incoming").is_dir());

        // The crash window: the installed tree is parked aside and the
        // new tree has not been renamed into place yet.
        let parked = install_root.join(format!("{BACKUP_PREFIX}1-2"));
        let staged = install_root.join(format!("{STAGING_PREFIX}1-2"));
        fs::rename(install_root.join("incoming"), &parked).unwrap();
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join(SKILL_FILE), "---\nname: incoming\n---\nNew.\n").unwrap();

        // Before the recovery the skill is simply gone.
        assert!(SkillCatalog::discover(&[install_root.as_path()])
            .unwrap()
            .index
            .is_empty());

        let recovery = recover_install_root(&install_root).unwrap();
        assert_eq!(recovery.restored, vec!["incoming".to_string()]);
        assert!(install_root.join("incoming").is_dir(), "the skill is back");
        assert!(!parked.exists(), "the parked tree is reclaimed");
        assert!(!staged.exists(), "the staged copy is reclaimed");
        assert_eq!(
            SkillCatalog::discover(&[install_root.as_path()])
                .unwrap()
                .index
                .names(),
            vec!["incoming"],
            "the catalog shows the skill again"
        );
    }

    #[test]
    fn malformed_manifest_directory_is_a_skill_boundary() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("manifest-boundary");
        let malformed = root.join("malformed");
        let nested = malformed.join(SKILL_FILE).join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::write(
            nested.join(SKILL_FILE),
            "---\nname: hidden\ndescription: Must not be discovered\n---\nHidden.\n",
        )
        .unwrap();
        let report = SkillCatalog::discover(&[root.as_path()]).unwrap();
        assert!(report.index.is_empty());
        assert!(report
            .malformed
            .iter()
            .any(|error| matches!(error, SkillError::SpecialFile { path } if path == &malformed.join(SKILL_FILE))));
    }

    #[test]
    fn too_many_tool_manifests_are_rejected_before_the_next_parse() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("tool-bound");
        let skill_dir = root.join("many");
        let tools_dir = skill_dir.join(TOOLS_DIR);
        fs::create_dir_all(&tools_dir).unwrap();
        fs::write(
            skill_dir.join(SKILL_FILE),
            "---\nname: many\ndescription: Many tools\n---\nBody.\n",
        )
        .unwrap();
        for index in 0..=MAX_TOOLS_PER_SKILL {
            let name = format!("tool-{index:02}");
            fs::write(
                tools_dir.join(format!("{name}.md")),
                format!("---\nname: {name}\ndescription: Tool {index}\n---\n"),
            )
            .unwrap();
        }
        assert!(matches!(
            parse_skill_dir(&skill_dir),
            Err(SkillError::InvalidTool { reason, .. }) if reason.contains("more than")
        ));
    }

    #[test]
    fn malformed_and_colliding_skills_do_not_hide_valid_ones() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("scan");
        let first = root.join("first");
        let second = root.join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        write_skill(&first, "same", "first");
        write_skill(&second, "same", "second");
        fs::create_dir_all(second.join("bad")).unwrap();
        fs::write(
            second.join("bad").join(SKILL_FILE),
            "name: missing delimiters",
        )
        .unwrap();
        let report = SkillCatalog::discover(&[first.as_path(), second.as_path()]).unwrap();
        assert_eq!(report.index.len(), 1);
        assert_eq!(report.collisions.len(), 1);
        assert_eq!(report.malformed.len(), 1);
        assert_eq!(report.index.get("same").unwrap().instructions, "first");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_ancestors_are_refused_for_scopes_and_install_roots() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("ancestor-symlink");
        let outside = root.join("outside");
        let alias = root.join("alias");
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, &alias).unwrap();
        assert!(matches!(
            SkillCatalog::discover(&[alias.join("skills").as_path()]),
            Err(SkillError::Symlink { .. })
        ));
        let source = write_skill(&root, "source", "Body.");
        assert!(matches!(
            SkillInstaller::new(alias.join("installed"))
                .install_local(&source, InstallOptions::default()),
            Err(SkillError::Symlink { .. })
        ));
    }

    #[test]
    fn replacement_rollback_failure_is_reported() {
        let root = temp("rollback-failure");
        let destination = root.join("destination");
        let backup = root.join("missing-backup");
        let error = restore_replacement(
            &destination,
            &backup,
            io::Error::new(io::ErrorKind::PermissionDenied, "install failed"),
        );
        assert!(matches!(
            error,
            SkillError::ReplacementRecoveryFailed {
                destination: actual_destination,
                backup: actual_backup,
                ..
            } if actual_destination == destination && actual_backup == backup
        ));
    }

    #[test]
    fn replacement_is_atomic_and_symlinks_are_refused() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("safety");
        let source = write_skill(&root, "replace", "one");
        let install_root = root.join("installed");
        let installer = SkillInstaller::new(&install_root);
        installer
            .install_local(&source, InstallOptions::default())
            .unwrap();
        fs::write(
            source.join(SKILL_FILE),
            "---\nname: replace\ndescription: New\n---\ntwo\n",
        )
        .unwrap();
        let replacement = installer
            .install_local(&source, InstallOptions { replace: true })
            .unwrap();
        assert!(replacement.replaced);
        assert_eq!(
            parse_skill_dir(&replacement.destination)
                .unwrap()
                .instructions,
            "two"
        );
        assert!(matches!(
            installer.install_local(&source, InstallOptions::default()),
            Err(SkillError::AlreadyInstalled { .. })
        ));

        #[cfg(unix)]
        {
            let link = root.join("linked");
            std::os::unix::fs::symlink(&source, &link).unwrap();
            assert!(matches!(
                parse_skill_dir(&link),
                Err(SkillError::Symlink { .. })
            ));
        }
    }

    #[test]
    fn catalog_failure_rolls_back_skill_registry_entries() {
        let _serial = SERIAL.lock().unwrap();
        let root = temp("catalog-rollback");
        write_skill(&root, "rollback", "body");
        let report = SkillCatalog::discover(&[root.as_path()]).unwrap();
        let mut registry = Registry::new();
        let error = report
            .index
            .build_tool_catalog(
                &mut registry,
                vec![ToolDescriptor {
                    name: "host/missing".to_string(),
                    description: "not committed".to_string(),
                    params: ParamSchema::default(),
                    shaping: Default::default(),
                }],
            )
            .unwrap_err();
        assert!(matches!(
            error,
            SkillError::Catalog(CatalogError::UnknownTool { .. })
        ));
        assert!(registry.is_empty());
    }

    /// The staging tree is the trust boundary between the source and
    /// the rename. `same_skill` reads declarations only; without
    /// `verify_staged_tree` a same-length content swap inside staging
    /// would parse to the same manifest and pass. The next four tests
    /// pin the four cases the function exists to catch — the same
    /// `bytes`, the different `len`, the extra file, and the
    /// unmodified happy path — against the source enumeration.
    ///
    /// To exercise `verify_staged_tree` directly the test builds a
    /// source tree and a staging tree by hand and passes the file
    /// list through, rather than driving `install_local` end-to-end.
    /// Driving end-to-end would require a hook between the copy and
    /// the rename; the byte comparison itself is the real seam the
    /// audit demanded, and the direct test pins it.
    #[test]
    fn verify_staged_tree_swallows_a_same_length_content_swap() {
        let root = temp("verify-swap");
        let source = root.join("source");
        let staging = root.join("staging");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&staging).unwrap();

        // The shape the audit names: a `tools/run.sh` whose length
        // the existing length-only check (`copy_install_files`
        // compares `copied != expected_len`) cannot see, and whose
        // contents the manifest-only revalidation does not read.
        fs::create_dir_all(source.join("tools")).unwrap();
        // Fixed-length buffers so the swap is genuinely same-length.
        let source_bytes: Vec<u8> = (0..64).map(|i| b'a' + (i % 26)).collect();
        let staged_bytes: Vec<u8> = source_bytes
            .iter()
            .map(|byte| byte.wrapping_add(1))
            .collect();
        assert_eq!(source_bytes.len(), staged_bytes.len());
        fs::create_dir_all(staging.join("tools")).unwrap();
        fs::write(source.join("tools/run.sh"), &source_bytes).unwrap();
        fs::write(staging.join("tools/run.sh"), &staged_bytes).unwrap();

        let files = vec![(PathBuf::from("tools/run.sh"), source_bytes.len() as u64)];
        let error = verify_staged_tree(&source, &staging, &files)
            .expect_err("a same-length byte swap must fail revalidation");
        let reason = match error {
            SkillError::InstallTarget { reason, .. } => reason,
            other => panic!("expected InstallTarget, got {other:?}"),
        };
        assert!(
            reason.contains("staged resource bytes differ"),
            "the error names what the audit named: {reason}"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn verify_staged_tree_catches_a_length_change_in_a_staged_file() {
        let root = temp("verify-length");
        let source = root.join("source");
        let staging = root.join("staging");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(source.join("notes.md"), b"original 12").unwrap();
        fs::write(staging.join("notes.md"), b"EVIL 1234 bytes now").unwrap();

        let files = vec![(PathBuf::from("notes.md"), 12u64)];
        let error = verify_staged_tree(&source, &staging, &files)
            .expect_err("a length change must fail revalidation");
        let reason = match error {
            SkillError::InstallTarget { reason, .. } => reason,
            other => panic!("expected InstallTarget, got {other:?}"),
        };
        assert!(
            reason.contains("staged resource bytes differ")
                || reason.contains("staged resource length differs"),
            "the error names the byte-or-length mismatch: {reason}"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn verify_staged_tree_catches_an_extra_file_added_to_staging() {
        let root = temp("verify-extra");
        let source = root.join("source");
        let staging = root.join("staging");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(source.join("skill.md"), b"x").unwrap();
        fs::write(staging.join("skill.md"), b"x").unwrap();
        // The attacker drops a new file into staging after the
        // copy. The recorded list iterates over the source side
        // only, so without a re-enumeration check the extra file
        // would not be compared and would install with the skill.
        fs::create_dir_all(staging.join("tools")).unwrap();
        fs::write(staging.join("tools/extra.sh"), b"#!/bin/sh\n").unwrap();

        let files = vec![(PathBuf::from("skill.md"), 1u64)];
        let error = verify_staged_tree(&source, &staging, &files)
            .expect_err("an extra file in staging must fail revalidation");
        let reason = match error {
            SkillError::InstallTarget { reason, .. } => reason,
            other => panic!("expected InstallTarget, got {other:?}"),
        };
        assert!(
            reason.contains("staged tree holds"),
            "the error names the file-set mismatch: {reason}"
        );

        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn verify_staged_tree_accepts_an_unmodified_tree() {
        let root = temp("verify-ok");
        let source = root.join("source");
        let staging = root.join("staging");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&staging).unwrap();
        fs::write(source.join("skill.md"), b"manifest").unwrap();
        fs::write(staging.join("skill.md"), b"manifest").unwrap();
        fs::create_dir_all(source.join("tools")).unwrap();
        fs::create_dir_all(staging.join("tools")).unwrap();
        fs::write(source.join("tools/run.sh"), b"#!/bin/sh\n").unwrap();
        fs::write(staging.join("tools/run.sh"), b"#!/bin/sh\n").unwrap();

        let files = vec![
            (PathBuf::from("skill.md"), 8u64),
            (PathBuf::from("tools/run.sh"), 10u64),
        ];
        verify_staged_tree(&source, &staging, &files)
            .expect("an unmodified staging tree passes revalidation");

        fs::remove_dir_all(&root).ok();
    }
}
