//! Local plugin installation lifecycle (EVE-33).
//!
//! See `docs/design/plugin-install-v0.md`. The installer owns one
//! `<plugins_dir>`: explicit local-path sources are staged,
//! checksum-verified, and committed with atomic rollback.
//! Build scripts run only after explicit operator approval; nothing
//! else in a plugin tree ever executes.

use bash::{run_argv_reporting, run_command_reporting, CancelState};
use corelib::ids::PluginId;
use corelib::lock::{LockError, SessionLock};
use pluginapi::approval::ToolDescriptor;
use pluginapi::registry::Contribution;
use provider::{parse_json, JVal};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

mod abi;
mod cargo_manifest;
pub use abi::parse as parse_abi_descriptor;
pub use cargo_manifest::{materialize_cargo_manifest, read_bundle_spec, sha256_hex, BundleSpec};

pub const MANIFEST_NAME: &str = "wisp-plugin.json";
const INTENT_NAME: &str = "install.intent";
const ENABLED_NAME: &str = "enabled";
const LOCK_NAME: &str = ".install.lock";
const STAGING_DIR: &str = ".staging";
/// The prefix of the owner lock that marks a scratch entry as live.
const OWNER_PREFIX: &str = ".owner-";
const BACKUP_DIR: &str = ".backup";
const PINS_DIR: &str = ".pins";
/// Largest single plugin file accepted (refused before copy).
pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Most files one manifest may name.
pub const MAX_FILES: usize = 1024;
/// Aggregate bytes one install may stage: the per-file and
/// file-count caps alone multiply to an 8 GiB tree, and staging
/// duplicates the source footprint, so without an aggregate
/// bound one install could consume ~2x that on disk.
/// The source is operator-trusted and local, but the cap is
/// cheap: a plugin over it is refused before stage, naming the
/// file that crossed it.
pub const MAX_INSTALL_BYTES: u64 = 256 * 1024 * 1024;
/// Largest manifest accepted.
pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
/// Longest relative file path accepted.
pub const MAX_PATH_BYTES: usize = 1024;
/// Build script wall clock (the `wisp-bash` default discipline).
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(30);

/// Deadline for the operator-supplied `tar` in the prebuilt-install
/// path. It is the only subprocess there, so without one the install
/// could stall indefinitely on a binary that hangs.
pub const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(30);
/// Cap on a build message kept in diagnostics.
pub const MAX_HEAD_CHARS: usize = 1024;

/// Installer failure. Every variant names the plugin and the
/// decisive fact; command output is kept only as token-cleaned heads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    Io(String),
    Locked {
        holder: String,
    },
    Conflict {
        name: String,
        detail: String,
    },
    ChecksumMismatch {
        name: String,
        path: String,
    },
    Manifest {
        name: String,
        reason: String,
    },
    UnknownPlugin {
        name: String,
    },
    BuildPending {
        name: String,
    },
    BuildDenied {
        name: String,
    },
    BuildFailed {
        name: String,
        head: String,
    },
    TooLarge {
        name: String,
        path: String,
    },
    StagingBusy {
        name: String,
    },
    /// Exact-version pin refused this version.
    PinViolation {
        name: String,
        want: String,
        got: String,
    },
    /// Upgrade target is older than the current install.
    DowngradeDenied {
        name: String,
        current: String,
        new: String,
    },
    /// No retained backup to roll back to.
    RollbackUnavailable {
        name: String,
    },
    /// Local tarball / archive handling failed.
    Archive {
        name: String,
        reason: String,
    },
    /// Local cargo build failed (head is token-cleaned).
    Cargo {
        name: String,
        head: String,
    },
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InstallError::Io(detail) => write!(f, "install I/O: {detail}"),
            InstallError::Locked { holder } => {
                write!(f, "install locked by another installer: {holder}")
            }
            InstallError::Conflict { name, detail } => {
                write!(f, "install conflict for {name:?}: {detail}")
            }
            InstallError::ChecksumMismatch { name, path } => {
                write!(f, "install {name:?}: checksum mismatch for {path:?}")
            }
            InstallError::Manifest { name, reason } => {
                write!(f, "install {name:?}: bad manifest: {reason}")
            }
            InstallError::UnknownPlugin { name } => {
                write!(f, "install: unknown plugin {name:?}")
            }
            InstallError::BuildPending { name } => {
                write!(f, "install {name:?}: build script declared but not approved; run approve_build first")
            }
            InstallError::BuildDenied { name } => {
                write!(f, "install {name:?}: build script changed after install; approval voided, re-install then approve")
            }
            InstallError::BuildFailed { name, head } => {
                write!(f, "install {name:?}: build failed: {head}")
            }
            InstallError::TooLarge { name, path } => {
                write!(f, "install {name:?}: {path:?} past {MAX_FILE_BYTES} bytes")
            }
            InstallError::StagingBusy { name } => {
                write!(f, "install {name:?}: stale staging/backup busy; reopen swept it or remove by hand")
            }
            InstallError::PinViolation { name, want, got } => {
                write!(
                    f,
                    "install {name:?}: pinned to version {want:?}, got {got:?}"
                )
            }
            InstallError::DowngradeDenied { name, current, new } => {
                write!(
                    f,
                    "upgrade {name:?}: {new:?} is older than installed {current:?}; pass allow_downgrade:true to force"
                )
            }
            InstallError::RollbackUnavailable { name } => {
                write!(
                    f,
                    "rollback {name:?}: no retained backup (upgrade keeps one, install drops it)"
                )
            }
            InstallError::Archive { name, reason } => {
                write!(f, "install {name:?}: archive: {reason}")
            }
            InstallError::Cargo { name, head } => {
                write!(f, "install {name:?}: cargo failed: {head}")
            }
        }
    }
}

impl std::error::Error for InstallError {}

/// One manifest file entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFile {
    pub path: String,
    pub sha256: String,
}

/// Declared build step and its approval state on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildSpec {
    pub script: String,
    pub script_sha256: String,
    pub approved: bool,
    pub ran: bool,
}

/// Parsed `wisp-plugin.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub entry: String,
    pub files: Vec<ManifestFile>,
    pub build: Option<BuildSpec>,
    /// Cargo-built plugins: the binary name; `entry` is then
    /// `bin/<name>` (built, never listed). `None` for file plugins.
    pub cargo_binary: Option<String>,
    /// Host-readable ABI-v0 contribution and tool metadata. This is
    /// deliberately static: discovery and enable validation never ask
    /// an unapproved subprocess what it provides.
    pub abi: Option<AbiDescriptor>,
}

/// Static host-side ABI-v0 metadata carried by a local manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbiDescriptor {
    pub protocol: String,
    pub contributions: Vec<Contribution>,
    pub tools: Vec<ToolDescriptor>,
    pub args: Vec<String>,
}

/// What `install_*` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed {
        version: String,
    },
    Replaced {
        old_version: String,
        version: String,
    },
    AlreadyCurrent {
        version: String,
    },
}

/// What `upgrade_*` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeOutcome {
    Upgraded {
        old_version: String,
        version: String,
    },
    AlreadyCurrent {
        version: String,
    },
}

/// What `rollback` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackOutcome {
    RolledBack { version: String },
}

/// Knobs for `upgrade_*`. Downgrades are refused by default;
/// `fail_after_files` is the same test-only interruption hook as
/// `InstallOpts` (crash rehearsal mid-upgrade).
#[derive(Debug, Clone, Default)]
pub struct UpgradeOpts {
    pub allow_downgrade: bool,
    pub fail_after_files: Option<usize>,
}

/// What `remove` did. Absent plugins remove idempotently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveOutcome {
    Removed,
    Absent,
}

/// What `enable` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnableOutcome {
    Enabled,
    Already,
}

/// What `disable` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisableOutcome {
    Disabled,
    Already,
}

/// What `open` swept after a crash.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoveryReport {
    pub discarded_staging: Vec<String>,
    pub restored_from_backup: Vec<String>,
    pub dropped_backup: Vec<String>,
}

/// Read-only view for hosts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginStatus {
    pub name: String,
    pub version: String,
    /// Manifest-declared executable, relative to the installed plugin root.
    pub entry: String,
    pub enabled: bool,
    pub build_pending: bool,
    /// Declared ABI protocol, if the manifest carries static runtime
    /// metadata. `None` means the legacy file-only shape.
    pub abi: Option<String>,
    /// Number of tool descriptors declared by the static ABI block.
    pub tool_count: usize,
    /// True when the manifest has a complete, host-validated ABI block.
    pub abi_valid: bool,
    /// Human-readable static validation result. Legacy manifests are
    /// reported as valid file-only plugins but have no ABI descriptor.
    pub validation: String,
}

/// Fully checked local subprocess metadata consumed by the existing
/// loadout bridge. Construction verifies the installed tree and never
/// starts the entrypoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimePlugin {
    pub name: String,
    pub version: String,
    /// Canonical installed-plugin root.
    pub root: PathBuf,
    /// Canonical absolute entrypoint proven below `root`.
    pub entry: PathBuf,
    /// Literal process arguments declared by the static ABI block.
    pub args: Vec<String>,
    pub abi: AbiDescriptor,
}

/// Read-only plugin-store view. Unlike [`Installer::open`], opening an
/// inspector never creates directories, sweeps recovery state, locks,
/// or writes any file. It is therefore suitable for inert discovery.
#[derive(Debug, Clone)]
pub struct PluginInspector {
    dir: PathBuf,
}

/// Knobs for `install_*`. `fail_after_files` is a test-only hook
/// (interrupted-install rehearsal): after copying that many files
/// the install aborts with `Io`, leaving intent-marked staging
/// for the next `open` to sweep.
#[derive(Debug, Clone, Default)]
pub struct InstallOpts {
    pub replace: bool,
    pub fail_after_files: Option<usize>,
}

/// Token-cleaned head of command output (the `wisp-bash` pattern).
fn head_line(message: &str) -> String {
    let mut head = String::new();
    for line in message.split(['\n', '\r']) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !head.is_empty() {
            head.push_str(" | ");
        }
        for ch in trimmed.chars() {
            if ch.is_control() {
                head.push(' ');
            } else if ch == '"' {
                head.push('\'');
            } else {
                head.push(ch);
            }
        }
        if head.chars().count() >= MAX_HEAD_CHARS {
            break;
        }
    }
    let capped: String = head.chars().take(MAX_HEAD_CHARS).collect();
    capped
}

/// SHA-256 hex of a file, streamed (never whole-file in memory).
fn sha256_file(path: &Path) -> Result<String, std::io::Error> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        hasher.update(&chunk[..read]);
    }
    Ok(hex_bytes(&hasher.finalize()))
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Lexical relative-path gate: `Normal` segments only, no `..`,
/// no absolute, bounded length. (Scoping, not sandboxing: the
/// source dir itself is operator-trusted; this keeps staged trees
/// well-formed.)
fn clean_relpath(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > MAX_PATH_BYTES {
        return None;
    }
    // Lexical pre-check: `Path::components` silently drops interior
    // `.` segments ("a/./b" yields [a, b]), so reject them here.
    // Empty segments catch "//", leading/trailing "/", and the
    // degenerate cases components() would otherwise normalize.
    for segment in raw.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return None;
        }
    }
    let path = Path::new(raw);
    if path.is_absolute() {
        return None;
    }
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            _ => return None,
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Plugin names also become one store directory. `PluginId` is a
/// wire identifier and permits `/`, so the lifecycle adds this stricter
/// single-component boundary before any name is joined to disk.
///
/// The reserved list is the store's own metadata: a plugin named
/// `enabled` would have `install_parsed` park the operator's
/// enabled-set file into `.backup/enabled` and then rename staging on
/// top of `<store>/enabled`, leaving a directory where the file must
/// live. From there every `write_enabled` fails and `read_enabled_set`
/// would either (pre-fix) silently swallow `IsADirectory` or (with
/// the defense-in-depth below) surface a typed error, but in either
/// case the operator's enabled set is destroyed with no diagnostic.
/// Reserving the names at the gate is the only fix that closes the
/// class; the reservation is checked before the directory ever exists
/// and so costs nothing on the hot path.
fn validate_store_name(name: &str) -> Result<(), InstallError> {
    let invalid = |reason: &str| InstallError::Manifest {
        name: name.to_string(),
        reason: reason.to_string(),
    };
    PluginId::new(name).map_err(|error| invalid(&format!("bad name: {error}")))?;
    if name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || Path::new(name).components().count() != 1
    {
        return Err(invalid("plugin name must be one store-directory component"));
    }
    if RESERVED_STORE_NAMES.contains(&name) {
        return Err(invalid(&format!(
            "plugin name {name:?} is reserved by the store; pick a different name"
        )));
    }
    Ok(())
}

/// Names the plugin store itself owns. A plugin that picked one of
/// these would either collide with a metadata file or directory the
/// store creates on every install (the backup directory in particular
/// is joined onto the plugin name, so `name == ".backup"` would also
/// alias the backup path). The list is the single source of truth
/// that `validate_store_name` checks against and the store's
/// `const`s are derived from it; keeping them aligned is the whole
/// reason the gate exists.
const RESERVED_STORE_NAMES: &[&str] = &[ENABLED_NAME, STAGING_DIR, BACKUP_DIR, PINS_DIR, LOCK_NAME];

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn sync_dir(path: &Path) {
    let _ = sync_dir_checked(path);
}

fn sync_dir_checked(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        File::open(path)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Clamps a staging directory to owner-only access immediately after
/// creation: a permissive umask must not leave staged bytes writable
/// by another account between the copy and the commit rename. Same
/// hardening the skill install path carries; a same-user co-writer on
/// the store root is out of scope there and here (the installer lock
/// already serializes Wisp's own writers).
fn clamp_staging_dir(staging: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(staging, fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        let _ = staging;
        Ok(())
    }
}

/// Writes a sibling scratch file with O_EXCL, syncs it, renames it
/// into place, and syncs the containing directory. Unique names plus
/// create_new prevent concurrent writers and planted symlinks.
fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let base = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "state".to_string());
    for _ in 0..32 {
        let sequence = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = parent.join(format!(".{base}.tmp.{}.{}", std::process::id(), sequence));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let result = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, path)?;
            sync_dir_checked(parent)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        return result;
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a unique atomic scratch file",
    ))
}

