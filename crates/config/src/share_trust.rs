//! Operator trust keys for signed catalog sharing (fleet-share-v0).
//!
//! The local half of `share`'s [`TrustSet`][share]: the raw
//! Ed25519 public keys this operator accepts catalog envelopes from.
//! One lowercase hex key per line, `#` comments and blanks ignored —
//! an operator-readable file an operator can audit by eye. Removing a
//! key is the revocation story; there is no registry, no lookup, no
//! rotation protocol. Created 0600 + atomic like the project-trust
//! file: the keys are public, but a writable-by-others trust file
//! would let anyone trust anyone.

use std::path::{Path, PathBuf};

use super::trust::{TrustError, TRUST_DIR};

/// Env override for the trust-keys file location (tests, portable homes).
pub const SHARE_TRUST_FILE_ENV: &str = "WISP_SHARE_TRUST_FILE";
const SHARE_TRUST_FILE_NAME: &str = "share-trust";

/// Resolves the trust-keys file: explicit env override, else
/// `$HOME/.config/wisp/share-trust`.
pub fn default_path() -> Result<PathBuf, TrustError> {
    if let Some(path) = std::env::var_os(SHARE_TRUST_FILE_ENV) {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or(TrustError::Io {
            path: PathBuf::from("~/.config/wisp/share-trust"),
            message: format!("{SHARE_TRUST_FILE_ENV} unset and HOME unset"),
        })?;
    Ok(home
        .join(".config")
        .join(TRUST_DIR)
        .join(SHARE_TRUST_FILE_NAME))
}

fn decode_hex_key(word: &str) -> Option<[u8; 32]> {
    // `word.len()` is BYTES and the slice below indexes bytes, so a
    // 64-byte key made of 4-byte characters reached the slice and
    // panicked on the first char boundary it crossed: a hand-edited
    // file is user input, and user input must fail the parse, never
    // abort the process. The ASCII gate is the real precondition —
    // hex digits are ASCII, so anything else is not a key — and the
    // length check then means what it says.
    if !word.is_ascii() || word.len() != 64 {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, slot) in key.iter_mut().enumerate() {
        // `word` is ASCII and 64 bytes at this point, so both indexes
        // are char boundaries and this cannot panic.
        let byte = u8::from_str_radix(&word[2 * i..2 * i + 2], 16).ok()?;
        *slot = byte;
    }
    Some(key)
}

pub(crate) fn encode_hex_key(key: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for byte in key {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out
}

/// Trusted operator public keys, in file order. A missing file means
/// no trust yet — unknown signers refuse, they never prompt.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ShareTrust {
    keys: Vec<[u8; 32]>,
}

impl ShareTrust {
    /// Loads the store; a missing file means an empty trust set.
    /// Anything else unreadable or malformed is an error naming the
    /// line, so a hand-edited file fails loudly rather than trusting
    /// a prefix of itself.
    pub fn load(path: &Path) -> Result<Self, TrustError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self { keys: Vec::new() });
            }
            Err(error) => {
                return Err(TrustError::Io {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                });
            }
        };
        let mut keys = Vec::new();
        for (index, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some(key) = decode_hex_key(line) else {
                return Err(TrustError::Malformed {
                    path: path.to_path_buf(),
                    line: (index + 1) as u32,
                });
            };
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        Ok(Self { keys })
    }

    /// Trusts a key; an already-trusted key is a no-op reporting
    /// `false`, so scripting `trust-add` twice is not an error.
    pub fn add(&mut self, key: [u8; 32]) -> bool {
        if self.keys.contains(&key) {
            return false;
        }
        self.keys.push(key);
        true
    }

    /// Forgets a key, reporting whether one was held.
    pub fn remove(&mut self, key: &[u8; 32]) -> bool {
        let before = self.keys.len();
        self.keys.retain(|held| held != key);
        self.keys.len() != before
    }

    /// Trusted keys in file order.
    pub fn keys(&self) -> &[[u8; 32]] {
        &self.keys
    }

    /// Persists atomically (exclusive sibling temp file + rename)
    /// with 0600 permissions, the same dance as the project-trust
    /// store: a killed write never leaves a half file, and the temp
    /// is `O_EXCL` and pid-qualified so concurrent sessions never
    /// share — or hijack — each other's file.
    pub fn save(&self, path: &Path) -> Result<(), TrustError> {
        let mut text =
            String::from("# wisp share trust: one lowercase hex Ed25519 public key per line\n");
        for key in &self.keys {
            text.push_str(&encode_hex_key(key));
            text.push('\n');
        }
        super::trust::atomic_save(path, &text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wisp-share-trust-test-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir.join("share-trust")
    }

    fn key(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    #[test]
    fn a_missing_trust_file_means_no_trust() {
        let path = scratch_path("missing");
        let trust = ShareTrust::load(&path).expect("missing file loads empty");
        assert!(trust.keys().is_empty());
    }

    #[test]
    fn trust_keys_round_trip_through_add_save_and_load() {
        let path = scratch_path("roundtrip");
        let mut trust = ShareTrust::load(&path).expect("loads empty");
        assert!(trust.add(key(0x11)));
        assert!(!trust.add(key(0x11)), "second add is a no-op");
        assert!(trust.add(key(0x22)));
        trust.save(&path).expect("saves");
        let reloaded = ShareTrust::load(&path).expect("reloads");
        assert_eq!(reloaded.keys(), &[key(0x11), key(0x22)]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "trust file is owner-only");
        }
    }

    #[test]
    fn removing_a_key_forgets_it_and_nothing_else() {
        let path = scratch_path("remove");
        let mut trust = ShareTrust::default();
        trust.add(key(0x11));
        trust.add(key(0x22));
        assert!(trust.remove(&key(0x11)));
        assert!(!trust.remove(&key(0x11)), "already gone");
        trust.save(&path).expect("saves");
        let reloaded = ShareTrust::load(&path).expect("reloads");
        assert_eq!(reloaded.keys(), &[key(0x22)]);
    }

    #[test]
    fn a_malformed_line_fails_with_its_number() {
        let path = scratch_path("malformed");
        std::fs::write(&path, format!("{}xyz\n", encode_hex_key(&key(0x11)))).expect("fixture");
        let error = ShareTrust::load(&path).expect_err("bad hex refuses");
        assert!(
            matches!(error, TrustError::Malformed { line: 1, .. }),
            "names line 1: {error}"
        );
    }

    /// A multi-byte character in the key column fails the parse.
    ///
    /// The store is hand-editable, so every byte in it is user input.
    /// The old decoder checked `len() == 64` — BYTES — and then sliced
    /// by byte index, so 16 four-byte characters (64 bytes, 16 chars)
    /// passed the gate and panicked on the first char boundary it
    /// crossed. A malformed key must be `Malformed` with a line
    /// number, the same as any other bad line: a panic is not a
    /// diagnostic, and it took the whole CLI down with it.
    #[test]
    fn a_multi_byte_key_fails_the_parse_instead_of_panicking() {
        let path = scratch_path("multibyte");
        // Exactly 64 bytes, so a length-only gate accepts it.
        let word = "\u{1F600}".repeat(16);
        assert_eq!(word.len(), 64, "the fixture must defeat a byte-length gate");
        std::fs::write(&path, format!("{word}\n")).expect("fixture");
        let error = ShareTrust::load(&path).expect_err("a multi-byte key refuses");
        assert!(
            matches!(error, TrustError::Malformed { line: 1, .. }),
            "names line 1 rather than panicking: {error}"
        );
    }

    #[test]
    fn comments_and_blanks_are_ignored_but_duplicates_dedupe() {
        let path = scratch_path("comments");
        let hex = encode_hex_key(&key(0x33));
        std::fs::write(&path, format!("# operators\n\n{hex}\n{hex}\n")).expect("fixture");
        let trust = ShareTrust::load(&path).expect("loads");
        assert_eq!(trust.keys(), &[key(0x33)]);
    }
}
