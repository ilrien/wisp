//! Project-scoped memory. Complete JSONL records are retained, including
//! tombstones. Each update replaces the file atomically under a sidecar
//! lock and discards any incomplete final record from an older writer.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Largest decoded fact.
pub const MAX_FACT_BYTES: usize = 2048;
/// Largest number of simultaneously live facts.
pub const MAX_FACTS: usize = 512;
const MAX_RECORD_BYTES: usize = MAX_FACT_BYTES * 6 + 64;
const MAX_LOG_BYTES: usize = 8 << 20;
// A tombstone with any supported sequence occupies fewer than 64 bytes.
const MAX_ADD_LOG_BYTES: usize = MAX_LOG_BYTES - MAX_FACTS * 64;

/// One live fact, identified by its durable sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub seq: u64,
    pub text: String,
}

#[derive(Debug)]
pub struct MemoryStore {
    path: PathBuf,
    facts: BTreeMap<u64, String>,
}

struct MemoryLock(File);

impl Drop for MemoryLock {
    fn drop(&mut self) {
        // A concurrent fork can briefly retain the open file description.
        // Release the lock before closing this process's descriptor.
        let _ = self.0.unlock();
    }
}

struct Log {
    bytes: Vec<u8>,
    facts: BTreeMap<u64, String>,
    last_seq: u64,
}

impl Log {
    fn read(path: &Path) -> Result<Self, String> {
        let mut log = Self {
            bytes: Vec::new(),
            facts: BTreeMap::new(),
            last_seq: 0,
        };
        if !regular_file_exists(path)? {
            return Ok(log);
        }
        File::open(path)
            .and_then(|file| {
                file.take((MAX_LOG_BYTES + 1) as u64)
                    .read_to_end(&mut log.bytes)
            })
            .map_err(|error| format!("memory: cannot read {}: {error}", path.display()))?;
        if log.bytes.len() > MAX_LOG_BYTES {
            return Err(format!("memory log exceeds {MAX_LOG_BYTES} bytes"));
        }
        let complete_len = log
            .bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |last| last + 1);
        log.bytes.truncate(complete_len);
        for line in log.bytes.split(|byte| *byte == b'\n') {
            if line.len() > MAX_RECORD_BYTES {
                return Err(format!("memory record exceeds {MAX_RECORD_BYTES} bytes"));
            }
            let Ok(record) = provider::parse_json(line) else {
                continue;
            };
            let Some(seq) = record.get("seq").and_then(provider::JVal::as_u64) else {
                continue;
            };
            if seq == 0 {
                continue;
            }
            match record.get("op").and_then(provider::JVal::as_str) {
                Some("add") => {
                    let Some(fact) = record.get("fact").and_then(provider::JVal::as_str) else {
                        continue;
                    };
                    if fact.is_empty() || fact.len() > MAX_FACT_BYTES {
                        return Err(format!("memory fact #{seq} has an invalid byte length"));
                    }
                    log.last_seq = log.last_seq.max(seq);
                    log.facts.insert(seq, fact.to_owned());
                    if log.facts.len() > MAX_FACTS {
                        return Err(format!("memory log exceeds {MAX_FACTS} live facts"));
                    }
                }
                Some("forget") => {
                    log.last_seq = log.last_seq.max(seq);
                    log.facts.remove(&seq);
                }
                _ => {}
            }
        }
        Ok(log)
    }

    fn commit(&mut self, path: &Path, record: &str, limit: usize) -> Result<(), String> {
        if self.bytes.len() + record.len() > limit {
            return Err("memory log is full; archive it before adding more facts".to_string());
        }
        self.bytes.extend_from_slice(record.as_bytes());
        crate::session::write_file_atomic(path, &self.bytes)
            .map_err(|error| format!("memory: cannot commit {}: {error}", path.display()))
    }
}

fn regular_file_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(format!("memory: {} is not a regular file", path.display())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "memory: cannot inspect {}: {error}",
            path.display()
        )),
    }
}

impl MemoryStore {
    pub fn open(dir: &Path) -> Result<Self, String> {
        let path = dir.join("facts.log");
        let log = Log::read(&path)?;
        Ok(Self {
            path,
            facts: log.facts,
        })
    }

    pub fn reload(&mut self) -> Result<(), String> {
        self.facts = Log::read(&self.path)?.facts;
        Ok(())
    }