/// Acquire the installer's mutation lock for `dir`.
///
/// The lock file lives at `<dir>/.install.lock`. `SessionLock::acquire`
/// opens that path with `create(true)` but does not create the parent
/// — a low-level choice the lock primitive keeps so unrelated callers
/// (the session lock, the segments writer, the lock tests) keep their
/// own dir-creation discipline. The install/activation layer, by
/// contrast, treats a missing `plugins.dir` as a fresh empty store on
/// the read side (`PluginInspector::new` says "A missing directory is
/// an empty store" and `wisp plugin list` / `status` rely on that),
/// so the first mutation must create the dir to match. The documented
/// trust-first workflow — `plugins.dir` set in config before the
/// first `wisp plugin add`, per
/// `docs/design/config-secrets-v0.md:106` — therefore needs the
/// activation preflight to create the store on first lock. `Installer::open`
/// already does the same `create_dir_all(dir)` at the top of its
/// body, so this brings `PluginInspector::lock` (the preflight path)
/// into line with it.
///
/// `create_dir_all` is idempotent: a dir that already exists is a
/// no-op, and a non-directory at the path (a regular file, e.g. a
/// fat-fingered config) surfaces the real cause as an `Io` error
/// rather than silently succeeding. The lock is still free to be
/// held by a concurrent process — `SessionLock::acquire` does the
/// `try_lock_exclusive` itself — so the dir-creation here does not
/// race with another install.
fn acquire_install_lock(dir: &Path) -> Result<SessionLock, InstallError> {
    if let Err(error) = std::fs::create_dir_all(dir) {
        return Err(InstallError::Io(format!(
            "create plugin store {}: {error}",
            dir.display()
        )));
    }
    match SessionLock::acquire(dir.join(LOCK_NAME)) {
        Ok(lock) => Ok(lock),
        Err(LockError::Held(owner)) => Err(InstallError::Locked {
            holder: match owner {
                Some(o) => format!("pid {} (boot {})", o.pid, o.boot_id),
                None => "unknown holder".to_string(),
            },
        }),
        Err(e) => Err(InstallError::Io(format!("lock: {e}"))),
    }
}

/// The owner lock that marks one scratch entry as live work.
///
/// The three scratch families (`.cargobuild-`, `.preextract-`,
/// `.tarball-`) are written OUTSIDE the install lock: a compiler may
/// run for minutes, and holding the store lock for that would
/// serialise every install behind every build. The install lock
/// therefore proves nothing about them, and the recovery sweep in
/// `Installer::open` — which reasons "the lock is held, so no live
/// owner can exist" — deleted a concurrent install's scratch while
/// `cargo build` was still writing into it. The build then died with
/// an ENOENT or "built binary missing" that never mentions the sweep.
///
/// Each scratch therefore names an owner lock that its creator holds
/// for the scratch's lifetime, and the sweep skips a scratch whose
/// lock is held. The lock is taken BEFORE the scratch exists, so the
/// sweep can never meet a scratch without an owner.
fn scratch_owner_path(staging: &Path, tag: &str) -> PathBuf {
    staging.join(format!("{OWNER_PREFIX}{tag}"))
}

/// Whether the owner of a scratch is still running.
///
/// `true` means the scratch is live work and must not be touched. The
/// check takes the owner lock: a held lock means the creator is still
/// running, and an acquirable lock means it is not. A lock file that
/// cannot be created at all leaves the scratch alone — reclaiming
/// live work is the worse error.
fn scratch_owner_is_alive(staging: &Path, tag: &str) -> bool {
    match SessionLock::acquire(scratch_owner_path(staging, tag)) {
        Err(LockError::Held(_)) => true,
        Ok(guard) => {
            drop(guard);
            false
        }
        Err(_) => true,
    }
}

/// Holds a scratch's owner lock for as long as the scratch is in use.
///
/// The guard releases the kernel lock when it drops; the lock FILE is
/// reclaimed by the recovery sweep once the scratch it names is gone,
/// because a lock file is a stable inode and unlinking it under a
/// participant would split the lock.
struct ScratchOwner {
    lock: Option<SessionLock>,
}

impl ScratchOwner {
    /// Takes the owner lock for `tag`, before the scratch exists.
    fn acquire(staging: &Path, tag: &str) -> Result<Self, InstallError> {
        let path = scratch_owner_path(staging, tag);
        let lock = SessionLock::acquire(path.clone()).map_err(|error| match error {
            LockError::Held(owner) => InstallError::Locked {
                holder: match owner {
                    Some(owner) => format!("pid {} (boot {})", owner.pid, owner.boot_id),
                    None => "unknown holder".to_string(),
                },
            },
            other => InstallError::Io(format!("lock scratch owner {}: {other}", path.display())),
        })?;
        Ok(Self { lock: Some(lock) })
    }
}

impl Drop for ScratchOwner {
    fn drop(&mut self) {
        self.lock = None;
    }
}

fn parse_manifest(name: &str, bytes: &[u8]) -> Result<Manifest, InstallError> {
    parse_manifest_inner(name, bytes, true, true)
}

fn parse_source_manifest(name: &str, bytes: &[u8]) -> Result<Manifest, InstallError> {
    parse_manifest_inner(name, bytes, true, false)
}

/// Reads and validates `wisp-plugin.json` bytes without a claimed
/// name: the name comes from the manifest itself (packaging and
/// inspection flows have nothing to match against yet).
pub fn parse_manifest_bytes(bytes: &[u8]) -> Result<Manifest, InstallError> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(InstallError::Manifest {
            name: "<unknown>".to_string(),
            reason: "manifest past 64 KiB".to_string(),
        });
    }
    let value = parse_json(bytes).map_err(|error| InstallError::Manifest {
        name: "<unknown>".to_string(),
        reason: format!("not JSON: {error}"),
    })?;
    let name = value
        .get("name")
        .and_then(JVal::as_str)
        .unwrap_or("<unknown>");
    parse_manifest_inner(name, bytes, !cargo_built_entry(&value), false)
}

/// True when a manifest value declares a cargo-built entry
/// (`"cargo": {"binary"}` with `"entry": "bin/<binary>"`, built and
/// never listed in sources). Installed cargo trees list the built
/// artifact and satisfy either branch.
fn cargo_built_entry(value: &JVal) -> bool {
    value
        .get("cargo")
        .and_then(|cargo| cargo.get("binary"))
        .and_then(JVal::as_str)
        .is_some_and(|binary| {
            !binary.is_empty()
                && value
                    .get("entry")
                    .and_then(JVal::as_str)
                    .is_some_and(|entry| entry == format!("bin/{binary}"))
        })
}

/// Shared parser. The cargo workflow parses with
/// `require_entry: false` (the built binary does not exist yet)
/// and appends the built artifact before staging.
fn parse_manifest_inner(
    name: &str,
    bytes: &[u8],
    require_entry: bool,
    trust_installed_state: bool,
) -> Result<Manifest, InstallError> {
    let bad = |reason: &str| InstallError::Manifest {
        name: name.to_string(),
        reason: reason.to_string(),
    };
    let value = parse_json(bytes).map_err(|e| bad(&format!("not JSON: {e}")))?;
    let get_str = |key: &str| value.get(key).and_then(JVal::as_str).unwrap_or("");
    let raw_name = get_str("name");
    if raw_name.is_empty() {
        return Err(bad("missing \"name\""));
    }
    PluginId::new(raw_name).map_err(|e| bad(&format!("bad name: {e}")))?;
    let version = get_str("version");
    if version.is_empty() {
        return Err(bad("missing \"version\""));
    }
    // Manifest schema label: absent means v0 (every existing
    // manifest); `1` opts into the explicit v1 label with the same
    // shape. Anything else is refused, never guessed
    // (see `docs/design/compat-matrix-v0.md`).
    match value.get("manifest_version") {
        None | Some(JVal::Null) => {}
        Some(JVal::Int(1)) => {}
        _ => return Err(bad("unsupported manifest_version")),
    }
    let entry = get_str("entry");
    let Some(entry_clean) = clean_relpath(entry) else {
        return Err(bad("bad \"entry\" path"));
    };
    let files_value = value.get("files").ok_or_else(|| bad("missing \"files\""))?;
    let JVal::Arr(items) = files_value else {
        return Err(bad("\"files\" is not an array"));
    };
    if items.is_empty() || items.len() > MAX_FILES {
        return Err(bad("\"files\" length out of 1..=1024"));
    }
    let mut files = Vec::with_capacity(items.len());
    for item in items {
        let path = item.get("path").and_then(JVal::as_str).unwrap_or("");
        let Some(clean) = clean_relpath(path) else {
            return Err(bad("bad file path"));
        };
        let hash = item.get("sha256").and_then(JVal::as_str).unwrap_or("");
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(bad("file sha256 is not 64 hex"));
        }
        if files.iter().any(|f: &ManifestFile| f.path == clean) {
            return Err(bad("duplicate file path"));
        }
        files.push(ManifestFile {
            path: clean,
            sha256: hash.to_ascii_lowercase(),
        });
    }
    if require_entry && !files.iter().any(|f| f.path == entry_clean) {
        return Err(bad("\"entry\" is not in \"files\""));
    }
    // Cargo-built plugins carry `"cargo": {"binary": "<name>"}`.
    // Absent means a file plugin. Only the single-file shape is
    // enforced here: installed cargo manifests legitimately list
    // the built entry (staging copies and re-hashes it), so the
    // "built, never listed" source-side rule stays in `build_cargo`
    // and the bridge, not in this shared reader.
    let cargo_binary = match value.get("cargo") {
        None | Some(JVal::Null) => None,
        Some(spec) => {
            let binary = spec.get("binary").and_then(JVal::as_str).unwrap_or("");
            if binary.is_empty() || binary.contains('/') || clean_relpath(binary).is_none() {
                return Err(bad("\"cargo.binary\" must name a single file"));
            }
            Some(binary.to_string())
        }
    };
    let abi = match value.get("abi") {
        None | Some(JVal::Null) => None,
        Some(spec) => Some(parse_abi_descriptor(name, spec)?),
    };
    let build = match value.get("build") {
        None | Some(JVal::Null) => None,
        Some(spec) => {
            let script = spec.get("script").and_then(JVal::as_str).unwrap_or("");
            if script.is_empty() || script.len() > 8192 {
                return Err(bad("bad build.script"));
            }
            // Only an already-installed manifest may carry durable
            // approval state. Fresh source manifests are untrusted
            // input: recompute their hash and always start pending.
            let stored = if trust_installed_state {
                spec.get("script_sha256")
                    .and_then(JVal::as_str)
                    .unwrap_or("")
            } else {
                ""
            };
            let script_sha256 =
                if stored.len() == 64 && stored.bytes().all(|b| b.is_ascii_hexdigit()) {
                    stored.to_ascii_lowercase()
                } else {
                    let mut hasher = Sha256::new();
                    hasher.update(script.as_bytes());
                    hex_bytes(&hasher.finalize())
                };
            let approved =
                trust_installed_state && matches!(spec.get("approved"), Some(JVal::Bool(true)));
            let ran = trust_installed_state && matches!(spec.get("ran"), Some(JVal::Bool(true)));
            Some(BuildSpec {
                script: script.to_string(),
                script_sha256,
                approved,
                ran,
            })
        }
    };
    Ok(Manifest {
        name: raw_name.to_string(),
        version: version.to_string(),
        entry: entry_clean,
        files,
        build,
        cargo_binary,
        abi,
    })
}

/// Strict `X.Y.Z` integer triple for upgrade ordering.
/// Free-form versions are unorderable (a `Manifest` refusal),
/// never guessed.
fn parse_triple(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some([major, minor, patch])
}

/// Recursive directory copy for the cargo scratch tree, skipping
/// any `target/` dir (stale build outputs never enter staging).
fn copy_dir(source: &Path, dest: &Path) -> Result<(), std::io::Error> {
    fs::create_dir_all(dest)?;
    // Surface readdir errors: silently dropping unreadable entries
    // would install a partial tree without telling anyone.
    let mut entries = Vec::new();
    for entry in fs::read_dir(source)? {
        entries.push(entry?.path());
    }
    entries.sort();
    for path in entries {
        let file_name = path.file_name().expect("dir entry has a name");
        // Never follow symlinks: a linked dir would recurse outside
        // the project and a linked file would copy outside bytes in.
        // symlink_metadata (not is_dir) sees the link itself.
        let file_type = fs::symlink_metadata(&path)?.file_type();
        if file_type.is_symlink() {
            return Err(std::io::Error::other(format!(
                "refusing to copy symlink {}",
                path.display()
            )));
        }
        if file_type.is_dir() {
            if file_name == "target" {
                continue;
            }
            copy_dir(&path, &dest.join(file_name))?;
        } else {
            fs::copy(&path, dest.join(file_name))?;
        }
    }
    Ok(())
}
/// Reads the enabled set, distinguishing a legitimately missing
/// file from any other I/O problem. The previous shape returned
/// `BTreeSet<String>` and used `.unwrap_or_default()` on every error,
/// so an `enabled` *file* that became a *directory* (because a prior
/// install aliased the name onto the store) silently produced an
/// empty set, every `write_enabled` failed, and the operator lost
/// their enabled plugins with no diagnostic.
///
/// `Ok(empty)` is still the right answer for a fresh store: the
/// enabled file is created on the first enable and read at
/// `status` / `list` / runtime-load, and a missing file is the
/// legitimate "nothing enabled yet" state. Anything else — a
/// directory, a permission error, a corrupted blob — is a
/// `ReadEnabledError` the caller can surface. The four call sites
/// use a uniform `.unwrap_or_else` that logs to stderr; the
/// function itself returns the typed value so the test can assert
/// on the discrimination without depending on stderr capture.
fn read_enabled_set(dir: &Path) -> Result<BTreeSet<String>, ReadEnabledError> {
    let path = dir.join(ENABLED_NAME);
    match fs::read_to_string(&path) {
        Ok(body) => Ok(body
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(error) => Err(ReadEnabledError {
            path,
            source: error,
        }),
    }
}

/// Why the enabled-set file could not be read as a set. The
/// `path` is included so the warning names the exact file the
/// operator can `ls`; the `source` is the raw `io::Error` so callers
/// (and tests) can branch on `ErrorKind` if they need to.
#[derive(Debug)]
pub(crate) struct ReadEnabledError {
    path: PathBuf,
    source: std::io::Error,
}

impl std::fmt::Display for ReadEnabledError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "enabled set at {} is unreadable ({}): the store is in an inconsistent state",
            self.path.display(),
            self.source
        )
    }
}

