//! Project-trust store (direction plan, Unit 9).
//!
//! Pi-style trust for repo-local resources: the first open of a
//! project asks, and the answer (`always` / `never`) persists per
//! canonical project path. No entry means undecided — the host
//! prompts (or, where it cannot, says so) but never invents an
//! answer. The file holds decisions only, never secrets, and is
//! created 0600 + atomic like the credential file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Env override for the trust file location (tests, portable homes).
pub const TRUST_FILE_ENV: &str = "WISP_TRUST_FILE";
const TRUST_FILE_NAME: &str = "trust";
pub(crate) const TRUST_DIR: &str = "wisp";

/// A stored project-trust decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    Always,
    Never,
}

impl Trust {
    fn word(self) -> &'static str {
        match self {
            Trust::Always => "always",
            Trust::Never => "never",
        }
    }

    fn parse(word: &str) -> Option<Trust> {
        match word {
            "always" => Some(Trust::Always),
            "never" => Some(Trust::Never),
            _ => None,
        }
    }
}

/// Trust store failures carry the file path they came from.
#[derive(Debug, PartialEq, Eq)]
pub enum TrustError {
    Io { path: PathBuf, message: String },
    Malformed { path: PathBuf, line: u32 },
}

impl std::fmt::Display for TrustError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrustError::Io { path, message } => {
                write!(f, "trust store {}: {message}", path.display())
            }
            TrustError::Malformed { path, line } => {
                write!(
                    f,
                    "trust store {} line {line}: expected `<path> = always|never`",
                    path.display()
                )
            }
        }
    }
}

/// Resolves the trust file: explicit env override, else
/// `$HOME/.config/wisp/trust`.
pub fn default_path() -> Result<PathBuf, TrustError> {
    if let Some(path) = std::env::var_os(TRUST_FILE_ENV) {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or(TrustError::Io {
            path: PathBuf::from("~/.config/wisp/trust"),
            message: format!("{TRUST_FILE_ENV} unset and HOME unset"),
        })?;
    Ok(home.join(".config").join(TRUST_DIR).join(TRUST_FILE_NAME))
}

static SAVE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Per-project trust decisions keyed by canonical path string.
#[derive(Debug, Default)]
pub struct TrustStore {
    entries: BTreeMap<String, Trust>,
}

impl TrustStore {
    /// Loads the store; a missing file means no decisions yet.
    /// Anything else unreadable or malformed is an error.
    pub fn load(path: &Path) -> Result<Self, TrustError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(TrustStore::default());
            }
            Err(error) => {
                return Err(TrustError::Io {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                });
            }
        };
        let mut entries = BTreeMap::new();
        for (index, raw_line) in text.lines().enumerate() {
            let line = (index + 1) as u32;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some(eq) = trimmed.find('=') else {
                return Err(TrustError::Malformed {
                    path: path.to_path_buf(),
                    line,
                });
            };
            let key = trimmed[..eq].trim().to_string();
            let word = trimmed[eq + 1..].trim();
            let Some(trust) = Trust::parse(word) else {
                return Err(TrustError::Malformed {
                    path: path.to_path_buf(),
                    line,
                });
            };
            if key.is_empty() {
                return Err(TrustError::Malformed {
                    path: path.to_path_buf(),
                    line,
                });
            }
            entries.insert(key, trust);
        }
        Ok(TrustStore { entries })
    }

    /// The stored decision for a canonical project path, if any.
    /// No entry means undecided — never a default answer.
    pub fn decide(&self, canonical: &str) -> Option<Trust> {
        self.entries.get(canonical).copied()
    }

    /// Records a decision for a canonical project path. The key is
    /// validated at the prompt, not at `save`: an answer carrying a
    /// newline or `=` would otherwise be silently dropped from the
    /// file at the next `save` (`load` splits on the first `=` and on
    /// newlines, which aliased one project's decision onto another
    /// or made the whole store unreadable). Returning `Result` here
    /// makes that refuse loud and at the call site — the operator
    /// sees "decision refused" before the prompt closes, not a
    /// silently absent entry on the next run.
    pub fn set(&mut self, canonical: String, trust: Trust) -> Result<(), TrustError> {
        if canonical.contains('\n') || canonical.contains('=') {
            return Err(TrustError::Malformed {
                path: std::path::PathBuf::new(),
                line: 0,
            });
        }
        self.entries.insert(canonical, trust);
        Ok(())
    }

    /// Forgets the decision for a canonical project path.
    pub fn forget(&mut self, canonical: &str) {
        self.entries.remove(canonical);
    }

    /// Persists atomically (exclusive sibling temp file + rename)
    /// with 0600 permissions: a killed write never leaves a half
    /// store, and group/other never read decisions. The temp is
    /// `O_EXCL` and pid-qualified so concurrent sessions never
    /// share — or hijack — each other's file.
    pub fn save(&self, path: &Path) -> Result<(), TrustError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|error| TrustError::Io {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                })?;
            }
        }
        let mut text = String::from("# wisp project trust: `<canonical-path> = always|never`\n");
        for (key, trust) in &self.entries {
            // The store is `key = word` per line, so a key carrying a
            // newline or an `=` cannot round-trip: `load` splits on the
            // first `=` and on newlines, which aliased one project's
            // decision onto another (a directory literally named
            // `/tmp/a = never`) or made the whole store unreadable, so a
            // path that cannot be stored is refused here instead of
            // silently corrupting every decision in the file.
            // `canonical_key` resolves symlinks, so this is hardening
            // against a crafted path rather than a reachable impurity.
            if key.contains('\n') || key.contains('=') {
                return Err(TrustError::Malformed {
                    path: path.to_path_buf(),
                    line: 0,
                });
            }
            text.push_str(key);
            text.push_str(" = ");
            text.push_str(trust.word());
            text.push('\n');
        }
        atomic_save(path, &text)
    }
}