    pub fn facts(&self) -> Vec<Fact> {
        self.facts
            .iter()
            .map(|(seq, text)| Fact {
                seq: *seq,
                text: text.clone(),
            })
            .collect()
    }

    /// The resolved project log path, so reports can name where the facts
    /// were read from (including when `WISP_CHAT_MEMORY_DIR` moves it).
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> Result<MemoryLock, String> {
        let path = self.path.with_extension("lock");
        fs::create_dir_all(path.parent().expect("memory path has a parent"))
            .map_err(|error| format!("memory: cannot create store directory: {error}"))?;
        regular_file_exists(&path)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| format!("memory: cannot open lock: {error}"))?;
        file.try_lock().map_err(|error| match error {
            std::fs::TryLockError::WouldBlock => {
                "memory: another session is updating facts; retry".to_string()
            }
            std::fs::TryLockError::Error(error) => format!("memory: cannot lock store: {error}"),
        })?;
        Ok(MemoryLock(file))
    }

    pub fn remember(&mut self, fact: &str) -> Result<u64, String> {
        let fact = fact.trim();
        if fact.is_empty() {
            return Err("nothing to remember: say the fact after /remember".to_string());
        }
        if fact.len() > MAX_FACT_BYTES {
            return Err(format!(
                "fact is {} bytes, over the {MAX_FACT_BYTES}-byte cap",
                fact.len()
            ));
        }
        let _lock = self.lock()?;
        let mut log = Log::read(&self.path)?;
        if log.facts.len() >= MAX_FACTS {
            return Err(format!(
                "memory holds {MAX_FACTS} facts: /memory forget <n> frees one"
            ));
        }
        let seq = log.last_seq + 1;
        if i64::try_from(seq).is_err() {
            return Err("memory has exhausted its fact sequences".to_string());
        }
        let line = format!(
            "{{\"seq\":{seq},\"op\":\"add\",\"fact\":{}}}\n",
            provider::esc(fact)
        );
        log.commit(&self.path, &line, MAX_ADD_LOG_BYTES)?;
        log.facts.insert(seq, fact.to_owned());
        self.facts = log.facts;
        Ok(seq)
    }

    pub fn forget(&mut self, seq: u64) -> Result<String, String> {
        let _lock = self.lock()?;
        let mut log = Log::read(&self.path)?;
        let fact = log
            .facts
            .remove(&seq)
            .ok_or_else(|| format!("no fact #{seq}: /memory lists them"))?;
        log.commit(
            &self.path,
            &format!("{{\"seq\":{seq},\"op\":\"forget\"}}\n"),
            MAX_LOG_BYTES,
        )?;
        self.facts = log.facts;
        Ok(fact)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Facts persist across opens and forgets tombstone: a later
    /// open sees the survivors, and the log holds both the add
    /// and the forget — removal without rewriting.
    #[test]
    fn facts_persist_and_forgets_tombstone() {
        let scratch = testsupport::scratch::scratch("wisp-memory-roundtrip");
        let dir = scratch.as_path();
        let mut store = MemoryStore::open(dir).expect("opens");
        assert!(store.path().ends_with("facts.log"), "{:?}", store.path());
        assert!(store.facts().is_empty(), "a fresh store is empty");
        let first = store
            .remember("the build needs Java 21")
            .expect("remembers");
        let second = store.remember("deploy on Fridays only").expect("remembers");
        assert!(first < second, "sequences grow");
        store.forget(first).expect("forgets");
        drop(store);
        let store = MemoryStore::open(dir).expect("reopens");
        let facts = store.facts();
        assert_eq!(
            facts,
            vec![Fact {
                seq: second,
                text: "deploy on Fridays only".to_string()
            }],
            "the survivor persists, the forgotten stays forgotten"
        );
        let log = std::fs::read_to_string(dir.join("facts.log")).expect("log reads");
        assert_eq!(
            log.lines().count(),
            3,
            "two adds and a tombstone, nothing rewritten: {log:?}"
        );
        // Quotes and newlines round-trip through the escaping.
        let mut store = store;
        let seq = store
            .remember("say \"hi\"\nthen leave")
            .expect("escapes round-trip");
        drop(store);
        let store = MemoryStore::open(dir).expect("reopens");
        assert!(
            store
                .facts()
                .iter()
                .any(|fact| fact.seq == seq && fact.text == "say \"hi\"\nthen leave"),
            "escapes survive the file"
        );
    }

    /// Empty, over-cap, full, unknown, and double forgets all
    /// refuse with the reason named — never silently.
    #[test]
    fn bad_facts_and_bad_forgets_refuse_loudly() {
        let scratch = testsupport::scratch::scratch("wisp-memory-refusals");
        let dir = scratch.as_path();
        let mut store = MemoryStore::open(dir).expect("opens");
        assert!(store.remember("   ").is_err(), "empty refuses");
        assert!(
            store.remember(&"x".repeat(MAX_FACT_BYTES + 1)).is_err(),
            "over-cap refuses"
        );
        assert!(store.forget(7).is_err(), "unknown sequences refuse");
        let seq = store.remember("kept").expect("remembers");
        store.forget(seq).expect("forgets once");
        assert!(store.forget(seq).is_err(), "forgetting twice refuses");
        // Malformed lines are skipped, not fatal.
        std::fs::write(dir.join("facts.log"), "not a record\n{\"seq\":9}\n").expect("corrupts");
        let store = MemoryStore::open(dir).expect("still opens");
        assert!(store.facts().is_empty(), "garbage reads as empty");
    }

    #[test]
    fn independent_sessions_retry_contention_and_merge_committed_updates() {
        let scratch = testsupport::scratch::scratch("wisp-memory-shared");
        let dir = scratch.as_path();
        let mut a = MemoryStore::open(dir).expect("first session");
        let mut b = MemoryStore::open(dir).expect("second session");

        let lock = a.lock().expect("first writer holds lock");
        assert!(b.remember("second").unwrap_err().contains("retry"));
        // Simulate a descriptor inherited by a child before exec.
        let inherited = lock.0.try_clone().expect("duplicate descriptor");
        drop(lock);
        assert!(
            a.lock().is_ok(),
            "explicit unlock releases an inherited lock"
        );
        drop(inherited);

        let first = a.remember("first").expect("first add");
        let second = b.remember("second").expect("second add");
        assert!(second > first);
        assert_eq!(b.facts().len(), 2);
        a.forget(second).expect("forget from a stale snapshot");
        b.reload().expect("refresh second session");
        assert_eq!(
            b.facts(),
            vec![Fact {
                seq: first,
                text: "first".into()
            }]
        );
        let mut reopened = MemoryStore::open(dir).expect("open again");
        assert_eq!(reopened.facts(), b.facts());
        assert!(reopened.remember("third").unwrap() > second);
    }

    #[test]
    fn forget_failure_keeps_snapshot_and_next_write_repairs_torn_tail() {
        use std::io::Write as _;

        let scratch = testsupport::scratch::scratch("wisp-memory-repair");
        let dir = scratch.as_path();
        let path = dir.join("facts.log");
        let backup = dir.join("backup");
        let mut store = MemoryStore::open(dir).expect("open store");
        let first = store.remember("first").expect("add fact");
        fs::rename(&path, &backup).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(store.forget(first).is_err());
        assert_eq!(store.facts()[0].seq, first);
        fs::remove_dir(&path).unwrap();
        fs::rename(&backup, &path).unwrap();
        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"seq\":2,\"op\":")
            .unwrap();
        store.remember("second").expect("repair and append");
        let reopened = MemoryStore::open(dir).expect("open recovered store");
        assert_eq!(reopened.facts().len(), 2);
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2);
    }

    #[test]
    fn replay_bounds_record_fact_and_log_sizes() {
        let scratch = testsupport::scratch::scratch("wisp-memory-bounds");
        let dir = scratch.as_path();
        let path = dir.join("facts.log");
        fs::write(&path, format!("{}\n", "x".repeat(MAX_RECORD_BYTES + 1))).unwrap();
        assert!(MemoryStore::open(dir)
            .unwrap_err()
            .contains("record exceeds"));

        let log: String = (1..=MAX_FACTS + 1)
            .map(|seq| format!("{{\"seq\":{seq},\"op\":\"add\",\"fact\":\"x\"}}\n"))
            .collect();
        fs::write(&path, log).unwrap();
        assert!(MemoryStore::open(dir).unwrap_err().contains("live facts"));

        let file = File::create(&path).unwrap();
        file.set_len((MAX_LOG_BYTES + 1) as u64).unwrap();
        assert!(MemoryStore::open(dir).unwrap_err().contains("log exceeds"));
    }
}