impl std::error::Error for ReadEnabledError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Fallback for the READ-ONLY call sites only (`list`, `status`):
/// on a `ReadEnabledError`, log a one-line warning
/// and return the empty set so those stay infallible. The set is the
/// right answer for `status`-shaped questions that only ask "is *this*
/// plugin enabled?" because the manifest is still the source of truth.
///
/// It must NEVER feed a write, and never feed the session load
/// either: `enabled_runtime` used to load the session's plugin set
/// through this fallback, so an unreadable `enabled` file at startup
/// silently launched with zero plugins. Every read-modify-write path
/// — and every load — uses the fallible `Installer::enabled_set`
/// instead: writing back a fallback-suppressed empty set would erase
/// every other plugin's enablement, turning an unreadable file into
/// a store-wide unfence, and an unloaded plugin set is its
/// less-destructive cousin.
fn read_enabled_set_or_warn(dir: &Path) -> BTreeSet<String> {
    read_enabled_set(dir).unwrap_or_else(|error| {
        eprintln!("warning: {error}");
        BTreeSet::new()
    })
}

fn parse_installed_manifest(dir: &Path, name: &str) -> Result<Manifest, InstallError> {
    validate_store_name(name)?;
    let path = dir.join(name).join(MANIFEST_NAME);
    let bytes = fs::read(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            InstallError::UnknownPlugin {
                name: name.to_string(),
            }
        } else {
            InstallError::Io(format!("read {}: {error}", path.display()))
        }
    })?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(InstallError::Manifest {
            name: name.to_string(),
            reason: "manifest past 64 KiB".to_string(),
        });
    }
    let manifest = parse_manifest(name, &bytes)?;
    if manifest.name != name {
        return Err(InstallError::Manifest {
            name: name.to_string(),
            reason: format!("manifest names {:?}, installed as {name:?}", manifest.name),
        });
    }
    Ok(manifest)
}

fn status_from_manifest(
    name: &str,
    manifest: &Manifest,
    enabled: &BTreeSet<String>,
) -> PluginStatus {
    PluginStatus {
        name: name.to_string(),
        entry: manifest.entry.clone(),
        abi: manifest.abi.as_ref().map(|abi| abi.protocol.clone()),
        tool_count: manifest.abi.as_ref().map_or(0, |abi| abi.tools.len()),
        abi_valid: manifest.abi.is_some(),
        version: manifest.version.clone(),
        enabled: enabled.contains(name),
        build_pending: manifest
            .build
            .as_ref()
            .is_some_and(|build| !build.approved || !build.ran),
        validation: if manifest.abi.is_some() {
            "ok".to_string()
        } else {
            "no static ABI descriptor".to_string()
        },
    }
}

fn invalid_status(name: &str, enabled: &BTreeSet<String>, validation: String) -> PluginStatus {
    PluginStatus {
        name: name.to_string(),
        version: "<invalid>".to_string(),
        entry: "<invalid>".to_string(),
        enabled: enabled.contains(name),
        build_pending: false,
        abi: None,
        tool_count: 0,
        abi_valid: false,
        validation,
    }
}

fn runtime_manifest_files(root: &Path, manifest: &Manifest) -> Result<(), InstallError> {
    for file in &manifest.files {
        let path = root.join(&file.path);
        let relative = Path::new(&file.path);
        let mut current = root.to_path_buf();
        for component in relative.components() {
            let Component::Normal(component) = component else {
                return Err(InstallError::Manifest {
                    name: manifest.name.clone(),
                    reason: format!("file path {:?} is not relative", file.path),
                });
            };
            current.push(component);
            let metadata =
                fs::symlink_metadata(&current).map_err(|error| InstallError::Manifest {
                    name: manifest.name.clone(),
                    reason: format!("cannot stat {:?}: {error}", file.path),
                })?;
            if metadata.file_type().is_symlink() {
                return Err(InstallError::Manifest {
                    name: manifest.name.clone(),
                    reason: format!("file path {:?} contains a symlink", file.path),
                });
            }
        }
        let canonical = fs::canonicalize(&path).map_err(|error| InstallError::Manifest {
            name: manifest.name.clone(),
            reason: format!("cannot resolve {:?}: {error}", file.path),
        })?;
        if !canonical.starts_with(root) {
            return Err(InstallError::Manifest {
                name: manifest.name.clone(),
                reason: format!("file path {:?} escapes the plugin root", file.path),
            });
        }
        let metadata = fs::metadata(&canonical).map_err(|error| InstallError::Manifest {
            name: manifest.name.clone(),
            reason: format!("cannot stat {:?}: {error}", file.path),
        })?;
        if !metadata.is_file() {
            return Err(InstallError::Manifest {
                name: manifest.name.clone(),
                reason: format!("{:?} is not a regular file", file.path),
            });
        }
        if metadata.len() > MAX_FILE_BYTES {
            return Err(InstallError::TooLarge {
                name: manifest.name.clone(),
                path: file.path.clone(),
            });
        }
        let actual = sha256_file(&canonical).map_err(|error| {
            InstallError::Io(format!("hash installed {}: {error}", path.display()))
        })?;
        if actual != file.sha256 {
            return Err(InstallError::ChecksumMismatch {
                name: manifest.name.clone(),
                path: file.path.clone(),
            });
        }
    }
    Ok(())
}

impl PluginInspector {
    /// Attach to a store without creating, locking, sweeping, or
    /// writing anything. A missing directory is an empty store.
    pub fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
        }
    }

    /// Acquire the installer mutation lock for a runtime preflight.
    /// Discovery/status remain lock-free; session activation holds this
    /// guard from checksum verification through every child spawn so a
    /// cooperating install/update/remove cannot replace a verified tree
    /// in the handoff window.
    pub fn lock(&self) -> Result<SessionLock, InstallError> {
        acquire_install_lock(&self.dir)
    }

    /// Read-only enabled-name set. A missing `enabled` file is the
    /// legitimate empty store; an unreadable one is an error rather
    /// than a silent fallback. Never creates, locks, or writes.
    pub fn enabled_names(&self) -> Result<BTreeSet<String>, InstallError> {
        read_enabled_set(&self.dir).map_err(|error| InstallError::Io(error.to_string()))
    }

    /// Read-only status for one installed plugin.
    pub fn status(&self, name: &str) -> Result<PluginStatus, InstallError> {
        let manifest = parse_installed_manifest(&self.dir, name)?;
        Ok(status_from_manifest(
            name,
            &manifest,
            &read_enabled_set_or_warn(&self.dir),
        ))
    }

    /// Read-only listing sorted by name. Invalid trees remain visible
    /// with a bounded diagnostic rather than silently disappearing.
    pub fn list(&self) -> Vec<PluginStatus> {
        let enabled = read_enabled_set_or_warn(&self.dir);
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| !name.starts_with('.'))
            .collect();
        names.sort();
        names
            .into_iter()
            .map(|name| {
                parse_installed_manifest(&self.dir, &name)
                    .map(|manifest| status_from_manifest(&name, &manifest, &enabled))
                    .unwrap_or_else(|error| invalid_status(&name, &enabled, error.to_string()))
            })
            .collect()
    }

    /// Verify and return enabled + explicitly allowlisted plugins in
    /// deterministic name order. This performs no spawn and no write.
    /// The read is fallible: a session that loads through here must
    /// never silently run with zero plugins because the enabled-set
    /// file was unreadable. `list`/`status` keep the warn-fallback.
    pub fn enabled_runtime(
        &self,
        allow: &BTreeSet<String>,
    ) -> Result<Vec<RuntimePlugin>, InstallError> {
        if allow.is_empty() {
            return Ok(Vec::new());
        }
        let enabled = read_enabled_set(&self.dir)
            .map_err(|e| InstallError::Io(format!("read enabled: {e}")))?;
        let mut names: Vec<String> = enabled
            .into_iter()
            .filter(|name| allow.contains(name))
            .collect();
        names.sort();
        names.iter().map(|name| self.runtime_plugin(name)).collect()
    }

    /// Re-read one installed manifest, re-hash every declared file, and
    /// resolve its absolute entrypoint without executing it.
    pub fn runtime_plugin(&self, name: &str) -> Result<RuntimePlugin, InstallError> {
        if !self.dir.is_absolute() {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "local plugin store must be an absolute path".to_string(),
            });
        }
        let manifest = parse_installed_manifest(&self.dir, name)?;
        if let Some(build) = &manifest.build {
            if !build.approved || !build.ran {
                return Err(InstallError::BuildPending {
                    name: name.to_string(),
                });
            }
            let mut hasher = Sha256::new();
            hasher.update(build.script.as_bytes());
            if hex_bytes(&hasher.finalize()) != build.script_sha256 {
                return Err(InstallError::BuildDenied {
                    name: name.to_string(),
                });
            }
        }
        let abi = manifest.abi.clone().ok_or_else(|| InstallError::Manifest {
            name: name.to_string(),
            reason: "no static ABI descriptor".to_string(),
        })?;
        let store = fs::canonicalize(&self.dir).map_err(|error| {
            InstallError::Io(format!(
                "resolve plugin store {}: {error}",
                self.dir.display()
            ))
        })?;
        let root = fs::canonicalize(self.dir.join(name))
            .map_err(|error| InstallError::Io(format!("resolve plugin {name} root: {error}")))?;
        if !root.starts_with(&store) {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "installed root escapes the configured plugin store".to_string(),
            });
        }
        runtime_manifest_files(&root, &manifest)?;
        let entry = fs::canonicalize(root.join(&manifest.entry)).map_err(|error| {
            InstallError::Manifest {
                name: name.to_string(),
                reason: format!("entry {:?} cannot be resolved: {error}", manifest.entry),
            }
        })?;
        if !entry.starts_with(&root) {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "entry escapes the installed plugin root".to_string(),
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&entry)
                .map_err(|error| {
                    InstallError::Io(format!("stat entry {}: {error}", entry.display()))
                })?
                .permissions()
                .mode();
            if mode & 0o111 == 0 {
                return Err(InstallError::Manifest {
                    name: name.to_string(),
                    reason: "entry is not executable".to_string(),
                });
            }
        }
        Ok(RuntimePlugin {
            name: name.to_string(),
            version: manifest.version,
            root,
            entry,
            args: abi.args.clone(),
            abi,
        })
    }
}

/// The installer owns one `<plugins_dir>`. Single-threaded
/// (`&mut self` on mutation); cross-process exclusion is the
/// install lock, held only across stage+verify+commit.
#[derive(Debug)]
pub struct Installer {
    dir: PathBuf,
}

