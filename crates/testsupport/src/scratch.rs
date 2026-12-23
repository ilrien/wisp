//! Self-cleaning scratch directories for tests.
//!
//! Test suites that call `std::env::temp_dir()` once per test leak a
//! directory per call. A workspace suite re-run in a tight loop then fills
//! the host `/tmp` with tens of thousands of near-empty entries, which costs
//! directory-scan time and I/O pressure long before it costs bytes.
//!
//! Two mechanisms, because neither covers the whole problem alone:
//!
//! - [`Scratch`] removes its directory when it goes out of scope. That is
//!   deterministic and survives a panicking test, but it cannot run when the
//!   test binary is killed outright (`timeout --kill-after`, a supervisor
//!   timeout, or a hard crash).
//! - [`sweep_dead_siblings`] reclaims those residues, plus the backlog a
//!   pre-fix build already left behind, by keying on the creator's pid. A
//!   directory whose owning pid is gone cannot belong to a live test, so
//!   this reclaims killed runs without ever touching a running sibling.
//!
//! Directories are named `<prefix>-<pid>-<nanos>-<counter>`. The pid is
//! recoverable by scanning for the first numeric field no larger than
//! `pid_max`, which keeps existing prefixes (`eve56-sess-`, `eve49-`, ...)
//! sweepable without a rename.

use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Per-process counter keeping sibling names distinct within one nanosecond.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Prefixes already swept in this process, so the once-per-run reclaim is
/// paid at most once per prefix no matter how many tests call `scratch`.
static SWEPT: Mutex<Option<std::collections::BTreeSet<String>>> = Mutex::new(None);

/// Highest pid the kernel will assign; a numeric field this small in a
/// scratch name is a pid, anything larger is a nanosecond timestamp.
const PID_MAX: u64 = 4_194_304;

fn nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// A scratch directory removed when this value is dropped.
///
/// Derefs to `PathBuf`, so the call sites read the same as they did when
/// they bound a bare `PathBuf`: `dir.join(..)`, `dir.exists()`,
/// `dir.as_path()` and `dir.clone()` all keep working unchanged.
#[derive(Debug)]
pub struct Scratch {
    path: PathBuf,
    /// Set once the path has been handed out by `into_path`, so the drop
    /// does not delete a directory the caller now owns.
    released: bool,
}

impl Scratch {
    /// The directory path, for the rare call site that needs an owned
    /// `PathBuf` rather than a borrow.
    pub fn as_path(&self) -> &Path {
        &self.path
    }

