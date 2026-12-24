//! Kernel advisory locking on a persistent companion inode. Never unlink,
//! rename, or replace the lock file: doing so creates split-brain locks.
//! PID/boot/heartbeat are diagnostics only; only the kernel grants ownership.
//! Trusted local paths and cooperating writers are required.
use fs2::FileExt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const RECORD_LEN: usize = 36;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockOwner {
    pub pid: u32,
    pub boot_id: u64,
    pub heartbeat_nanos: u64,
    pub owner_hint: u64,
}
#[derive(Debug)]
pub enum LockError {
    /// Metadata is best-effort only while another process holds the mutex.
    Held(Option<LockOwner>),
    Corrupt(Vec<u8>),
    Io(io::Error),
    Poisoned,
}
impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Held(owner) => write!(f, "session kernel lock held: {owner:?}"),
            Self::Corrupt(_) => f.write_str("corrupt owner record; manual reconciliation required"),
            Self::Io(e) => write!(f, "session lock I/O: {e}"),
            Self::Poisoned => f.write_str("session lock metadata writer poisoned"),
        }
    }
}
impl std::error::Error for LockError {}
impl From<io::Error> for LockError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
fn owner_bytes(owner: &LockOwner) -> [u8; RECORD_LEN] {
    let mut bytes = [0; RECORD_LEN];
    bytes[..4].copy_from_slice(&owner.pid.to_le_bytes());
    bytes[4..12].copy_from_slice(&owner.boot_id.to_le_bytes());
    bytes[12..20].copy_from_slice(&owner.heartbeat_nanos.to_le_bytes());
    bytes[20..28].copy_from_slice(&owner.owner_hint.to_le_bytes());
    bytes[28..].copy_from_slice(b"EVELOCK\x01");
    bytes
}
fn read_owner(file: &mut File) -> Result<Option<LockOwner>, LockError> {
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    // Bound even corrupt/malicious metadata; never read an arbitrary file whole.
    file.take((RECORD_LEN + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len() != RECORD_LEN || &bytes[28..] != b"EVELOCK\x01" {
        return Err(LockError::Corrupt(bytes));
    }
    Ok(Some(LockOwner {
        pid: u32::from_le_bytes(bytes[..4].try_into().expect("four bytes")),
        boot_id: u64::from_le_bytes(bytes[4..12].try_into().expect("eight bytes")),
        heartbeat_nanos: u64::from_le_bytes(bytes[12..20].try_into().expect("eight bytes")),
        owner_hint: u64::from_le_bytes(bytes[20..28].try_into().expect("eight bytes")),
    }))
}
fn boot_fingerprint() -> u64 {
    std::fs::read("/proc/sys/kernel/random/boot_id").map_or(0, |bytes| {
        bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
            (h ^ u64::from(*b)).wrapping_mul(0x100_0000_01b3)
        })
    })
}
pub(crate) fn sync_parent(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(
            path.parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new(".")),
        )?
        .sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}