impl Installer {
    /// Open (creating) the plugin dir and sweep crash leftovers:
    /// intent-marked staging is discarded, uncommitted backups
    /// are restored, the newest committed backup is retained for
    /// rollback (a backup whose manifest does not even parse
    /// beside a valid current is dropped as junk), and only the
    /// restore and drop are reported. Every sweep is reported,
    /// never silent.
    pub fn open(dir: &Path) -> Result<(Self, RecoveryReport), InstallError> {
        let io = |e: std::io::Error| InstallError::Io(e.to_string());
        fs::create_dir_all(dir).map_err(io)?;
        fs::create_dir_all(dir.join(STAGING_DIR)).map_err(io)?;
        fs::create_dir_all(dir.join(BACKUP_DIR)).map_err(io)?;
        let _guard = acquire_install_lock(dir)?;
        let mut report = RecoveryReport::default();
        // Staging: the lock is free (we hold no lock yet and any
        // crashed owner is gone), so every intent dir is dead.
        // Legacy fetch scratch (`.gitfetch-*`, no intent) from an
        // older build is dead for the same reason: sweep it too.
        let staging = dir.join(STAGING_DIR);
        let mut staged: Vec<_> = fs::read_dir(&staging)
            .map_err(io)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        staged.sort();
        // The staged tarball copy is a FILE, not an intent dir, so
        // the sweep above never reached it: a prebuilt install that
        // died between staging and extraction left the plugin's
        // bytes in the staging directory forever, and the pid in the
        // name means a later run cannot even find it to overwrite.
        let mut staged_tarballs: Vec<_> = fs::read_dir(&staging)
            .map_err(io)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file())
            .filter(|p| {
                p.file_name()
                    .map(|name| name.to_string_lossy().starts_with(".tarball-"))
                    .unwrap_or(false)
            })
            .collect();
        staged_tarballs.sort();
        for path in staged_tarballs {
            let tag = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            // The staged copy is written outside the install lock, so
            // the lock says nothing about it: its owner may still be
            // hashing it. The owner's own lock does.
            if scratch_owner_is_alive(&staging, &tag) {
                continue;
            }
            fs::remove_file(&path).map_err(io)?;
            report.discarded_staging.push(tag);
        }
        for path in staged {
            let tag = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            // Crash scratch from the three dot families the healthy
            // path cleans itself: a cargo-build copy, a prebuilt
            // extract, or a rollback aside, all named
            // `.<kind>-<name>.<pid>` with no intent file. The lock is
            // held, so no live owner can exist; same-name reuse by a
            // recycled pid is cleared by each caller's prologue anyway.
            let is_crash_scratch = [".cargobuild-", ".preextract-", ".rollback-"]
                .iter()
                .any(|prefix| tag.starts_with(prefix));
            // The scratch families written OUTSIDE the install lock:
            // their owner may still be running, so the install lock
            // proves nothing about them and their own owner lock
            // decides.
            let is_unlocked_scratch = [".cargobuild-", ".preextract-"]
                .iter()
                .any(|prefix| tag.starts_with(prefix));
            // And the install staging dirs themselves: `{name}.{pid}`
            // (the `install_parsed` shape) left by a crash between the
            // `create_dir` and the intent write carries no intent
            // file to find — it leaked forever (or blocked a later
            // same-pid install as `StagingBusy`).
            let is_install_staging = tag.rsplit_once('.').is_some_and(|(base, pid)| {
                !base.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())
            });
            if path.join(INTENT_NAME).is_file()
                || tag.starts_with(".gitfetch-")
                || is_crash_scratch
                || is_install_staging
            {
                // Live work is not crash scratch: a concurrent
                // install's cargo build or prebuilt extraction owns
                // this directory, and deleting it out from under the
                // build kills an install that was going fine.
                if is_unlocked_scratch && scratch_owner_is_alive(&staging, &tag) {
                    continue;
                }
                fs::remove_dir_all(&path).map_err(io)?;
                report.discarded_staging.push(tag);
            }
        }
        // Owner locks whose scratch is gone. The lock file outlives
        // the scratch on the normal path — a lock file is a stable
        // inode and is never unlinked under its holder — so the
        // sweep reclaims the ones nothing names any more.
        let owners: Vec<_> = fs::read_dir(&staging)
            .map_err(io)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file())
            .filter(|p| {
                p.file_name()
                    .map(|name| name.to_string_lossy().starts_with(OWNER_PREFIX))
                    .unwrap_or(false)
            })
            .collect();
        for path in owners {
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let Some(tag) = name.strip_prefix(OWNER_PREFIX) else {
                continue;
            };
            if staging.join(tag).exists() {
                continue;
            }
            // Take the lock before removing the file: removing a lock
            // file under its holder would split the lock.
            match SessionLock::acquire(path.clone()) {
                Err(LockError::Held(_)) => continue,
                Ok(guard) => {
                    drop(guard);
                    fs::remove_file(&path).map_err(io)?;
                }
                Err(_) => continue,
            }
        }
        // Backups: the newest retained backup stays for rollback
        // (it survives `open`, so `rollback()` works across
        // processes). The sweep's remaining jobs are crash
        // recovery only: a missing or unparseable current is
        // restored from its backup, and a backup that cannot even
        // be read never rolls anything back, so beside a valid
        // current it is dropped as junk.
        let backup = dir.join(BACKUP_DIR);
        let mut backups: Vec<_> = fs::read_dir(&backup)
            .map_err(io)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        backups.sort();
        for path in backups {
            let Some(tag) = path.file_name().map(|s| s.to_string_lossy().into_owned()) else {
                continue;
            };
            let current_manifest = dir.join(&tag).join(MANIFEST_NAME);
            let current_valid = fs::read(&current_manifest)
                .ok()
                .and_then(|bytes| parse_manifest(&tag, &bytes).ok())
                .is_some();
            if current_valid {
                let backup_manifest = path.join(MANIFEST_NAME);
                let backup_valid = fs::read(&backup_manifest)
                    .ok()
                    .and_then(|bytes| parse_manifest(&tag, &bytes).ok())
                    .is_some();
                if backup_valid {
                    continue;
                }
                fs::remove_dir_all(&path).map_err(io)?;
                report.dropped_backup.push(tag);
            } else {
                if dir.join(&tag).exists() {
                    fs::remove_dir_all(dir.join(&tag)).map_err(io)?;
                }
                fs::rename(&path, dir.join(&tag)).map_err(io)?;
                sync_dir(dir);
                report.restored_from_backup.push(tag);
            }
        }
        Ok((Installer { dir: dir.into() }, report))
    }

    fn io(&self, what: &str, e: std::io::Error) -> InstallError {
        InstallError::Io(format!("{}: {e}", what))
    }

    fn lock(&self) -> Result<SessionLock, InstallError> {
        acquire_install_lock(&self.dir)
    }

    fn installed_manifest(&self, name: &str) -> Option<Manifest> {
        parse_installed_manifest(&self.dir, name).ok()
    }

    /// The enabled set for a READ-MODIFY-WRITE path.
    ///
    /// This used to be `read_enabled_set_or_warn`, which returns an
    /// EMPTY set on any error that is not `NotFound` — and every
    /// caller then inserts one name and writes the whole file back.
    /// A transient EACCES or EIO on `<store>/enabled` therefore
    /// rewrote "p1,p2,p3" as "p3", silently unfencing every other
    /// plugin: the worst possible outcome for the one path that must
    /// never be lossy. A read this function cannot perform is an
    /// error, and the caller aborts with the store untouched.
    fn enabled_set(&self) -> Result<BTreeSet<String>, InstallError> {
        read_enabled_set(&self.dir).map_err(|e| InstallError::Io(format!("read enabled: {e}")))
    }

    fn write_enabled(&self, set: &BTreeSet<String>) -> Result<(), InstallError> {
        let mut body = String::new();
        for name in set {
            body.push_str(name);
            body.push('\n');
        }
        atomic_write(&self.dir.join(ENABLED_NAME), body.as_bytes())
            .map_err(|e| self.io("commit enabled", e))
    }

    /// Install from an absolute existing source dir holding
    /// `wisp-plugin.json` plus the manifest files.
    pub fn install_local(
        &mut self,
        name: &str,
        source_dir: &Path,
        opts: &InstallOpts,
    ) -> Result<InstallOutcome, InstallError> {
        validate_store_name(name)?;
        let manifest = self.read_source_manifest(name, source_dir)?;
        self.install_parsed(name, &manifest, source_dir, opts, false)
    }

    /// Git source installation is intentionally unavailable in the
    /// offline distribution contract. Use `install_local` with an
    /// already-materialized checkout instead.
    pub fn install_git(
        &mut self,
        name: &str,
        _remote: &str,
        _commit: &str,
        _git_binary: &Path,
        _opts: &InstallOpts,
    ) -> Result<InstallOutcome, InstallError> {
        validate_store_name(name)?;
        Err(InstallError::Manifest {
            name: name.to_string(),
            reason: "remote git installation is disabled; use a local checkout".to_string(),
        })
    }

    /// Read + validate a source-dir manifest (shared by the local
    /// and prebuilt flows; both operate on absolute local dirs).
    fn read_source_manifest(
        &self,
        name: &str,
        source_dir: &Path,
    ) -> Result<Manifest, InstallError> {
        if !source_dir.is_absolute() {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "source dir must be an absolute path".to_string(),
            });
        }
        let manifest_bytes =
            fs::read(source_dir.join(MANIFEST_NAME)).map_err(|e| InstallError::Manifest {
                name: name.to_string(),
                reason: format!("cannot read manifest: {e}"),
            })?;
        if manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "manifest past 64 KiB".to_string(),
            });
        }
        let manifest = match parse_json(&manifest_bytes) {
            Ok(value) if cargo_built_entry(&value) => {
                parse_manifest_inner(name, &manifest_bytes, false, false)
            }
            _ => parse_source_manifest(name, &manifest_bytes),
        }?;
        if manifest.name != name {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: format!("manifest names {:?}, requested {name:?}", manifest.name),
            });
        }
        Ok(manifest)
    }

    /// Pin an exact `X.Y.Z` version for a plugin: installs and
    /// upgrades to any other version fail with `PinViolation`.
    /// Pins live in `.pins/<name>` (dot-dir, invisible to `list`).
    pub fn pin(&mut self, name: &str, version: &str) -> Result<(), InstallError> {
        validate_store_name(name)?;
        if parse_triple(version).is_none() {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: format!("pin version {version:?} is not X.Y.Z"),
            });
        }
        let _guard = self.lock()?;
        let pins = self.dir.join(PINS_DIR);
        fs::create_dir_all(&pins).map_err(|e| self.io("create pins", e))?;
        atomic_write(&pins.join(name), format!("{version}\n").as_bytes())
            .map_err(|e| self.io("write pin", e))?;
        Ok(())
    }

    /// Remove a version pin. Idempotent.
    pub fn unpin(&mut self, name: &str) -> Result<(), InstallError> {
        validate_store_name(name)?;
        let _guard = self.lock()?;
        let path = self.dir.join(PINS_DIR).join(name);
        if path.exists() {
            fs::remove_file(&path).map_err(|e| self.io("remove pin", e))?;
            sync_dir(&self.dir.join(PINS_DIR));
        }
        Ok(())
    }

    /// Pin gate: every install and upgrade funnels through
    /// `install_parsed`, so one check covers all flows.
    fn check_pin(&self, name: &str, version: &str) -> Result<(), InstallError> {
        let path = self.dir.join(PINS_DIR).join(name);
        let pinned = match fs::read_to_string(&path) {
            Ok(body) => body,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(self.io("read pin", e)),
        };
        let want = pinned.trim();
        if !want.is_empty() && want != version {
            return Err(InstallError::PinViolation {
                name: name.to_string(),
                want: want.to_string(),
                got: version.to_string(),
            });
        }
        Ok(())
    }

    /// Upgrade ordering gate: installed version must exist and the
    /// new `X.Y.Z` triple must move forward (or sideways with
    /// explicit `allow_downgrade`). Returns the current version.
    fn upgrade_gate(
        &self,
        name: &str,
        manifest: &Manifest,
        allow_downgrade: bool,
    ) -> Result<String, InstallError> {
        let current = self
            .installed_manifest(name)
            .ok_or_else(|| InstallError::UnknownPlugin {
                name: name.to_string(),
            })?;
        let bad_version = |version: &str| InstallError::Manifest {
            name: name.to_string(),
            reason: format!("version {version:?} is not X.Y.Z"),
        };
        let old_top =
            parse_triple(&current.version).ok_or_else(|| bad_version(&current.version))?;
        let new_top =
            parse_triple(&manifest.version).ok_or_else(|| bad_version(&manifest.version))?;
        if new_top < old_top && !allow_downgrade {
            return Err(InstallError::DowngradeDenied {
                name: name.to_string(),
                current: current.version.clone(),
                new: manifest.version.clone(),
            });
        }
        Ok(current.version)
    }

    fn map_upgraded(old_version: String, outcome: InstallOutcome) -> UpgradeOutcome {
        match outcome {
            InstallOutcome::Installed { version } | InstallOutcome::Replaced { version, .. } => {
                UpgradeOutcome::Upgraded {
                    old_version,
                    version,
                }
            }
            InstallOutcome::AlreadyCurrent { version } => {
                UpgradeOutcome::AlreadyCurrent { version }
            }
        }
    }

    /// Upgrade from an absolute source dir. Versions must move
    /// forward; the previous tree is retained for `rollback`.
    pub fn upgrade_local(
        &mut self,
        name: &str,
        source_dir: &Path,
        opts: &UpgradeOpts,
    ) -> Result<UpgradeOutcome, InstallError> {
        let manifest = self.read_source_manifest(name, source_dir)?;
        let old = self.upgrade_gate(name, &manifest, opts.allow_downgrade)?;
        let inner = InstallOpts {
            replace: true,
            fail_after_files: opts.fail_after_files,
        };
        self.install_parsed(name, &manifest, source_dir, &inner, true)
            .map(|outcome| Self::map_upgraded(old, outcome))
    }

    /// Run an operator-supplied absolute `tar` binary.
    fn run_tar(
        &self,
        name: &str,
        tar_binary: &Path,
        args: &[&str],
    ) -> Result<Vec<u8>, InstallError> {
        // `tar` is the one subprocess in the prebuilt-install path, so an
        // unbounded `Command::output()` here is where an operator-supplied
        // binary that hangs can stall the whole install and buffer an
        // arbitrarily large listing. Bounded like every other spawn — and
        // argv-exact: `tar_binary` plus the `-C` and tarball operands are
        // operator-supplied paths, so re-parsing them through `/bin/sh -c`
        // split any one containing a space. The argv runner keeps the
        // deadline, the process-group kill, and the output cap while
        // delivering each operand as exactly one argument.
        let report =
            run_argv_reporting(tar_binary, args, ARCHIVE_TIMEOUT, None, &CancelState::new())
                .map_err(|e| InstallError::Archive {
                    name: name.to_string(),
                    reason: head_line(&format!("{e:?}")),
                })?;
        if report.saturated {
            return Err(InstallError::Archive {
                name: name.to_string(),
                reason: format!(
                    "tar output truncated: {}",
                    head_line(&String::from_utf8_lossy(&report.output))
                ),
            });
        }
        Ok(report.output)
    }

    /// Copy the tarball into private staging while hashing, then
    /// verify: a single read pass, so the hashed bytes and the bytes
    /// every later tar invocation reads are the same object. A swap
    /// of the original path after this point changes nothing — tar
    /// never sees the original path again. `create_new` refuses a
    /// planted temp; the caller removes the copy on every exit.
    fn stage_verified_tarball(
        &self,
        name: &str,
        tarball: &Path,
        expected_sha256: &str,
    ) -> Result<(PathBuf, ScratchOwner), InstallError> {
        let tag = format!(".tarball-{name}.{}", std::process::id());
        // The owner lock is taken before the copy exists: the
        // recovery sweep must never see a staged tarball without an
        // owner, or it would delete a copy another install is still
        // hashing.
        let owner = ScratchOwner::acquire(&self.dir.join(STAGING_DIR), &tag)?;
        let staged = self.dir.join(format!("{STAGING_DIR}/{tag}"));
        let _ = fs::remove_file(&staged);
        let mut src = File::open(tarball).map_err(|e| InstallError::Archive {
            name: name.to_string(),
            reason: format!("cannot read tarball: {e}"),
        })?;
        let mut dst = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)
            .map_err(|e| self.io("stage tarball copy", e))?;
        let mut hasher = Sha256::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = src.read(&mut chunk).map_err(|e| {
                fs::remove_file(&staged).ok();
                self.io("read tarball", e)
            })?;
            if read == 0 {
                break;
            }
            hasher.update(&chunk[..read]);
            if let Err(e) = dst.write_all(&chunk[..read]) {
                fs::remove_file(&staged).ok();
                return Err(self.io("stage tarball copy", e));
            }
        }
        drop(dst);
        if hex_bytes(&hasher.finalize()) != expected_sha256.to_ascii_lowercase() {
            fs::remove_file(&staged).ok();
            return Err(InstallError::ChecksumMismatch {
                name: name.to_string(),
                path: tarball.to_string_lossy().into_owned(),
            });
        }
        Ok((staged, owner))
    }

    /// Verify a local prebuilt tarball and extract it to scratch:
    /// tarball hash first, entry paths gated before extraction,
    /// only manifest-named files staged later. Linux-only
    /// (GNU tar); other platforms stay explicit per EVE-43.
    fn extract_prebuilt(
        &self,
        name: &str,
        tarball: &Path,
        expected_sha256: &str,
        tar_binary: &Path,
    ) -> Result<(PathBuf, ScratchOwner), InstallError> {
        if !tar_binary.is_absolute() {
            return Err(InstallError::Archive {
                name: name.to_string(),
                reason: "tar binary must be an absolute path".to_string(),
            });
        }
        // Hash-then-use is one object, not two lookups: the tarball
        // is read exactly once, into a private verified copy, and
        // every tar invocation below reads the copy. The copy is
        // removed on every exit below.
        let (verified, tarball_owner) =
            self.stage_verified_tarball(name, tarball, expected_sha256)?;
        // List first: every entry must pass the relative-path
        // gate before anything is extracted.
        let tarball_str = verified.to_string_lossy();
        let listing = self
            .run_tar(name, tar_binary, &["-tzf", &tarball_str])
            .inspect_err(|_| {
                fs::remove_file(&verified).ok();
            })?;
        let listing = String::from_utf8_lossy(&listing);
        let names: Vec<&str> = listing.lines().collect();
        for line in &names {
            let trimmed = line.trim_end_matches('/');
            let stripped = trimmed.strip_prefix("./").unwrap_or(trimmed);
            if stripped.is_empty() || stripped == "." {
                continue;
            }
            if line.starts_with('/') || clean_relpath(stripped).is_none() {
                fs::remove_file(&verified).ok();
                return Err(InstallError::Archive {
                    name: name.to_string(),
                    reason: format!("tarball entry escapes: {line:?}"),
                });
            }
        }
        // Then gate entry types: symlink and hardlink members would
        // land in scratch (and directory symlinks would redirect the
        // later manifest-driven walk outside it), so only regular
        // files and directories are admitted. The verbose mode flag
        // is the first byte of each line on every GNU tar and in
        // every locale; both listings enumerate in archive order, so
        // names pair by index for the error below.
        let verbose = self
            .run_tar(name, tar_binary, &["-tzvf", &tarball_str])
            .inspect_err(|_| {
                fs::remove_file(&verified).ok();
            })?;
        let verbose = String::from_utf8_lossy(&verbose);
        let flags: Vec<&str> = verbose.lines().collect();
        if flags.len() != names.len() {
            fs::remove_file(&verified).ok();
            return Err(InstallError::Archive {
                name: name.to_string(),
                reason: "tarball listing is inconsistent".to_string(),
            });
        }
        for (index, flag) in flags.iter().enumerate() {
            if !matches!(flag.as_bytes().first(), Some(b'-') | Some(b'd')) {
                let entry = names.get(index).unwrap_or(flag);
                fs::remove_file(&verified).ok();
                return Err(InstallError::Archive {
                    name: name.to_string(),
                    reason: format!("tarball entry is not a file or directory: {entry:?}"),
                });
            }
        }
        let scratch_tag = format!(".preextract-{name}.{}", std::process::id());
        // The owner lock is taken before the scratch exists, for the
        // same reason the staged tarball takes one: the extraction
        // runs outside the install lock, so the sweep cannot tell a
        // live extraction from a crashed one by the lock alone.
        let scratch_owner = ScratchOwner::acquire(&self.dir.join(STAGING_DIR), &scratch_tag)?;
        let scratch = self.dir.join(format!("{STAGING_DIR}/{scratch_tag}"));
        if scratch.exists() {
            fs::remove_dir_all(&scratch).map_err(|e| self.io("clear prebuilt scratch", e))?;
        }
        fs::create_dir(&scratch).map_err(|e| self.io("create prebuilt scratch", e))?;
        let scratch_str = scratch.to_string_lossy();
        if let Err(error) = self.run_tar(
            name,
            tar_binary,
            &["-xzf", &tarball_str, "-C", &scratch_str],
        ) {
            fs::remove_dir_all(&scratch).ok();
            fs::remove_file(&verified).ok();
            return Err(error);
        }
        fs::remove_file(&verified).ok();
        drop(tarball_owner);
        Ok((scratch, scratch_owner))
    }

    /// Install from a local `.tar.gz` prebuilt holding
    /// `wisp-plugin.json` plus files, hash-gated by
    /// `expected_sha256` (hex of the tarball itself).
    pub fn install_prebuilt(
        &mut self,
        name: &str,
        tarball: &Path,
        expected_sha256: &str,
        tar_binary: &Path,
        opts: &InstallOpts,
    ) -> Result<InstallOutcome, InstallError> {
        // The store-name gate runs before any name is joined to
        // disk: without it, a manifest name like `../../../x` passes
        // the id check and the staged-tarball copy, the scratch dir,
        // and their cleanups all happen outside the store.
        validate_store_name(name)?;
        let (scratch, owner) = self.extract_prebuilt(name, tarball, expected_sha256, tar_binary)?;
        let manifest = self
            .read_source_manifest(name, &scratch)
            .and_then(|mut manifest| {
                self.admit_built_entry(name, &mut manifest, &scratch)?;
                Ok(manifest)
            });
        let outcome = match manifest {
            Ok(manifest) => self.install_parsed(name, &manifest, &scratch, opts, false),
            Err(error) => Err(error),
        };
        fs::remove_dir_all(&scratch).ok();
        drop(owner);
        outcome
    }

    /// Admits a prebuilt cargo entry: the bundle carries the built
    /// `bin/<binary>` (hashes recorded now, exactly like a local
    /// cargo build), so the installed tree lists it like any other
    /// installed cargo plugin.
    fn admit_built_entry(
        &self,
        name: &str,
        manifest: &mut Manifest,
        scratch: &Path,
    ) -> Result<(), InstallError> {
        let Some(binary) = manifest.cargo_binary.clone() else {
            return Ok(());
        };
        let entry_path = format!("bin/{binary}");
        if manifest.entry != entry_path {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "\"entry\" must be \"bin/<cargo.binary>\"".to_string(),
            });
        }
        let staged = scratch.join(&entry_path);
        let meta = fs::symlink_metadata(&staged).map_err(|error| InstallError::Manifest {
            name: name.to_string(),
            reason: format!("bundle is missing built entry {entry_path:?}: {error}"),
        })?;
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: format!("built entry {entry_path:?} is not a regular file"),
            });
        }
        let hash = sha256_file(&staged).map_err(|error| self.io("hash built entry", error))?;
        manifest.files.push(ManifestFile {
            path: entry_path,
            sha256: hash,
        });
        Ok(())
    }

    /// Upgrade from a local prebuilt tarball. Same ordering and
    /// pin gates as `upgrade_local`; the previous tree is retained
    /// for `rollback`.
    pub fn upgrade_prebuilt(
        &mut self,
        name: &str,
        tarball: &Path,
        expected_sha256: &str,
        tar_binary: &Path,
        opts: &UpgradeOpts,
    ) -> Result<UpgradeOutcome, InstallError> {
        // The store-name gate runs before any name is joined to
        // disk: without it, a manifest name like `../../../x` passes
        // the id check and the staged-tarball copy, the scratch dir,
        // and their cleanups all happen outside the store.
        validate_store_name(name)?;
        let (scratch, owner) = self.extract_prebuilt(name, tarball, expected_sha256, tar_binary)?;
        let manifest = self
            .read_source_manifest(name, &scratch)
            .and_then(|mut manifest| {
                self.admit_built_entry(name, &mut manifest, &scratch)?;
                Ok(manifest)
            });
        let outcome = match manifest {
            Ok(manifest) => {
                let old = self.upgrade_gate(name, &manifest, opts.allow_downgrade)?;
                let inner = InstallOpts {
                    replace: true,
                    fail_after_files: opts.fail_after_files,
                };
                self.install_parsed(name, &manifest, &scratch, &inner, true)
                    .map(|outcome| Self::map_upgraded(old, outcome))
            }
            Err(error) => Err(error),
        };
        fs::remove_dir_all(&scratch).ok();
        drop(owner);
        outcome
    }

    /// Build a local cargo project in scratch and stage the built
    /// binary at the manifest `entry`: the project manifest
    /// carries `"cargo": {"binary": "<name>"}`, `entry` is
    /// `bin/<name>` (built, never listed), and only that plus the
    /// source files enter the install. The exact build command is
    /// recorded approved+ran — the explicit `install_cargo` call
    /// is the lifecycle approval — so `enable` works immediately.
    /// Builds run `--offline` (plus `--locked` with a lockfile):
    /// never the network.
    fn build_cargo(
        &self,
        name: &str,
        project_dir: &Path,
        cargo_binary: &Path,
    ) -> Result<(Manifest, PathBuf, ScratchOwner), InstallError> {
        if !cargo_binary.is_absolute() {
            return Err(InstallError::Cargo {
                name: name.to_string(),
                head: "cargo binary must be an absolute path".to_string(),
            });
        }
        if !project_dir.is_absolute() {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "project dir must be an absolute path".to_string(),
            });
        }
        let manifest_bytes =
            fs::read(project_dir.join(MANIFEST_NAME)).map_err(|e| InstallError::Manifest {
                name: name.to_string(),
                reason: format!("cannot read manifest: {e}"),
            })?;
        if manifest_bytes.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "manifest past 64 KiB".to_string(),
            });
        }
        // The built binary does not exist yet, so the entry check
        // waits until after the build.
        let mut manifest = parse_manifest_inner(name, &manifest_bytes, false, false)?;
        if manifest.name != name {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: format!("manifest names {:?}, requested {name:?}", manifest.name),
            });
        }
        let value = parse_json(&manifest_bytes).map_err(|e| InstallError::Manifest {
            name: name.to_string(),
            reason: format!("not JSON: {e}"),
        })?;
        let cargo_bin = value
            .get("cargo")
            .and_then(|c| c.get("binary"))
            .and_then(JVal::as_str)
            .unwrap_or("");
        if cargo_bin.is_empty() || cargo_bin.contains('/') || clean_relpath(cargo_bin).is_none() {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "\"cargo.binary\" must name a single file".to_string(),
            });
        }
        if manifest.entry != format!("bin/{cargo_bin}") {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: format!("cargo entry must be \"bin/{cargo_bin}\" (built, never listed)"),
            });
        }
        if manifest.files.iter().any(|f| f.path == manifest.entry) {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "cargo entry must be built, not listed".to_string(),
            });
        }
        // Scratch copy keeps the source pristine; stale `target/`
        // never enters.
        let scratch_tag = format!(".cargobuild-{name}.{}", std::process::id());
        // The owner lock is taken before the scratch exists: the
        // build runs outside the install lock, so a second `wisp
        // plugin` command would otherwise reclaim this scratch while
        // `cargo build` is still writing into it.
        let owner = ScratchOwner::acquire(&self.dir.join(STAGING_DIR), &scratch_tag)?;
        let scratch = self.dir.join(format!("{STAGING_DIR}/{scratch_tag}"));
        if scratch.exists() {
            fs::remove_dir_all(&scratch).map_err(|e| self.io("clear cargo scratch", e))?;
        }
        copy_dir(project_dir, &scratch).map_err(|e| self.io("copy cargo project", e))?;
        let cleanup = |s: &Path| {
            fs::remove_dir_all(s).ok();
        };
        // Build outside the install lock (compilers can wait);
        // locking starts at staging.
        let mut args = vec!["build", "--offline"];
        let locked = scratch.join("Cargo.lock").is_file();
        if locked {
            args.push("--locked");
        }
        // The build is bounded exactly as the declared build scripts are:
        // an unbounded `Command::output()` here blocked an install forever
        // on a build that hung and buffered unbounded stdout/stderr, while
        // `docs/community/plugin-guide.md:109` promises "Build timeout: 30
        // seconds" for the whole install path. Argv-exact for the same
        // reason as `run_tar`: the scratch dir and the plugin dir the
        // operator names are paths, not shell text.
        let report = run_argv_reporting(
            cargo_binary,
            &args,
            BUILD_TIMEOUT,
            Some(&scratch),
            &CancelState::new(),
        )
        .map_err(|e| InstallError::Cargo {
            name: name.to_string(),
            head: head_line(&format!("{e:?}")),
        })?;
        // A kill at the output cap is the only outcome the race reports as
        // a result, and it means the build never produced a binary: the
        // bytes are a prefix, so approval must not read them as success.
        if report.saturated {
            cleanup(&scratch);
            return Err(InstallError::Cargo {
                name: name.to_string(),
                head: head_line(&String::from_utf8_lossy(&report.output)),
            });
        }
        let built = scratch.join("target/debug").join(cargo_bin);
        let bytes = fs::read(&built).map_err(|e| {
            cleanup(&scratch);
            InstallError::Cargo {
                name: name.to_string(),
                head: format!("built binary missing: {e}"),
            }
        })?;
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let hash = hex_bytes(&hasher.finalize());
        let dest = scratch.join(&manifest.entry);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                cleanup(&scratch);
                self.io("create staged bin parents", e)
            })?;
        }
        if let Err(e) = fs::write(&dest, &bytes) {
            cleanup(&scratch);
            return Err(self.io("stage built binary", e));
        }
        // `write` creates 0666&~umask: restore the built
        // executable bit so the staged entry runs.
        let perms = fs::metadata(&built).map_err(|e| {
            cleanup(&scratch);
            self.io("stat built binary", e)
        })?;
        if let Err(e) = fs::set_permissions(&dest, perms.permissions()) {
            cleanup(&scratch);
            return Err(self.io("chmod staged binary", e));
        }
        manifest.files.push(ManifestFile {
            path: manifest.entry.clone(),
            sha256: hash,
        });
        let script = if locked {
            "cargo build --offline --locked"
        } else {
            "cargo build --offline"
        };
        let mut script_hasher = Sha256::new();
        script_hasher.update(script.as_bytes());
        manifest.build = Some(BuildSpec {
            script: script.to_string(),
            script_sha256: hex_bytes(&script_hasher.finalize()),
            approved: true,
            ran: true,
        });
        Ok((manifest, scratch, owner))
    }

    /// Install from a local cargo project (see `build_cargo`).
    pub fn install_cargo(
        &mut self,
        name: &str,
        project_dir: &Path,
        cargo_binary: &Path,
        opts: &InstallOpts,
    ) -> Result<InstallOutcome, InstallError> {
        // Gate before the cargo build scratch dir is built from
        // `name` (see install_prebuilt for the same ordering).
        validate_store_name(name)?;
        let (manifest, scratch, owner) = self.build_cargo(name, project_dir, cargo_binary)?;
        let outcome = self.install_parsed(name, &manifest, &scratch, opts, false);
        fs::remove_dir_all(&scratch).ok();
        drop(owner);
        outcome
    }

    /// Upgrade from a local cargo project. Same ordering and pin
    /// gates as `upgrade_local`; the previous tree is retained for
    /// `rollback`.
    pub fn upgrade_cargo(
        &mut self,
        name: &str,
        project_dir: &Path,
        cargo_binary: &Path,
        opts: &UpgradeOpts,
    ) -> Result<UpgradeOutcome, InstallError> {
        validate_store_name(name)?;
        let (manifest, scratch, owner) = self.build_cargo(name, project_dir, cargo_binary)?;
        let old = self.upgrade_gate(name, &manifest, opts.allow_downgrade)?;
        let inner = InstallOpts {
            replace: true,
            fail_after_files: opts.fail_after_files,
        };
        let outcome = self
            .install_parsed(name, &manifest, &scratch, &inner, true)
            .map(|outcome| Self::map_upgraded(old, outcome));
        fs::remove_dir_all(&scratch).ok();
        drop(owner);
        outcome
    }

    /// Roll back to the retained backup: swaps the current tree
    /// with the previous one under the install lock. The
    /// `enabled` set is untouched and the backup manifest
    /// carries its own approval state, so rolled-back
    /// build-script plugins enable immediately. A second
    /// rollback toggles back (one generation only, documented).
    pub fn rollback(&mut self, name: &str) -> Result<RollbackOutcome, InstallError> {
        validate_store_name(name)?;
        let _guard = self.lock()?;
        let backup = self.dir.join(BACKUP_DIR).join(name);
        if !backup.is_dir() {
            return Err(InstallError::RollbackUnavailable {
                name: name.to_string(),
            });
        }
        // Never swap in garbage: the backup manifest must parse.
        let manifest_bytes =
            fs::read(backup.join(MANIFEST_NAME)).map_err(|e| self.io("read backup manifest", e))?;
        let manifest = parse_manifest(name, &manifest_bytes)?;
        let current = self.dir.join(name);
        if current.exists() {
            let aside = self.dir.join(format!(
                "{STAGING_DIR}/.rollback-{name}.{}",
                std::process::id()
            ));
            if aside.exists() {
                fs::remove_dir_all(&aside).map_err(|e| self.io("clear rollback aside", e))?;
            }
            fs::rename(&current, &aside).map_err(|e| self.io("park current", e))?;
            if let Err(error) = fs::rename(&backup, &current) {
                fs::rename(&aside, &current).ok();
                return Err(self.io("restore backup", error));
            }
            if let Err(error) = fs::rename(&aside, &backup) {
                fs::rename(&current, &backup).ok();
                fs::rename(&aside, &current).ok();
                return Err(self.io("park newer", error));
            }
        } else if fs::rename(&backup, &current).is_err() {
            return Err(self.io("restore backup", std::io::Error::other("rename failed")));
        }
        sync_dir(&self.dir);
        Ok(RollbackOutcome::RolledBack {
            version: manifest.version,
        })
    }

    /// Shared stage → verify → commit core. `keep_backup` retains
    /// the previous tree for `rollback` (upgrades); fresh installs
    /// drop it. Pin violations are refused before staging.
    fn install_parsed(
        &mut self,
        name: &str,
        manifest: &Manifest,
        source_dir: &Path,
        opts: &InstallOpts,
        keep_backup: bool,
    ) -> Result<InstallOutcome, InstallError> {
        validate_store_name(name)?;
        let _guard = self.lock()?;
        self.check_pin(name, &manifest.version)?;
        if self.dir.join(BACKUP_DIR).join(name).exists() {
            // A backup without a live current is an unrestored
            // crash leftover — `Installer::open` is the only thing
            // allowed to resolve it, and installing over it would
            // discard recovery material. A retained backup
            // beside a live current is never removed here: the
            // deletion happens at the commit point, just before
            // the current tree is parked as the new backup, so a
            // refused or failed install (AlreadyCurrent, Conflict,
            // checksum abort...) keeps the rollback material it
            // did not supersede.
            if self.installed_manifest(name).is_none() {
                return Err(InstallError::StagingBusy {
                    name: name.to_string(),
                });
            }
        }
        // Conflict / idempotence against the current install.
        let old = self.installed_manifest(name);
        if let Some(ref current) = old {
            let same = current.version == manifest.version
                && current.files == manifest.files
                && current.build.as_ref().map(|b| &b.script)
                    == manifest.build.as_ref().map(|b| &b.script);
            if same {
                return Ok(InstallOutcome::AlreadyCurrent {
                    version: current.version.clone(),
                });
            }
            if !opts.replace {
                return Err(InstallError::Conflict {
                    name: name.to_string(),
                    detail: format!(
                        "installed version {:?} differs; pass replace:true to swap",
                        current.version
                    ),
                });
            }
        }
        // Stage: fresh dir + intent first (fsynced), then files.
        let staging = self
            .dir
            .join(STAGING_DIR)
            .join(format!("{name}.{}", std::process::id()));
        if staging.exists() {
            return Err(InstallError::StagingBusy {
                name: name.to_string(),
            });
        }
        fs::create_dir(&staging).map_err(|e| self.io("create staging", e))?;
        if let Err(error) = clamp_staging_dir(&staging) {
            fs::remove_dir_all(&staging).ok();
            return Err(self.io("clamp staging", error));
        }
        let intent = format!("{{\"name\":{name:?},\"version\":{:?}}}", manifest.version);
        fs::write(staging.join(INTENT_NAME), intent.as_bytes())
            .map_err(|e| self.io("write intent", e))?;
        File::open(staging.join(INTENT_NAME))
            .and_then(|f| f.sync_all())
            .map_err(|e| self.io("fsync intent", e))?;
        sync_dir(&staging);
        let staged = self.stage_files(name, manifest, source_dir, &staging, opts);
        if let Err(error) = staged {
            fs::remove_dir_all(&staging).ok();
            return Err(error);
        }
        // Verify: re-hash staged bytes against the manifest (the
        // copy itself is the accused, not the source).
        for file in &manifest.files {
            let staged_path = staging.join(&file.path);
            let hash = sha256_file(&staged_path).map_err(|e| self.io("re-hash staged", e))?;
            if hash != file.sha256 {
                fs::remove_dir_all(&staging).ok();
                return Err(InstallError::ChecksumMismatch {
                    name: name.to_string(),
                    path: file.path.clone(),
                });
            }
        }
        // Commit: current aside, staging in, fsync, drop backup.
        // A crash between the renames leaves backup + invalid
        // current, which the next open() restores (reported).
        let current = self.dir.join(name);
        let had_current = current.exists();
        let backup = self.dir.join(BACKUP_DIR).join(name);
        if had_current {
            // Supersede the retained backup exactly here, at the
            // point of no return: everything before this (pin,
            // idempotence, conflict, staging, verify) can still
            // refuse and must not destroy rollback material.
            // One generation only — the parked current becomes the
            // new backup. A crash between the removal and the
            // rename leaves a valid current with no backup, which
            // reopen reports on only by statement of rollback
            // absence, never by deleting the working tree.
            if backup.exists() {
                fs::remove_dir_all(&backup).map_err(|e| self.io("supersede retained backup", e))?;
                sync_dir(&self.dir.join(BACKUP_DIR));
            }
            fs::rename(&current, &backup).map_err(|e| self.io("park current", e))?;
        }
        let committed = fs::rename(&staging, &current);
        if let Err(error) = committed {
            // Best-effort restore; the sweep is authoritative.
            if had_current {
                fs::rename(&backup, &current).ok();
            }
            return Err(self.io("commit staging", error));
        }
        // Manifest on disk carries install-time approval state:
        // declared-but-unapproved stays Pending through reopen.
        sync_dir(&self.dir);
        if backup.exists() && !keep_backup {
            // Best-effort: the commit above already succeeded, so a
            // cleanup failure must not report the install as failed.
            // The survivor is a parseable retained backup (the next
            // open() keeps it for rollback and the next supersede
            // or remove() at the commit point clears it), never a
            // half-removed tree.
            fs::remove_dir_all(&backup).ok();
            sync_dir(&self.dir);
        }
        let old_version = old.map(|m| m.version);
        Ok(match old_version {
            Some(old_version) => InstallOutcome::Replaced {
                old_version,
                version: manifest.version.clone(),
            },
            None => InstallOutcome::Installed {
                version: manifest.version.clone(),
            },
        })
    }

    /// Copy + hash every manifest file into staging. Only
    /// manifest-named files move — dot-scripts, hooks, and
    /// `postinstall` decoys ride along as inert hashed data or
    /// not at all; nothing executes here.
    fn stage_files(
        &self,
        name: &str,
        manifest: &Manifest,
        source_dir: &Path,
        staging: &Path,
        opts: &InstallOpts,
    ) -> Result<(), InstallError> {
        let mut staged_bytes: u64 = 0;
        for (index, file) in manifest.files.iter().enumerate() {
            if let Some(limit) = opts.fail_after_files {
                if index >= limit {
                    return Err(InstallError::Io(format!(
                        "test hook: failing after {limit} files"
                    )));
                }
            }
            let source = source_dir.join(&file.path);
            let meta = fs::symlink_metadata(&source).map_err(|e| InstallError::Manifest {
                name: name.to_string(),
                reason: format!("cannot stat {:?}: {e}", file.path),
            })?;
            if !meta.is_file() {
                return Err(InstallError::Manifest {
                    name: name.to_string(),
                    reason: format!("{:?} is not a regular file", file.path),
                });
            }
            if meta.len() > MAX_FILE_BYTES {
                return Err(InstallError::TooLarge {
                    name: name.to_string(),
                    path: file.path.clone(),
                });
            }
            staged_bytes = staged_bytes.saturating_add(meta.len());
            if staged_bytes > MAX_INSTALL_BYTES {
                return Err(InstallError::TooLarge {
                    name: name.to_string(),
                    path: file.path.clone(),
                });
            }
            let bytes = fs::read(&source).map_err(|e| self.io("read source file", e))?;
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            if hex_bytes(&hasher.finalize()) != file.sha256 {
                return Err(InstallError::ChecksumMismatch {
                    name: name.to_string(),
                    path: file.path.clone(),
                });
            }
            let dest = staging.join(&file.path);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).map_err(|e| self.io("create staged parents", e))?;
            }
            fs::write(&dest, &bytes).map_err(|e| self.io("write staged file", e))?;
            // Faithful copy: `write` creates 0666&~umask, so
            // restore the source mode (built entries stay
            // executable, plain sources stay plain).
            let perms = fs::metadata(&source).map_err(|e| self.io("stat source file", e))?;
            fs::set_permissions(&dest, perms.permissions())
                .map_err(|e| self.io("chmod staged file", e))?;
        }
        // Installed manifest: same content, so checksums hold.
        let manifest_json = render_manifest(manifest);
        fs::write(staging.join(MANIFEST_NAME), manifest_json.as_bytes())
            .map_err(|e| self.io("write staged manifest", e))?;
        Ok(())
    }

    /// Approve the installed manifest's build script and run it.
    /// Approval is per install: any script change voids it
    /// (`BuildDenied`) until re-install + re-approval.
    pub fn approve_build(&mut self, name: &str) -> Result<Vec<u8>, InstallError> {
        let _guard = self.lock()?;
        let manifest =
            self.installed_manifest(name)
                .ok_or_else(|| InstallError::UnknownPlugin {
                    name: name.to_string(),
                })?;
        let Some(build) = manifest.build.clone() else {
            return Err(InstallError::Manifest {
                name: name.to_string(),
                reason: "no build script declared".to_string(),
            });
        };
        let mut hasher = Sha256::new();
        hasher.update(build.script.as_bytes());
        if hex_bytes(&hasher.finalize()) != build.script_sha256 {
            return Err(InstallError::BuildDenied {
                name: name.to_string(),
            });
        }
        if build.ran && build.approved {
            return Ok(Vec::new());
        }
        let cancel = CancelState::new();
        // A saturated run is killed at the output cap, not completed: the
        // bytes are a prefix and a marker. Recording approval for it would
        // let `enable` pass on a plugin whose build never produced a
        // binary, so the report (not just the bytes) is what approval reads.
        let report = run_command_reporting(
            &build.script,
            BUILD_TIMEOUT,
            Some(&self.dir.join(name)),
            &cancel,
        )
        .map_err(|e| InstallError::BuildFailed {
            name: name.to_string(),
            head: head_line(&format!("{e:?}")),
        })?;
        if report.saturated {
            return Err(InstallError::BuildFailed {
                name: name.to_string(),
                head: format!(
                    "build output passed the {} byte cap, so the build was killed \
                     before it finished; quiet the script or raise the cap",
                    bash::MAX_OUTPUT_BYTES
                ),
            });
        }
        let output = report.output;
        // Record approval + ran atomically so reopen agrees.
        let mut updated = manifest.clone();
        if let Some(spec) = updated.build.as_mut() {
            spec.approved = true;
            spec.ran = true;
        }
        atomic_write(
            &self.dir.join(name).join(MANIFEST_NAME),
            render_manifest(&updated).as_bytes(),
        )
        .map_err(|e| self.io("commit approved manifest", e))?;
        Ok(output)
    }

    /// Enable an installed plugin. Refuses `BuildPending`
    /// (declared script, not approved+built) with an actionable
    /// error. Idempotent.
    pub fn enable(&mut self, name: &str) -> Result<EnableOutcome, InstallError> {
        let _guard = self.lock()?;
        let manifest =
            self.installed_manifest(name)
                .ok_or_else(|| InstallError::UnknownPlugin {
                    name: name.to_string(),
                })?;
        if let Some(build) = &manifest.build {
            if !build.approved || !build.ran {
                return Err(InstallError::BuildPending {
                    name: name.to_string(),
                });
            }
            // The recorded hash must still match the script: if the
            // installed manifest's script was edited after approval,
            // activation will refuse forever with BuildDenied, so
            // enabling it would report Enabled for a plugin that
            // can never load. Reject here with the same verdict
            // activation will give, rather than masking it.
            let mut hasher = Sha256::new();
            hasher.update(build.script.as_bytes());
            if hex_bytes(&hasher.finalize()) != build.script_sha256 {
                return Err(InstallError::BuildDenied {
                    name: name.to_string(),
                });
            }
        }
        let mut set = self.enabled_set()?;
        if !set.insert(name.to_string()) {
            return Ok(EnableOutcome::Already);
        }
        self.write_enabled(&set)?;
        Ok(EnableOutcome::Enabled)
    }

    /// Disable. Idempotent: disabling a disabled plugin reports
    /// `Already`; unknown names are `UnknownPlugin` (typos must
    /// not silently pass).
    pub fn disable(&mut self, name: &str) -> Result<DisableOutcome, InstallError> {
        let _guard = self.lock()?;
        if self.installed_manifest(name).is_none() {
            return Err(InstallError::UnknownPlugin {
                name: name.to_string(),
            });
        }
        let mut set = self.enabled_set()?;
        if !set.remove(name) {
            return Ok(DisableOutcome::Already);
        }
        self.write_enabled(&set)?;
        Ok(DisableOutcome::Disabled)
    }

    /// Remove. Idempotent: absent plugins report `Absent`
    /// successfully. Enabled plugins are disabled first, in the
    /// same atomic `enabled` rewrite.
    pub fn remove(&mut self, name: &str) -> Result<RemoveOutcome, InstallError> {
        validate_store_name(name)?;
        let _guard = self.lock()?;
        let current = self.dir.join(name);
        let backup = self.dir.join(BACKUP_DIR).join(name);
        let pin = self.dir.join(PINS_DIR).join(name);
        let existed = current.exists();
        if !existed {
            // Still scrub a stray enabled entry, retained backup,
            // and pin file. The pin file is the one that would
            // otherwise survive a `remove` and turn the next
            // `add`/`update` into a permanent `PinViolation` with
            // no CLI command to clear it (the pin subsystem is
            // only reachable through the library). `Installer::open`
            // never sweeps `.pins` either, so a stray pin
            // installed by hand has the same lifetime. Drop it
            // here so `remove` is the single, complete teardown.
            let mut set = self.enabled_set()?;
            if set.remove(name) {
                self.write_enabled(&set)?;
            }
            if backup.exists() {
                fs::remove_dir_all(&backup).map_err(|e| self.io("remove retained backup", e))?;
                sync_dir(&self.dir.join(BACKUP_DIR));
            }
            if pin.exists() {
                fs::remove_file(&pin).map_err(|e| self.io("remove pin", e))?;
                sync_dir(&self.dir.join(PINS_DIR));
            }
            return Ok(RemoveOutcome::Absent);
        }
        let mut set = self.enabled_set()?;
        if set.remove(name) {
            self.write_enabled(&set)?;
        }
        if backup.exists() {
            fs::remove_dir_all(&backup).map_err(|e| self.io("remove retained backup", e))?;
            sync_dir(&self.dir.join(BACKUP_DIR));
        }
        if pin.exists() {
            fs::remove_file(&pin).map_err(|e| self.io("remove pin", e))?;
            sync_dir(&self.dir.join(PINS_DIR));
        }
        fs::remove_dir_all(&current).map_err(|e| self.io("remove tree", e))?;
        sync_dir(&self.dir);
        Ok(RemoveOutcome::Removed)
    }

    /// Read-only status for hosts.
    pub fn status(&self, name: &str) -> Result<PluginStatus, InstallError> {
        PluginInspector::new(&self.dir).status(name)
    }

    /// Read-only listing, sorted by name. Invalid trees are included
    /// with `abi_valid=false` and a bounded diagnostic instead of
    /// silently disappearing from operator-facing status.
    pub fn list(&self) -> Vec<PluginStatus> {
        PluginInspector::new(&self.dir).list()
    }
}