    /// Hand the path to a caller that needs it to outlive this binding,
    /// and stop tracking the directory so it survives.
    ///
    /// Cloning the path and letting the guard drop would delete the
    /// directory out from under that caller, so escaping callers have to
    /// say so explicitly. An untracked directory is left to
    /// [`sweep_dead_siblings`], which is why that half of the design
    /// exists.
    pub fn into_path(mut self) -> PathBuf {
        self.released = true;
        std::mem::take(&mut self.path)
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Deref for Scratch {
    type Target = PathBuf;

    fn deref(&self) -> &PathBuf {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        // A live child process may still hold the tree; removal of the
        // directory entry itself is what reclaims the space, and a genuine
        // failure here is not worth failing a test over.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Create a fresh, uniquely named scratch directory under the system temp
/// directory. The directory is removed when the returned value is dropped.
pub fn scratch(prefix: &str) -> Scratch {
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let stamp = nanos();
    let path =
        std::env::temp_dir().join(format!("{prefix}-{}-{stamp}-{counter}", std::process::id()));
    // The name is unique by construction, so this can only ever remove an
    // impossible leftover of our own; it never races a sibling.
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch directory is creatable");
    Scratch {
        path,
        released: false,
    }
}

/// Extract the creator pid from a scratch directory name.
///
/// Returns the first numeric field that could be a pid. Names are built as
/// `<prefix>-<pid>-<nanos>-<counter>`, and a nanosecond timestamp is always
/// far larger than `pid_max`, so the scan stops at the pid.
fn creator_pid(name: &str) -> Option<u64> {
    name.split('-')
        .filter_map(|field| field.parse::<u64>().ok())
        .find(|&value| value > 0 && value <= PID_MAX)
}

#[cfg(target_os = "linux")]
fn pid_is_live(pid: u64) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

/// Reclaim scratch directories under the system temp directory whose
/// creating process is gone.
///
/// Returns how many directories were removed. This is the cleanup path for
/// test binaries that were killed before their guards could run, and for the
/// backlog left by builds that predate [`scratch`]. Only entries beginning
/// with `prefix` are considered, and only when a pid can be read from the
/// name, so an unrelated directory is never removed.
///
/// On platforms without `/proc` this is a no-op: a wrong liveness answer
/// would delete a live sibling's directory, and doing nothing is the only
/// safe failure.
pub fn sweep_dead_siblings(prefix: &str) -> usize {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = prefix;
        return 0;
    }
    #[cfg(target_os = "linux")]
    {
        let temp = std::env::temp_dir();
        let entries = match std::fs::read_dir(&temp) {
            Ok(entries) => entries,
            Err(_) => return 0,
        };
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.starts_with(prefix) {
                continue;
            }
            let Some(pid) = creator_pid(name) else {
                continue;
            };
            if pid_is_live(pid) {
                continue;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if !file_type.is_dir() || file_type.is_symlink() {
                continue;
            }
            if std::fs::remove_dir_all(entry.path()).is_ok() {
                removed += 1;
            }
        }
        removed
    }
}

/// Run [`sweep_dead_siblings`] for `prefix` at most once per process.
///
/// Call this from a `scratch` factory so a test run cleans up after its own
/// earlier killed runs, and inherits a reclaimed `/tmp`, without every test
/// paying to walk the temp directory. Returns the number of directories
/// removed (zero on every call after the first).
pub fn sweep_dead_siblings_once(prefix: &str) -> usize {
    // `insert` reports true only the first time this prefix is seen, which
    // is what makes the reclaim a once-per-run cost rather than per test.
    let first_sighting = {
        let mut swept = SWEPT.lock().unwrap_or_else(|error| error.into_inner());
        let swept = swept.get_or_insert_with(Default::default);
        swept.insert(prefix.to_string())
    };
    if first_sighting {
        sweep_dead_siblings(prefix)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_is_unique_per_call_and_named_with_the_creator_pid() {
        let first = scratch("wisp-scratch-test");
        let second = scratch("wisp-scratch-test");
        assert_ne!(first.as_path(), second.as_path());
        assert!(first.as_path().is_dir());
        let name = first
            .as_path()
            .file_name()
            .expect("scratch has a final component")
            .to_string_lossy()
            .into_owned();
        assert!(
            name.starts_with("wisp-scratch-test-"),
            "prefix kept: {name}"
        );
        assert_eq!(creator_pid(&name), Some(u64::from(std::process::id())));
    }

    #[test]
    fn a_nanosecond_timestamp_is_never_mistaken_for_a_pid() {
        // The discriminator the whole sweep depends on.
        assert!(nanos() > PID_MAX, "nanos must exceed pid_max today");
        assert_eq!(
            creator_pid("eve56-sess-1007976-1790568778752966430-0"),
            Some(1_007_976)
        );
        assert_eq!(
            creator_pid("eve49-4242-tag-1790568778752966430"),
            Some(4242)
        );
    }

    #[test]
    fn a_name_without_a_pid_field_yields_none_and_is_left_alone() {
        assert_eq!(creator_pid("no-numeric-fields-here"), None);
        assert_eq!(creator_pid("wisp-99999999999999999999"), None);
    }

    #[test]
    fn dropping_the_guard_removes_the_directory() {
        let path = {
            let guard = scratch("wisp-scratch-drop-test");
            let path = guard.as_path().to_path_buf();
            assert!(path.is_dir());
            path
        };
        assert!(!path.exists(), "drop removed the scratch directory");
    }

    #[test]
    fn the_sweep_reclaims_a_dead_creators_directory() {
        // The parser only trusts fields up to pid_max, so the fixture has to
        // use a dead pid *inside* that range. Pids are handed out roughly
        // sequentially, so the top of the range is reliably free.
        let dead = (1..=PID_MAX)
            .rev()
            .find(|&pid| pid != u64::from(std::process::id()) && !pid_is_live(pid))
            .expect("a free pid exists below pid_max");
        let path = std::env::temp_dir().join(format!("wisp-sweep-test-{dead}"));
        std::fs::create_dir_all(&path).expect("sweep fixture");
        let removed = sweep_dead_siblings("wisp-sweep-test-");
        assert!(removed >= 1, "sweep reclaimed the dead-creator fixture");
        assert!(!path.exists(), "sweep removed the fixture directory");
    }

    #[test]
    fn the_sweep_runs_at_most_once_per_prefix_per_process() {
        let dead = (1..=PID_MAX)
            .rev()
            .find(|&pid| pid != u64::from(std::process::id()) && !pid_is_live(pid))
            .expect("a free pid exists below pid_max");
        let path = std::env::temp_dir().join(format!("wisp-once-test-{dead}"));
        std::fs::create_dir_all(&path).expect("once fixture");
        let first = sweep_dead_siblings_once("wisp-once-test-");
        assert!(first >= 1, "the first call sweeps: {first}");
        assert!(!path.exists(), "the first call reclaimed the fixture");
        // The second call must be a no-op, not another temp-dir walk.
        assert_eq!(sweep_dead_siblings_once("wisp-once-test-"), 0);
    }

    #[test]
    fn an_escaped_path_outlives_the_guard_that_created_it() {
        let path = {
            let guard = scratch("wisp-scratch-escape-test");
            guard.into_path()
        };
        assert!(path.is_dir(), "into_path left the directory in place");
        std::fs::remove_dir_all(&path).expect("fixture cleanup");
    }

    #[test]
    fn the_sweep_never_touches_a_live_creators_directory() {
        let guard = scratch("wisp-sweep-live-test");
        let path = guard.as_path().to_path_buf();
        // Our own pid is live, so the sweep must leave this alone.
        sweep_dead_siblings("wisp-sweep-live-test-");
        assert!(path.is_dir(), "a live creator's directory survives");
    }
}