/// Atomically persists `text` at `path` through an exclusive sibling
/// temp file plus rename, with 0600 from creation. Both the
/// project-trust store and the share-trust keys file persist through
/// this one dance, so both fail the same way under contention and
/// neither leaves a half file.
pub(crate) fn atomic_save(path: &Path, text: &str) -> Result<(), TrustError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|error| TrustError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            })?;
        }
    }
    let pid = std::process::id();
    for _ in 0..100 {
        let id = SAVE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = path.with_extension(format!("{pid}-{id}.tmp"));
        // The mode is set at create, not after: a `create_new` file
        // exists 0666 & ~umask until the later chmod, so the bytes
        // were briefly group/other-readable under a permissive umask.
        #[cfg(unix)]
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = match options.open(&tmp) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(TrustError::Io {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                });
            }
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
            // Durable, not merely ordered. `rename` makes the new
            // contents visible to other processes, but neither the
            // bytes nor the directory entry are on disk until they are
            // synced — so a crash or power loss just after `save`
            // returned could leave the OLD store in place, while the
            // caller has already been told "stored". Both syncs are
            // required: the file for its contents, the parent for the
            // rename that names them. `wisp-fs::place_atomic` is the
            // in-repo model.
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
        return write.map_err(|error| TrustError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        });
    }
    Err(TrustError::Io {
        path: path.to_path_buf(),
        message: "temp file contention".to_string(),
    })
}

/// Canonical store key for a project dir: the resolved absolute
/// path, so a symlinked entry and its target decide once. The result
/// is validated at the prompt, not at `save`: a resolved path that
/// happens to contain `=` or a newline would otherwise be silently
/// dropped at the next `save` (it cannot round-trip through
/// `key = word`), so a canonicalized key that is not a safe
/// `canonical_key` is refused here instead.
pub fn canonical_key(dir: &Path) -> Result<String, String> {
    let absolute = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| format!("project dir unreachable: {error}"))?
            .join(dir)
    };
    std::fs::canonicalize(&absolute)
        .map(|resolved| resolved.display().to_string())
        .map_err(|error| format!("project dir unreachable: {error}"))
        .and_then(|key| {
            if key.contains('\n') || key.contains('=') {
                Err(format!(
                    "project dir canonical key cannot round-trip the store: {key}"
                ))
            } else {
                Ok(key)
            }
        })
}