/// Re-render a manifest (install-time approval state included) so
/// the on-disk copy stays checksum-consistent: `files` hashes
/// cover source files only, and this rendering preserves them.
fn render_manifest(manifest: &Manifest) -> String {
    fn esc(text: &str) -> String {
        let mut out = String::with_capacity(text.len() + 2);
        out.push('"');
        for ch in text.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                c if (c as u32) < 0x20 => {
                    out.push_str(&format!("\\u{:04x}", c as u32));
                }
                c => out.push(c),
            }
        }
        out.push('"');
        out
    }
    let mut out = String::from("{\"name\":");
    out.push_str(&esc(&manifest.name));
    out.push_str(",\"version\":");
    out.push_str(&esc(&manifest.version));
    out.push_str(",\"entry\":");
    out.push_str(&esc(&manifest.entry));
    out.push_str(",\"files\":[");
    for (index, file) in manifest.files.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str("{\"path\":");
        out.push_str(&esc(&file.path));
        out.push_str(",\"sha256\":");
        out.push_str(&esc(&file.sha256));
        out.push('}');
    }
    out.push(']');
    if let Some(abi) = &manifest.abi {
        fn contribution_kind(kind: pluginapi::registry::ContributionKind) -> &'static str {
            use pluginapi::registry::{ContributionKind, HookClass};
            match kind {
                ContributionKind::Tool => "tool",
                ContributionKind::Provider => "provider",
                ContributionKind::Hook(HookClass::Advisory) => "hook",
                ContributionKind::Hook(HookClass::Permission) => "hook:permission",
                ContributionKind::Hook(HookClass::Observer) => "hook:observer",
            }
        }
        fn param_kind(kind: pluginapi::approval::ParamKind) -> &'static str {
            use pluginapi::approval::ParamKind;
            match kind {
                ParamKind::String => "string",
                ParamKind::Integer => "integer",
                ParamKind::Number => "number",
                ParamKind::Boolean => "boolean",
                ParamKind::Json => "json",
            }
        }
        out.push_str(",\"abi\":{\"protocol\":");
        out.push_str(&esc(&abi.protocol));
        out.push_str(",\"contributions\":[");
        for (index, contribution) in abi.contributions.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str("{\"kind\":");
            out.push_str(&esc(contribution_kind(contribution.kind)));
            out.push_str(",\"name\":");
            out.push_str(&esc(&contribution.name));
            // A provider's declared catalog must survive the install:
            // the installed manifest is what every re-read parses, and
            // dropping `models` here undeclares it. Emitted only when
            // non-empty — absent means undeclared, while a
            // present-but-empty list is an author error at parse.
            if contribution.kind == pluginapi::registry::ContributionKind::Provider
                && !contribution.models.is_empty()
            {
                out.push_str(",\"models\":[");
                for (model_index, model) in contribution.models.iter().enumerate() {
                    if model_index > 0 {
                        out.push(',');
                    }
                    out.push_str(&esc(model));
                }
                out.push(']');
            }
            out.push('}');
        }
        out.push_str("],\"tools\":[");
        for (index, tool) in abi.tools.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str("{\"name\":");
            out.push_str(&esc(&tool.name));
            out.push_str(",\"description\":");
            out.push_str(&esc(&tool.description));
            out.push_str(",\"params\":{\"required\":[");
            for (field_index, field) in tool.params.required.iter().enumerate() {
                if field_index > 0 {
                    out.push(',');
                }
                out.push_str("{\"name\":");
                out.push_str(&esc(&field.name));
                out.push_str(",\"kind\":");
                out.push_str(&esc(param_kind(field.kind)));
                out.push('}');
            }
            out.push_str("],\"optional\":[");
            for (field_index, field) in tool.params.optional.iter().enumerate() {
                if field_index > 0 {
                    out.push(',');
                }
                out.push_str("{\"name\":");
                out.push_str(&esc(&field.name));
                out.push_str(",\"kind\":");
                out.push_str(&esc(param_kind(field.kind)));
                out.push('}');
            }
            out.push_str("]}");
            // Tool result shaping re-emits only when non-default, so an
            // unshaped manifest serializes byte-identically to before.
            emit_shaping(&mut out, &tool.shaping);
            out.push('}');
        }
        out.push_str("],\"args\":[");
        for (index, arg) in abi.args.iter().enumerate() {
            if index > 0 {
                out.push(',');
            }
            out.push_str(&esc(arg));
        }
        out.push_str("]}");
    }
    if let Some(binary) = &manifest.cargo_binary {
        out.push_str(",\"cargo\":{\"binary\":");
        out.push_str(&esc(binary));
        out.push('}');
    }
    if let Some(build) = &manifest.build {
        out.push_str(",\"build\":{\"script\":");
        out.push_str(&esc(&build.script));
        out.push_str(",\"script_sha256\":");
        out.push_str(&esc(&build.script_sha256));
        out.push_str(",\"approved\":");
        out.push_str(if build.approved { "true" } else { "false" });
        out.push_str(",\"ran\":");
        out.push_str(if build.ran { "true" } else { "false" });
        out.push('}');
    }
    out.push('}');
    out
}

