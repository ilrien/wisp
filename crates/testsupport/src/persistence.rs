use std::io;

/// Minimal append/sync seam for consumer tests; not the production journal API.
pub trait Persistence {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn sync(&mut self) -> io::Result<()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    Append,
    /// Writes a prefix then returns WriteZero, modelling a torn tail.
    PartialAppend(usize),
    Sync,
}

#[derive(Debug)]
pub struct MemoryStore {
    bytes: Vec<u8>,
    durable_len: usize,
    capacity: usize,
    fault: Option<Fault>,
}

impl MemoryStore {
    pub fn new(capacity: usize) -> Self {
        Self {
            bytes: Vec::new(),
            durable_len: 0,
            capacity,
            fault: None,
        }
    }

    /// Arms one matching operation; mismatched operations do not consume it.
    /// Re-arming replaces the previous fault explicitly.
    pub fn inject(&mut self, fault: Fault) {
        self.fault = Some(fault);
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn durable_bytes(&self) -> &[u8] {
        &self.bytes[..self.durable_len]
    }

    /// Simulated restart loses all unsynced bytes and disarms faults.
    pub fn crash(&mut self) {
        self.bytes.truncate(self.durable_len);
        self.fault = None;
    }
}

impl Persistence for MemoryStore {
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > self.capacity.saturating_sub(self.bytes.len()) {
            return Err(io::Error::new(
                io::ErrorKind::OutOfMemory,
                "fixture capacity exceeded",
            ));
        }
        match self.fault {
            Some(Fault::Append) => {
                self.fault = None;
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "injected append failure",
                ));
            }
            Some(Fault::PartialAppend(n)) => {
                self.fault = None;
                self.bytes.extend_from_slice(&bytes[..n.min(bytes.len())]);
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "injected partial append",
                ));
            }
            _ => {}
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn sync(&mut self) -> io::Result<()> {
        if self.fault == Some(Fault::Sync) {
            self.fault = None;
            return Err(io::Error::other("injected sync failure"));
        }
        self.durable_len = self.bytes.len();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_failure_and_partial_tail_reproduce_without_touching_disk() {
        let mut store = MemoryStore::new(12);
        store.append(b"stable").unwrap();
        store.sync().unwrap();
        store.inject(Fault::Append);
        assert_eq!(
            store.append(b"no").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(store.bytes(), b"stable");
        store.inject(Fault::PartialAppend(2));
        assert_eq!(
            store.append(b"tail").unwrap_err().kind(),
            io::ErrorKind::WriteZero
        );
        assert_eq!(store.bytes(), b"stableta");
        assert_eq!(store.durable_bytes(), b"stable");
        store.crash();
        assert_eq!(store.bytes(), b"stable");
    }

    #[test]
    fn failed_sync_does_not_acknowledge_and_fault_is_one_shot() {
        let mut store = MemoryStore::new(4);
        store.inject(Fault::Sync);
        store.append(b"a").unwrap();
        assert!(store.sync().is_err());
        assert_eq!(store.durable_bytes(), b"");
        store.sync().unwrap();
        assert_eq!(store.durable_bytes(), b"a");
        store.append(b"b").unwrap();
        store.crash();
        assert_eq!(store.bytes(), b"a");
        assert_eq!(
            store.append(b"1234").unwrap_err().kind(),
            io::ErrorKind::OutOfMemory
        );
        assert_eq!(store.bytes(), b"a");
    }
}