#[cfg(test)]
mod store_tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let unique = format!(
            "wisp-trust-{}-{}-{:?}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).expect("scratch dir");
        path
    }

    /// A decision for a path that cannot round-trip through
    /// `key = word` lines must be refused, not written and silently
    /// aliased onto another project on the next load.
    #[test]
    fn an_unstorable_key_is_refused_instead_of_aliased() {
        let dir = temp("unstorable");
        let path = dir.join("trust");
        let mut store = TrustStore::default();
        store
            .entries
            .insert("/tmp/a = never".to_string(), Trust::Always);
        let error = store.save(&path).expect_err("the key cannot be stored");
        assert!(
            matches!(error, TrustError::Malformed { .. }),
            "refused as a malformed store: {error:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `set` refuses a malformed key at the prompt, not at the
    /// next `save`: a key carrying `=` or a newline would otherwise be
    /// silently dropped from the file on `load` (`load` splits on the
    /// first `=` and on newlines). Returning `Result` here makes the
    /// refusal loud and immediate — the operator sees "decision
    /// refused" before the prompt closes, not a silently absent entry
    /// on the next run.
    #[test]
    fn set_refuses_a_malformed_key_at_the_prompt() {
        let dir = temp("prompt-refuse");
        let mut store = TrustStore::default();
        let error = store
            .set("/tmp/a = never".to_string(), Trust::Always)
            .expect_err("a key carrying `=` is refused at the prompt");
        assert!(
            matches!(error, TrustError::Malformed { .. }),
            "a malformed key is refused, not silently dropped: {error:?}"
        );
        let error = store
            .set(
                "/tmp/a
/tmp/b"
                    .to_string(),
                Trust::Never,
            )
            .expect_err("a key carrying a newline is refused at the prompt");
        assert!(
            matches!(error, TrustError::Malformed { .. }),
            "a newline key is refused, not silently dropped: {error:?}"
        );
        assert!(
            store.entries.is_empty(),
            "refused sets must not leave a partial entry behind: {:?}",
            store.entries
        );
        // Canonical-key refusal: a resolved path that cannot round-trip
        // `key = word` is refused by `canonical_key` itself, not at `save`.
        let bad = dir.join("name = never");
        std::fs::create_dir(&bad).expect("setup");
        let error =
            canonical_key(&bad).expect_err("a path whose canonical form carries `=` is refused");
        assert!(
            error.contains("="),
            "the refusal names the offending character: {error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A newline in a key would split one entry into two lines and make
    /// the whole store unreadable, so it is refused too.
    #[test]
    fn a_key_with_a_newline_is_refused() {
        let dir = temp("newline");
        let path = dir.join("trust");
        let mut store = TrustStore::default();
        store
            .entries
            .insert("/tmp/a\n/tmp/b".to_string(), Trust::Always);
        assert!(store.save(&path).is_err(), "a newline key is refused");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The store holds secrets-adjacent decisions, so the temp file it
    /// renames from is 0600 from creation rather than from a later chmod.
    #[cfg(unix)]
    #[test]
    fn the_store_temp_file_is_owner_only_at_create() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp("mode");
        let path = dir.join("trust");
        let mut store = TrustStore::default();
        store.entries.insert("/tmp/a".to_string(), Trust::Always);
        store.save(&path).expect("the store saves");
        let meta = std::fs::metadata(&path).expect("the store exists");
        assert_eq!(
            meta.permissions().mode() & 0o077,
            0,
            "no group or other access: {:o}",
            meta.permissions().mode()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