fn write_owner(file: &mut File, owner: &LockOwner) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&owner_bytes(owner))?;
    file.set_len(RECORD_LEN as u64)?;
    file.flush()?;
    file.sync_all()
}
/// Closing the owned descriptor releases the kernel lock, including on crash.
/// The persistent inode and diagnostic record remain; no Drop unlink race.
#[derive(Debug)]
pub struct SessionLock {
    file: File,
    owner: LockOwner,
    replaced: Option<LockOwner>,
    poisoned: bool,
}
impl SessionLock {
    /// Checks an existing lock without creating it or changing its owner
    /// record. Availability is a snapshot and grants no ownership to callers.
    pub fn check_available(path: &Path) -> Result<(), LockError> {
        match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => return Err(io::Error::other("lock path is not a regular file").into()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        let mut file = File::open(path)?;
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => read_owner(&mut file).map(|_| ()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                Err(LockError::Held(read_owner(&mut file).ok().flatten()))
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn acquire(path: PathBuf) -> Result<Self, LockError> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                return Err(LockError::Held(read_owner(&mut file).ok().flatten()));
            }
            Err(e) => return Err(e.into()),
        }
        // Even a dead PID never authorizes takeover of a held kernel lock.
        // Conversely stale same-boot metadata cannot prevent crash recovery.
        let replaced = read_owner(&mut file)?;
        let owner = LockOwner {
            pid: std::process::id(),
            boot_id: boot_fingerprint(),
            heartbeat_nanos: 0,
            owner_hint: u64::from(std::process::id()),
        };
        write_owner(&mut file, &owner)?;
        sync_parent(&path)?;
        Ok(Self {
            file,
            owner,
            replaced,
            poisoned: false,
        })
    }
    pub fn owner(&self) -> &LockOwner {
        &self.owner
    }
    pub fn replaced_owner(&self) -> Option<&LockOwner> {
        self.replaced.as_ref()
    }
    /// Explicit renewal operation, driven by the host clock; no sleeping
    /// thread and no timeout grants ownership. Failure keeps the lock held.
    pub fn renew(&mut self, heartbeat_nanos: u64) -> Result<(), LockError> {
        if self.poisoned {
            return Err(LockError::Poisoned);
        }
        self.poisoned = true;
        let mut owner = self.owner.clone();
        owner.heartbeat_nanos = heartbeat_nanos;
        // The poison flag is a re-entrancy guard, not a sticky failure
        // state: a write error must not disable every later renewal,
        // or the owner record stops advancing and a host that judges
        // liveness by the heartbeat reaps a live session. The lock
        // stays kernel-held either way — only the record is stale.
        let written = write_owner(&mut self.file, &owner);
        self.poisoned = false;
        written?;
        self.owner = owner;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn path(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("eve09-kernel-lock-{}-{tag}", std::process::id()))
    }
    #[test]
    fn second_writer_refused_and_heartbeat_round_trips_exactly() {
        let path = path("heartbeat");
        let mut guard = SessionLock::acquire(path.clone()).unwrap();
        guard.renew(0x0102_0304_0506_0708).unwrap();
        match SessionLock::acquire(path.clone()) {
            Err(LockError::Held(Some(owner))) => assert_eq!(&owner, guard.owner()),
            other => panic!("expected held: {other:?}"),
        }
        drop(guard);
        assert!(path.exists());
        let guard = SessionLock::acquire(path.clone()).unwrap();
        assert_eq!(
            guard.replaced_owner().unwrap().heartbeat_nanos,
            0x0102_0304_0506_0708
        );
        drop(guard);
        std::fs::remove_file(path).unwrap();
    }
    /// The whole design rests on one sentence: the lock is a
    /// *persistent companion inode*, and the successor takes the **same**
    /// inode's lock. If a future change ever reached for the classic
    /// stale-lock fix -- unlink the file and recreate it -- mutual
    /// exclusion would silently stop excluding (the old holder still owns
    /// the old inode) and the diagnostic record would be gone, because a
    /// fresh file has no stale bytes to read. Nothing else in the suite
    /// can see that: every other fixture would still pass, because a
    /// recreated file is still a working file.
    #[test]
    fn the_lock_file_is_the_same_inode_across_a_release_and_reacquire() {
        use std::os::unix::fs::MetadataExt as _;

        let path = path("same-inode");
        let mut first = SessionLock::acquire(path.clone()).expect("the first lock is acquired");
        first
            .renew(0x1111_2222_3333_4444)
            .expect("the heartbeat lands");
        let inode = std::fs::metadata(&path)
            .expect("the lock file exists")
            .ino();
        // Refused while held: the exclusion is real, and it is this
        // inode that grants it.
        assert!(
            matches!(SessionLock::acquire(path.clone()), Err(LockError::Held(_))),
            "a second acquirer is refused while the descriptor is held"
        );
        let prior = first.owner().clone();
        drop(first);

        // The release must not have touched the namespace: no unlink, no
        // recreate, no rename. The successor's lock is the same inode's.
        let second = SessionLock::acquire(path.clone()).expect("the successor acquires");
        assert_eq!(
            std::fs::metadata(&path)
                .expect("the lock file still exists")
                .ino(),
            inode,
            "the lock file is the same inode after release, never a recreated one"
        );
        assert_eq!(
            second.replaced_owner(),
            Some(&prior),
            "the stale record survives as evidence, which an unlink would have destroyed"
        );
        // Still held against the same inode, so the exclusion did not
        // lapse while the file was being reopened.
        assert!(
            matches!(SessionLock::acquire(path.clone()), Err(LockError::Held(_))),
            "the successor excludes too"
        );
        drop(second);
        assert!(path.exists(), "the file outlives every writer");
        assert_eq!(
            std::fs::metadata(&path)
                .expect("the lock file still exists")
                .ino(),
            inode,
            "and it is still the same inode after the last release"
        );
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn stale_identity_never_overrides_live_kernel_lock() {
        let path = path("stale");
        let guard = SessionLock::acquire(path.clone()).unwrap();
        let stale = LockOwner {
            pid: u32::MAX,
            boot_id: 0,
            heartbeat_nanos: 0,
            owner_hint: u64::MAX,
        };
        let mut fixture = OpenOptions::new().write(true).open(&path).unwrap();
        write_owner(&mut fixture, &stale).unwrap();
        assert!(matches!(
            SessionLock::acquire(path.clone()),
            Err(LockError::Held(_))
        ));
        drop(guard);
        // The exclusion is per open file description, and a forked child
        // inherits that description across the fork -- it disappears only
        // at exec, because the descriptor is O_CLOEXEC. So any sibling
        // test in this binary that spawns while our lock is open leaves a
        // pre-exec child holding it, and the immediate reacquire can
        // legitimately still be Held. That is a property of the
        // guarantee, not a violation of it: "while any descriptor is
        // held" means *any*, including an inherited copy. The child
        // execs-or-exits within milliseconds, so retry a bounded 5s --
        // the same remedy the session and goal tests use -- and a
        // genuinely live holder still fails loudly afterwards.
        let start = std::time::Instant::now();
        let successor = loop {
            match SessionLock::acquire(path.clone()) {
                Ok(lock) => break lock,
                Err(LockError::Held(_)) if start.elapsed() < std::time::Duration::from_secs(5) => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                other => panic!("a stale record is evidence, never a takeover: {other:?}"),
            }
        };
        assert_eq!(successor.replaced_owner(), Some(&stale));
        drop(successor);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn corrupt_metadata_is_bounded_and_preserved() {
        let path = path("corrupt");
        std::fs::write(&path, [7; 1000]).unwrap();
        match SessionLock::acquire(path.clone()) {
            Err(LockError::Corrupt(bytes)) => assert_eq!(bytes.len(), RECORD_LEN + 1),
            other => panic!("expected corrupt: {other:?}"),
        }
        assert_eq!(std::fs::read(&path).unwrap(), [7; 1000]);
        std::fs::remove_file(path).unwrap();
    }
    // Child exits without running destructors; OS descriptor release is the
    // only mechanism that can make the parent's subsequent acquisition work.
    #[test]
    fn crash_child() {
        let Some(path) = std::env::var_os("EVE09_LOCK_CRASH_FIXTURE") else {
            return;
        };
        let _guard = SessionLock::acquire(PathBuf::from(path)).unwrap();
        std::process::exit(0);
    }
    #[test]
    fn process_exit_releases_lock_without_unlink_or_pid_guessing() {
        let path = path("process-crash");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "lock::tests::crash_child"])
            .env("EVE09_LOCK_CRASH_FIXTURE", &path)
            .status()
            .unwrap();
        assert!(status.success());
        let guard = SessionLock::acquire(path.clone()).unwrap();
        assert_ne!(guard.replaced_owner().unwrap().pid, std::process::id());
        drop(guard);
        std::fs::remove_file(path).unwrap();
    }

    /// A failed renewal is not a sticky failure: the guard flag stops
    /// a re-entrant renewal, but a write error must not disable every
    /// later renewal. The owner record would stop advancing, and a
    /// host that judges liveness by the heartbeat would reap a live
    /// session.
    #[test]
    fn a_failed_renewal_does_not_disable_the_next_one() {
        let path = path("renew-failure");
        let mut guard = SessionLock::acquire(path.clone()).unwrap();
        // A read-only handle cannot be written: the renewal fails the
        // way a full disk or a revoked handle fails.
        guard.file = std::fs::File::open(&path).unwrap();
        assert!(guard.renew(1).is_err(), "the write fails");
        let error = guard
            .renew(2)
            .expect_err("the handle still refuses the write");
        assert!(
            !matches!(error, LockError::Poisoned),
            "the guard flag must not become a sticky failure state: {error:?}"
        );
        drop(guard);
        std::fs::remove_file(path).unwrap();
    }
}