/// Tool result shaping fields re-emit only when non-default, so an
/// unshaped manifest serializes byte-identically to before the field
/// existed. Field order is fixed: `toModelOutput`, `offloadContent`,
/// `endsTurn`, `deferred`.
fn emit_shaping(out: &mut String, shaping: &pluginapi::approval::ToolShaping) {
    use pluginapi::approval::{ModelOutputShape, OffloadFallback};
    match &shaping.model_output {
        ModelOutputShape::Full => {}
        ModelOutputShape::JsonFields(fields) => {
            out.push_str(",\"toModelOutput\":[");
            for (index, field) in fields.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                out.push_str(&provider::esc(field));
            }
            out.push(']');
        }
    }
    if let Some(offload) = &shaping.offload {
        out.push_str(",\"offloadContent\":{\"maxBytes\":");
        out.push_str(&offload.max_bytes.to_string());
        out.push_str(",\"fallback\":");
        out.push_str(match offload.fallback {
            OffloadFallback::Inline => "\"inline\"",
            OffloadFallback::Summary => "\"summary\"",
        });
        out.push('}');
    }
    if shaping.ends_turn {
        out.push_str(",\"endsTurn\":true");
    }
    if shaping.deferred {
        out.push_str(",\"deferred\":true");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn staging_clamp_is_owner_only_even_under_a_permissive_umask() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "wisp-install-clamp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let staging = root.join("plugin.123");
        std::fs::create_dir(&staging).unwrap();
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o777)).unwrap();
        clamp_staging_dir(&staging).expect("clamp succeeds");
        let mode = std::fs::metadata(&staging).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o700,
            "staging is owner-only after the clamp: {mode:o}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn relpath_gate() {
        assert_eq!(clean_relpath("bin/tool"), Some("bin/tool".to_string()));
        assert_eq!(clean_relpath("/abs"), None);
        assert_eq!(clean_relpath("../up"), None);
        assert_eq!(clean_relpath("a/./b"), None);
        assert_eq!(clean_relpath(""), None);
    }

    #[test]
    fn manifest_rejects() {
        let bad = parse_manifest("p", b"{}");
        assert!(matches!(bad, Err(InstallError::Manifest { .. })));
    }

    /// A provider's declared catalog survives the install: the
    /// installed manifest is rendered, not copied, so a field the
    /// renderer drops is undeclared on every re-read.
    #[test]
    fn render_keeps_a_providers_declared_models() {
        let source = br#"{"name":"atlas","version":"0.1.0","entry":"bin/plugin","files":[{"path":"bin/plugin","sha256":"abababababababababababababababababababababababababababababababab"}],"abi":{"protocol":"v0","contributions":[{"kind":"provider","name":"atlas","models":["atlas-1","atlas-2"]}],"tools":[],"args":[]}}"#;
        let manifest = parse_source_manifest("atlas", source).expect("source parses");
        let rendered = render_manifest(&manifest);
        let installed = parse_manifest("atlas", rendered.as_bytes()).expect("render re-parses");
        let abi = installed.abi.expect("abi survives");
        assert_eq!(abi.contributions.len(), 1);
        assert_eq!(
            abi.contributions[0].models,
            vec!["atlas-1".to_string(), "atlas-2".to_string()],
            "the declared catalog round-trips: {rendered}"
        );
        // An undeclared provider renders no models key: absent means
        // undeclared, and a present-but-empty list would refuse.
        let bare = br#"{"name":"bare","version":"0.1.0","entry":"bin/plugin","files":[{"path":"bin/plugin","sha256":"abababababababababababababababababababababababababababababababab"}],"abi":{"protocol":"v0","contributions":[{"kind":"provider","name":"bare"}],"tools":[],"args":[]}}"#;
        let manifest = parse_source_manifest("bare", bare).expect("source parses");
        let rendered = render_manifest(&manifest);
        assert!(
            !rendered.contains("models"),
            "no models key for an undeclared catalog: {rendered}"
        );
        parse_manifest("bare", rendered.as_bytes()).expect("bare render re-parses");
    }

    /// The source copy never follows symlinks: a linked dir would
    /// recurse outside the project and a linked file would copy
    /// outside bytes in. Both fail the copy instead.
    #[test]
    #[cfg(unix)]
    fn copy_dir_refuses_symlinks() {
        let root = std::env::temp_dir().join(format!(
            "wisp-install-copydir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let outside = root.join("outside");
        let src = root.join("src");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("ok.txt"), b"ok").unwrap();
        std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), src.join("sneaky-file")).unwrap();
        std::os::unix::fs::symlink(&outside, src.join("sneaky-dir")).unwrap();
        let error = copy_dir(&src, &root.join("dest")).expect_err("symlinks refused");
        assert!(
            error.to_string().contains("refusing to copy symlink"),
            "unexpected error: {error:?}"
        );
        assert!(
            !root.join("dest/sneaky-file").exists()
                && !root.join("dest/sneaky-dir").exists()
                && !root.join("dest/secret.txt").exists(),
            "nothing outside the project is copied"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `validate_store_name` reserves the store's own metadata
    /// names. A plugin named `enabled` would have `install_parsed`
    /// park the operator's enabled-set file into `.backup/enabled`
    /// and then rename staging on top of `<store>/enabled`, leaving
    /// a directory where the file must live. The reservation list
    /// is the single source of truth: every name the store itself
    /// creates is blocked.
    #[test]
    fn validate_store_name_reserves_metadata_names() {
        for reserved in [ENABLED_NAME, STAGING_DIR, BACKUP_DIR, PINS_DIR, LOCK_NAME] {
            let result = validate_store_name(reserved);
            assert!(
                matches!(result, Err(InstallError::Manifest { ref name, ref reason })
                    if name == reserved && reason.contains("reserved")),
                "{reserved:?} should be reserved by the store, got {result:?}"
            );
        }
    }

    /// The reserved set is the *only* thing the gate adds: a normal
    /// single-component name that does not collide still passes.
    /// This pins that the gate did not over-reach into PluginId
    /// territory.
    #[test]
    fn validate_store_name_lets_normal_names_through() {
        for name in ["ok", "p-1", "p_2", "P3", "p.4"] {
            validate_store_name(name)
                .unwrap_or_else(|error| panic!("{name:?} should pass the gate, got {error:?}"));
        }
    }

    /// `install_local` is the public entry point most operators
    /// reach for. A reserved name must error before any directory
    /// is created, which is the durable fix: the collision class
    /// never reaches disk.
    #[test]
    fn install_local_refuses_a_reserved_name_before_creating_anything() {
        let dir = std::env::temp_dir().join(format!(
            "wisp-install-reserved-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let source = dir.join("src");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(
            source.join(MANIFEST_NAME),
            br#"{"name":"enabled","version":"1.0.0","files":[]}"#,
        )
        .unwrap();
        // The operator already has an enabled file at the store
        // root — the very file a colliding install would have
        // moved into `.backup/enabled`. A real `Installer::open`
        // would create the store, so seed the file *before* the
        // call site: this proves the refusal runs before the
        // rename that would destroy the operator's set.
        std::fs::create_dir_all(&dir).unwrap();
        let enabled_before = b"good-plugin\n";
        std::fs::write(dir.join(ENABLED_NAME), enabled_before).unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // We need an Installer; the simplest is to open an
            // empty store and call install_local. That path also
            // runs validate_store_name, so the reservation fires
            // before any staging or commit.
            let (mut installer, _report) = Installer::open(&dir).expect("installer opens");
            installer.install_local(ENABLED_NAME, &source, &InstallOpts::default())
        }));
        let error = outcome
            .expect("install_local does not panic")
            .expect_err("a reserved name is refused");
        assert!(
            matches!(error, InstallError::Manifest { ref name, .. } if name == ENABLED_NAME),
            "the refusal names the reserved name, got {error:?}"
        );
        // The store is unchanged *by the install*: the gate ran
        // before any rename, so the operator's enabled file was
        // never moved into `.backup/enabled` and no plugin dir
        // appeared at `<store>/enabled`. The staging dir is
        // created by `Installer::open` itself, so it is not a
        // signal of install progress.
        assert!(
            !dir.join(ENABLED_NAME).exists() || dir.join(ENABLED_NAME).is_file(),
            "no plugin dir replaced the operator's enabled file"
        );
        assert!(
            !dir.join(BACKUP_DIR).join(ENABLED_NAME).exists(),
            "the operator's enabled file was not parked into the backup dir"
        );
        // The file the operator had is still there with the bytes
        // they wrote — the whole point of the gate.
        let after = std::fs::read(dir.join(ENABLED_NAME)).expect("enabled file still exists");
        assert_eq!(after, enabled_before, "the operator's enabled set survived");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `read_enabled_set` discriminates the two failure shapes. A
    /// missing file is the legitimate "nothing enabled yet" state;
    /// a directory at the same path (the post-collision shape the
    /// finding describes) is a typed error the caller can surface.
    #[test]
    fn read_enabled_set_distinguishes_missing_from_unreadable() {
        let dir = std::env::temp_dir().join(format!(
            "wisp-install-read-enabled-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // Missing file: Ok(empty), no error.
        let set = read_enabled_set(&dir).expect("a missing enabled file is Ok");
        assert!(set.is_empty(), "a fresh store has an empty enabled set");
        // A normal file: Ok(set).
        std::fs::write(dir.join(ENABLED_NAME), b"p1\np2\n\np3\n").unwrap();
        let set = read_enabled_set(&dir).expect("a readable enabled file is Ok");
        assert_eq!(
            set,
            ["p1", "p2", "p3"].into_iter().map(String::from).collect()
        );
        // A directory at the same path: Err (the post-collision
        // shape). The previous shape silently returned an empty
        // set, which is the "permanently destroying the enabled
        // set without a diagnostic" the finding calls out.
        std::fs::remove_file(dir.join(ENABLED_NAME)).unwrap();
        std::fs::create_dir(dir.join(ENABLED_NAME)).unwrap();
        let error =
            read_enabled_set(&dir).expect_err("a directory where a file must live is an error");
        assert_eq!(error.path, dir.join(ENABLED_NAME));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `acquire_install_lock` (the install mutation choke point)
    /// creates the store if it is missing. The preflight path calls
    /// `PluginInspector::lock` to serialize against concurrent
    /// installs before the operator has run `wisp plugin add` once;
    /// the documented trust-first workflow
    /// (`docs/design/config-secrets-v0.md:106`) is to set
    /// `plugins.dir` in config first, so the dir does not exist yet.
    /// The previous behaviour surfaced this as
    /// `local plugin lock failed: install I/O: lock: No such file or directory`
    /// and aborted every session start. `create_dir_all` here matches
    /// the `Installer::open` precedent and brings the activation
    /// path into line with the read path's
    /// "A missing directory is an empty store" contract.
    #[test]
    fn acquire_install_lock_creates_a_missing_store() {
        let dir = std::env::temp_dir().join(format!(
            "wisp-install-lock-create-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        assert!(!dir.exists(), "the store does not exist yet");
        let _guard = acquire_install_lock(&dir).expect("the first lock creates the store");
        assert!(dir.is_dir(), "the store now exists as a directory");
        assert!(
            dir.join(LOCK_NAME).exists(),
            "the lock file was created alongside the dir"
        );
        drop(_guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `PluginInspector::lock` is the public surface the preflight
    /// reaches for. The end-to-end regression guard: with
    /// `plugins.dir` pointing at a path that does not exist yet, the
    /// lock acquisition that used to abort the whole coding loadout
    /// preflight now succeeds, and the resulting store is the same
    /// shape `Installer::open` would create.
    #[test]
    fn plugin_inspector_lock_creates_a_missing_store() {
        let dir = std::env::temp_dir().join(format!(
            "wisp-inspector-lock-create-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        assert!(!dir.exists(), "the store does not exist yet");
        let inspector = PluginInspector::new(&dir);
        let _guard = inspector
            .lock()
            .expect("the preflight lock creates the store");
        assert!(dir.is_dir(), "the store now exists as a directory");
        // The read path now sees the same store the lock created
        // and reports it as empty: a missing dir and a fresh dir
        // are the same shape from the operator's perspective.
        let listed = inspector.list();
        assert!(listed.is_empty(), "a fresh store lists as empty");
        drop(_guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A regular file at the configured path is a fat-finger, not a
    /// trust-first setup. `create_dir_all` refuses to clobber it,
    /// and the activation surfaces the real cause instead of
    /// silently creating a sibling.
    #[test]
    fn acquire_install_lock_refuses_a_regular_file_at_the_store_path() {
        let dir = std::env::temp_dir().join(format!(
            "wisp-install-lock-notdir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::fs::write(&dir, b"not a directory\n").unwrap();
        let error =
            acquire_install_lock(&dir).expect_err("a regular file at the store path is refused");
        assert!(
            matches!(error, InstallError::Io(ref message) if message.contains("create plugin store")),
            "the refusal names the create step: {error:?}"
        );
        let after = std::fs::read(&dir).expect("the regular file is untouched");
        assert_eq!(after, b"not a directory\n", "no sibling was created");
        let _ = std::fs::remove_file(&dir);
    }

    /// The defect this pins: a pin written by `Installer::pin`
    /// (or a stray `.pins/<name>` file left by hand) used to
    /// survive `remove`. The next `add`/`update` at any other
    /// version would fail with `PinViolation` and the operator
    /// had no CLI command to clear the pin, so the plugin was
    /// effectively stuck. `remove` now drops the pin file the
    /// same way it scrubs the `enabled` set and the retained
    /// backup — the three pieces of per-plugin state the store
    /// owns — so a removed plugin leaves no trace that would
    /// block a future install.
    #[test]
    fn remove_drops_the_pin_file_so_a_fresh_install_is_not_blocked() {
        let dir = std::env::temp_dir().join(format!(
            "wisp-install-remove-pin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Install v1.0.0 of a plugin.
        let source_v1 = dir.join("src-v1");
        std::fs::create_dir_all(&source_v1).unwrap();
        std::fs::write(source_v1.join("tool"), b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(
            source_v1.join(MANIFEST_NAME),
            br#"{"name":"pinned-plugin","version":"1.0.0","entry":"tool","files":[{"path":"tool","sha256":"306c6ca7407560340797866e077e053627ad409277d1b9da58106fce4cf717cb"}]}"#,
        )
        .unwrap();
        let (mut installer, _report) = Installer::open(&dir).expect("installer opens");
        installer
            .install_local("pinned-plugin", &source_v1, &InstallOpts::default())
            .expect("v1 installs");

        // Pin v1.0.0. Without the fix, this pin file would
        // survive `remove` and block every future install at a
        // different version.
        installer
            .pin("pinned-plugin", "1.0.0")
            .expect("pin succeeds");
        let pin_path = dir.join(PINS_DIR).join("pinned-plugin");
        assert!(
            pin_path.exists(),
            "the pin file was written: {}",
            pin_path.display()
        );

        // Remove the plugin. The fix is that this also drops
        // the pin file.
        let outcome = installer.remove("pinned-plugin").expect("remove succeeds");
        assert_eq!(outcome, RemoveOutcome::Removed);
        assert!(
            !pin_path.exists(),
            "remove drops the pin file: {}",
            pin_path.display()
        );
        assert!(
            !dir.join("pinned-plugin").exists(),
            "the plugin tree is gone"
        );

        // The proof: a fresh install at v2.0.0 succeeds. Without
        // the fix, `check_pin` would see the surviving `.pins/pinned-plugin`
        // file and refuse with `PinViolation`.
        let source_v2 = dir.join("src-v2");
        std::fs::create_dir_all(&source_v2).unwrap();
        std::fs::write(source_v2.join("tool"), b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(
            source_v2.join(MANIFEST_NAME),
            br#"{"name":"pinned-plugin","version":"2.0.0","entry":"tool","files":[{"path":"tool","sha256":"306c6ca7407560340797866e077e053627ad409277d1b9da58106fce4cf717cb"}]}"#,
        )
        .unwrap();
        let outcome = installer
            .install_local("pinned-plugin", &source_v2, &InstallOpts::default())
            .expect("v2 installs at a different version after remove");
        assert!(
            matches!(outcome, InstallOutcome::Installed { ref version } if version == "2.0.0"),
            "v2 is installed fresh, not blocked by a stale pin: {outcome:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same fix for the `Absent` branch: a stray pin file
    /// left by hand (no plugin tree, no enabled entry, no
    /// backup) is also dropped on `remove`, so the operator
    /// has a way to clear a hand-edited pin without reaching
    /// into `.pins` directly.
    #[test]
    fn remove_drops_a_stray_pin_file_even_when_no_plugin_tree_exists() {
        let dir = std::env::temp_dir().join(format!(
            "wisp-install-remove-stray-pin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (installer, _report) = Installer::open(&dir).expect("installer opens");
        let pin_path = dir.join(PINS_DIR).join("stray-plugin");
        std::fs::create_dir_all(pin_path.parent().unwrap()).unwrap();
        std::fs::write(&pin_path, b"1.0.0\n").unwrap();
        assert!(pin_path.exists(), "the stray pin file is seeded");

        let mut installer = installer;
        let outcome = installer
            .remove("stray-plugin")
            .expect("remove of a missing plugin still succeeds");
        assert_eq!(outcome, RemoveOutcome::Absent);
        assert!(
            !pin_path.exists(),
            "the stray pin file is dropped on the Absent branch: {}",
            pin_path.display()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// `open` sweeps all crash-scratch dot families plus intent dirs
/// and `{name}.{pid}` install staging dirs (a crash between the
/// `create_dir` and the intent write leaves one with no intent
/// file to find, but the install lock held over the sweep proves
/// no live owner can hold it): a killed cargo build, prebuilt
/// extract, rollback, or bind crash leaves a full project copy
/// that no later healthy path removes, so the lock-holding open
/// must reclaim it and report every tag. A dir that matches no
/// known crash shape survives — the sweep never invents a claim
/// over unknown content.
/// A scratch whose owner is still running is live work, not crash
/// scratch.
///
/// The cargo build, the prebuilt extraction, and the staged tarball
/// copy are written OUTSIDE the install lock, so the lock the sweep
/// holds says nothing about them. The sweep used to reclaim them
/// anyway, which deleted a concurrent install's build scratch while
/// `cargo build` was still writing into it: the build died with an
/// ENOENT or "built binary missing" that never mentions the sweep.
///
/// The owner lock is what separates the two cases. The creator holds
/// it for the scratch's lifetime, and the sweep skips a scratch whose
/// lock is held — and reclaims it once the owner is gone.
#[test]
fn open_leaves_a_live_scratch_alone() {
    let root = std::env::temp_dir().join(format!(
        "wisp-install-live-scratch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let staging = root.join(".staging");
    std::fs::create_dir_all(&staging).expect("staging dir");
    let tag = format!(".cargobuild-alpha.{}", std::process::id());
    std::fs::create_dir_all(staging.join(&tag)).expect("scratch dir");
    std::fs::write(staging.join(&tag).join("payload"), b"live").expect("payload");
    // The owner lock, held for as long as the scratch is in use.
    let owner = ScratchOwner::acquire(&staging, &tag).expect("owner lock");

    let (_installer, report) = Installer::open(&root).expect("open works");
    assert!(
        staging.join(&tag).is_dir(),
        "a live scratch is not crash scratch"
    );
    assert!(
        !report.discarded_staging.contains(&tag),
        "a live scratch is not reported as swept"
    );

    // Once the owner is gone the scratch is crash scratch, and the
    // next open reclaims it.
    drop(owner);
    let (_installer, report) = Installer::open(&root).expect("open works");
    assert!(
        !staging.join(&tag).exists(),
        "the abandoned scratch is reclaimed"
    );
    assert!(
        report.discarded_staging.contains(&tag),
        "the reclaimed scratch is reported"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn open_sweeps_crash_scratch_families() {
    let root = std::env::temp_dir().join(format!(
        "wisp-install-sweep-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let staging = root.join(".staging");
    for tag in [
        ".cargobuild-alpha.4242",
        ".preextract-beta.4243",
        ".rollback-gamma.4244",
        "delta.4245",
    ] {
        std::fs::create_dir_all(staging.join(tag)).expect("scratch dir");
        std::fs::write(staging.join(tag).join("payload"), b"leftover").expect("leftover");
    }
    std::fs::write(staging.join("delta.4245").join("install.intent"), b"{}").expect("intent");
    // Unmarked but exactly the install-staging shape: a crash
    // between `create_dir` and the intent write left it.
    std::fs::create_dir_all(staging.join("eta.4247")).expect("pre-intent staging");
    // A dir answering to no known crash shape: the sweep must not
    // invent a claim over unknown content, intent or not.
    std::fs::create_dir_all(staging.join("unknown-blob")).expect("unclaimed dir");
    let (_installer, report) = Installer::open(&root).expect("open works");
    for tag in [
        ".cargobuild-alpha.4242",
        ".preextract-beta.4243",
        ".rollback-gamma.4244",
        "delta.4245",
        "eta.4247",
    ] {
        assert!(!staging.join(tag).exists(), "crash scratch {tag} is swept");
        assert!(
            report.discarded_staging.contains(&tag.to_string()),
            "swept {tag} is reported"
        );
    }
    assert!(
        staging.join("unknown-blob").is_dir(),
        "a dir matching no known crash shape survives"
    );
    let _ = std::fs::remove_dir_all(&root);
}
