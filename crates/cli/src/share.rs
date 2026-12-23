//! Signed catalog sharing operator surface (fleet-share-v0).
//!
//! Thin argv verbs over the `share` library: the operator's
//! keypair never leaves their disk, trust lives in the local
//! share-trust file, and envelopes travel as files — no registry, no
//! network, no discovery. Session verbs (`/share export|import|verify`)
//! live in [`crate::session`] and reuse these helpers; only what a
//! headless run needs is here.
//!
//! What travels: the coding loadout catalog (plus project-local
//! plugins) — never the host shell/edit tools and never connected
//! MCP tools, which are session-local by construction and would be
//! unusable names anywhere else.

use std::path::{Path, PathBuf};

pub const SHARE_USAGE: &str = "usage: wisp share keygen --out <priv> [--pub <pub>] | export --key <priv> --out <file> [--days N] [--project-dir <dir>] | verify --in <file> | import --in <file> [--project-dir <dir>] | trust-add <pubkey-file> | trust-list | trust-remove <key-id-or-hex>";

/// Default envelope lifetime: long enough to hand a file to a peer,
/// short enough that a stolen file is a bounded weapon.
pub const DEFAULT_LIFETIME_DAYS: u64 = 30;

/// One parsed `wisp share` invocation.
#[derive(Debug, PartialEq, Eq)]
pub enum ShareVerb {
    Keygen {
        priv_out: PathBuf,
        pub_out: PathBuf,
    },
    Export {
        key: PathBuf,
        out: PathBuf,
        days: u64,
        project_dir: Option<PathBuf>,
    },
    Verify {
        input: PathBuf,
    },
    Import {
        input: PathBuf,
        project_dir: Option<PathBuf>,
    },
    TrustAdd {
        key_file: PathBuf,
    },
    TrustList,
    TrustRemove {
        wanted: String,
    },
}

fn flag_value(tail: &[String], flag: &str) -> Result<(String, Vec<String>), String> {
    let Some((value, rest)) = tail.split_first() else {
        return Err(format!("{flag} needs a value"));
    };
    Ok((value.clone(), rest.to_vec()))
}

/// Parses one argv verb; anything else is a usage error, never a
/// guessed invocation.
pub fn parse_share(argv: Vec<String>) -> Result<ShareVerb, String> {
    let Some((verb, tail)) = argv.split_first() else {
        return Err("wisp share needs a verb".to_string());
    };
    let mut tail = tail.to_vec();
    match verb.as_str() {
        "keygen" => {
            let mut priv_out: Option<PathBuf> = None;
            let mut pub_out: Option<PathBuf> = None;
            while let Some((flag, rest)) = tail.split_first() {
                match flag.as_str() {
                    "--out" => {
                        let (value, next) = flag_value(rest, "--out")?;
                        priv_out = Some(PathBuf::from(value));
                        tail = next;
                    }
                    "--pub" => {
                        let (value, next) = flag_value(rest, "--pub")?;
                        pub_out = Some(PathBuf::from(value));
                        tail = next;
                    }
                    other => return Err(format!("keygen: unexpected {other:?}")),
                }
            }
            let Some(priv_out) = priv_out else {
                return Err("keygen needs --out <priv>".to_string());
            };
            // The public half defaults beside the private half: the
            // operator asked for a pair, and a bare private file
            // invites a later `--pub` guess at the wrong path.
            let pub_out = pub_out.unwrap_or_else(|| {
                let mut fallback = priv_out.as_os_str().to_owned();
                fallback.push(".pub");
                PathBuf::from(fallback)
            });
            Ok(ShareVerb::Keygen { priv_out, pub_out })
        }
        "export" => {
            let mut key: Option<PathBuf> = None;
            let mut out: Option<PathBuf> = None;
            let mut days = DEFAULT_LIFETIME_DAYS;
            let mut project_dir: Option<PathBuf> = None;
            while let Some((flag, rest)) = tail.split_first() {
                match flag.as_str() {
                    "--key" => {
                        let (value, next) = flag_value(rest, "--key")?;
                        key = Some(PathBuf::from(value));
                        tail = next;
                    }
                    "--out" => {
                        let (value, next) = flag_value(rest, "--out")?;
                        out = Some(PathBuf::from(value));
                        tail = next;
                    }
                    "--days" => {
                        let (value, next) = flag_value(rest, "--days")?;
                        days = value
                            .parse()
                            .map_err(|_| "--days needs a number".to_string())?;
                        if days == 0 || days > 366 {
                            return Err("--days must be 1..=366".to_string());
                        }
                        tail = next;
                    }
                    "--project-dir" => {
                        let (value, next) = flag_value(rest, "--project-dir")?;
                        project_dir = Some(PathBuf::from(value));
                        tail = next;
                    }
                    other => return Err(format!("export: unexpected {other:?}")),
                }
            }
            let (Some(key), Some(out)) = (key, out) else {
                return Err("export needs --key <priv> and --out <file>".to_string());
            };
            Ok(ShareVerb::Export {
                key,
                out,
                days,
                project_dir,
            })
        }
        "verify" => {
            let mut input: Option<PathBuf> = None;
            while let Some((flag, rest)) = tail.split_first() {
                match flag.as_str() {
                    "--in" => {
                        let (value, next) = flag_value(rest, "--in")?;
                        input = Some(PathBuf::from(value));
                        tail = next;
                    }
                    other => return Err(format!("verify: unexpected {other:?}")),
                }
            }
            let Some(input) = input else {
                return Err("verify needs --in <file>".to_string());
            };
            Ok(ShareVerb::Verify { input })
        }
        "import" => {
            let mut input: Option<PathBuf> = None;
            let mut project_dir: Option<PathBuf> = None;
            while let Some((flag, rest)) = tail.split_first() {
                match flag.as_str() {
                    "--in" => {
                        let (value, next) = flag_value(rest, "--in")?;
                        input = Some(PathBuf::from(value));
                        tail = next;
                    }
                    "--project-dir" => {
                        let (value, next) = flag_value(rest, "--project-dir")?;
                        project_dir = Some(PathBuf::from(value));
                        tail = next;
                    }
                    other => return Err(format!("import: unexpected {other:?}")),
                }
            }
            let Some(input) = input else {
                return Err("import needs --in <file>".to_string());
            };
            Ok(ShareVerb::Import { input, project_dir })
        }
        "trust-add" => {
            let [key_file] = tail.as_slice() else {
                return Err("trust-add needs exactly one <pubkey-file>".to_string());
            };
            Ok(ShareVerb::TrustAdd {
                key_file: PathBuf::from(key_file),
            })
        }
        "trust-list" => {
            if !tail.is_empty() {
                return Err("trust-list takes no arguments".to_string());
            }
            Ok(ShareVerb::TrustList)
        }
        "trust-remove" => {
            let [wanted] = tail.as_slice() else {
                return Err("trust-remove needs exactly one <key-id-or-hex>".to_string());
            };
            Ok(ShareVerb::TrustRemove {
                wanted: wanted.clone(),
            })
        }
        other => Err(format!("unknown share verb {other:?}")),
    }
}

/// Seconds since the Unix epoch; share lifetimes are epoch seconds.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Loads the operator's trust-keys file (path, store).
pub fn load_trust() -> Result<(PathBuf, config::share_trust::ShareTrust), String> {
    let path =
        config::share_trust::default_path().map_err(|error| format!("share trust: {error}"))?;
    let trust = config::share_trust::ShareTrust::load(&path)
        .map_err(|error| format!("share trust: {error}"))?;
    Ok((path, trust))
}

/// Reads an operator public key file: raw 32 bytes (the documented
/// travel format) or 64 lowercase hex characters (what `trust-list`
/// prints, so its output feeds `trust-remove`).
pub fn read_public_key_file(path: &Path) -> Result<[u8; share::PUBLIC_LEN], String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("share: read {}: {error}", path.display()))?;
    if bytes.len() == share::PUBLIC_LEN {
        let mut key = [0u8; share::PUBLIC_LEN];
        key.copy_from_slice(&bytes);
        return Ok(key);
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("share: {} is neither raw 32 bytes nor hex", path.display()))?;
    let word = text.trim();
    if word.len() != 2 * share::PUBLIC_LEN || !word.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "share: {} is neither raw 32 bytes nor 64 hex characters",
            path.display()
        ));
    }
    let mut key = [0u8; share::PUBLIC_LEN];
    for (i, slot) in key.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&word[2 * i..2 * i + 2], 16)
            .map_err(|_| format!("share: {} has bad hex", path.display()))?;
    }
    Ok(key)
}

/// Reads a PKCS#8 operator private key file; the bytes are held only
/// long enough to sign.
pub fn read_private_key_file(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| format!("share: read {}: {error}", path.display()))
}

/// The shareable catalog for a project dir: the coding loadout plus
/// project-local plugins, activated headless the way session open
/// does. Host shell/edit and connected MCP tools are session-local
/// and never travel.
pub fn shareable_catalog(
    project_dir: Option<&Path>,
) -> Result<pluginapi::approval::ToolCatalog, String> {
    let root = project_dir
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .ok_or_else(|| "share: project dir unreachable".to_string())?;
    let (local, warning) = crate::session::ChatSession::read_local_plugin_config();
    if let Some(warning) = warning {
        eprintln!("share: {warning}");
    }
    let loadout = crate::loadout::activate_with_local_plugins(
        crate::loadout::LoadoutName::Coding,
        &root,
        local.as_ref(),
    )
    .map_err(|error| format!("share: coding loadout preflight failed: {error}"))?;
    Ok(loadout.catalog().clone())
}

/// Catalog entries as `(descriptor, owning-plugin)` pairs — the base
/// `share::merge` checks an import against.
pub fn catalog_pairs(
    catalog: &pluginapi::approval::ToolCatalog,
) -> Vec<(pluginapi::approval::ToolDescriptor, String)> {
    catalog
        .iter()
        .map(|(_, entry)| (entry.descriptor.clone(), entry.plugin.as_str().to_string()))
        .collect()
}

/// Verifies an envelope file against local trust and reports it.
/// Returns the verified envelope for callers that merge next.
pub fn verify_file(path: &Path) -> Result<share::VerifiedEnvelope, String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("share: read {}: {error}", path.display()))?;
    let (_, trust) = load_trust()?;
    let trust_set = share::TrustSet::new(trust.keys().to_vec());
    share::verify(&bytes, &trust_set, now_secs())
        .map_err(|error| format!("share: verify {}: {error}", path.display()))
}

/// One-line human report of a verified envelope.
pub fn describe_verified(envelope: &share::VerifiedEnvelope) -> String {
    let mut report = format!(
        "share: verified {} tool(s) from signer {} (valid {}..{})",
        envelope.entries.len(),
        share::hex(&envelope.key_id),
        envelope.issued,
        envelope.expires
    );
    for entry in &envelope.entries {
        report.push_str(&format!(
            "\n  {} (plugin {})",
            entry.descriptor.name, entry.plugin
        ));
    }
    report
}

/// Writes bytes atomically with owner-only permissions (exclusive
/// sibling temp + rename): key material and envelopes alike never
/// pass through a half-written file.
fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("share: write {}: {error}", path.display()))?;
        }
    }
    let pid = std::process::id();
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;
    for attempt in 0..100 {
        let tmp = path.with_extension(format!("{pid}-{attempt}.tmp"));
        #[cfg(unix)]
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp);
        #[cfg(not(unix))]
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp);
        let file = match file {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(format!("share: write {}: {error}", path.display()));
            }
        };
        let write = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut file = file;
            file.write_all(bytes)?;
            drop(file);
            std::fs::rename(&tmp, path)?;
            Ok(())
        })();
        if write.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        return write.map_err(|error| format!("share: write {}: {error}", path.display()));
    }
    Err(format!("share: write {}: temp contention", path.display()))
}

fn run_keygen(priv_out: &Path, pub_out: &Path) -> i32 {
    // A key that already exists is REFUSED, not replaced. `keygen`
    // renames a finished temp file over the destination, and `rename`
    // replaces — so re-running it on a path the operator already uses
    // destroyed that private key with exit 0. Envelopes exported under
    // the old identity can never be signed again, and every peer's
    // `trust-add` entry for the old public half is permanently unusable
    // while `trust-list` still lists it. A secret whose loss is
    // irreversible has to be protected by a refusal, not by a note in
    // the docs: deleting it is one `rm`, but regenerating it is not
    // possible at all.
    for path in [priv_out, pub_out] {
        if path.exists() {
            eprintln!(
                "share keygen: refusing to overwrite {} — a key that already exists is \
                 somebody's signing identity; move it aside or name another --out/--pub",
                path.display()
            );
            return 1;
        }
    }
    let key = match share::OperatorKey::generate() {
        Ok(key) => key,
        Err(error) => {
            eprintln!("share keygen: {error}");
            return 1;
        }
    };
    if let Err(error) = atomic_write_private(priv_out, key.pkcs8()) {
        eprintln!("share keygen: {error}");
        return 1;
    }
    if let Err(error) = atomic_write_private(pub_out, &key.public()) {
        eprintln!("share keygen: {error}");
        return 1;
    }
    println!(
        "share: keypair written (private {}, public {}, id {})",
        priv_out.display(),
        pub_out.display(),
        share::hex(&share::key_id(&key.public()))
    );
    0
}

fn run_export(key_path: &Path, out: &Path, days: u64, project_dir: Option<&Path>) -> i32 {
    let pkcs8 = match read_private_key_file(key_path) {
        Ok(pkcs8) => pkcs8,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let key = match share::OperatorKey::from_pkcs8(&pkcs8) {
        Ok(key) => key,
        Err(error) => {
            eprintln!(
                "share export: {key_path}: {error}",
                key_path = key_path.display()
            );
            return 1;
        }
    };
    let catalog = match shareable_catalog(project_dir) {
        Ok(catalog) => catalog,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let entries: Vec<share::ShareEntry> = catalog
        .iter()
        .map(|(_, entry)| share::ShareEntry {
            descriptor: entry.descriptor.clone(),
            plugin: entry.plugin.as_str().to_string(),
        })
        .collect();
    let now = now_secs();
    let envelope = match share::export(&entries, &key, now, now + days * 24 * 3600) {
        Ok(envelope) => envelope,
        Err(error) => {
            eprintln!("share export: {error}");
            return 1;
        }
    };
    if let Err(error) = atomic_write_private(out, &envelope) {
        eprintln!("{error}");
        return 1;
    }
    println!(
        "share: exported {} tool(s) to {} (signer {}, valid {}..{})",
        entries.len(),
        out.display(),
        share::hex(&share::key_id(&key.public())),
        now,
        now + days * 24 * 3600
    );
    0
}

fn run_verify(input: &Path) -> i32 {
    match verify_file(input) {
        Ok(envelope) => {
            println!("{}", describe_verified(&envelope));
            0
        }
        Err(error) => {
            eprintln!("{error}");
            1
        }
    }
}

/// Headless import: verify, then merge-check against the project
/// loadout catalog and report. Nothing persists — a headless run has
/// no live loop to stage into, so `import` here is the dry run and
/// `/share import` in a session is the commit.
fn run_import(input: &Path, project_dir: Option<&Path>) -> i32 {
    let envelope = match verify_file(input) {
        Ok(envelope) => envelope,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let catalog = match shareable_catalog(project_dir) {
        Ok(catalog) => catalog,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let base = catalog_pairs(&catalog);
    match share::merge(&base, &envelope.entries) {
        Ok(merged) => {
            let fresh = merged.len() - base.len();
            println!(
                "share: import clean — {} tool(s) from signer {}, {} already present, {} new; nothing persisted (run /share import in a session to stage)",
                envelope.entries.len(),
                share::hex(&envelope.key_id),
                envelope.entries.len() - fresh,
                fresh
            );
            0
        }
        Err(error) => {
            eprintln!("share: import refused: {error}");
            1
        }
    }
}

fn run_trust_add(key_file: &Path) -> i32 {
    let key = match read_public_key_file(key_file) {
        Ok(key) => key,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let (path, mut trust) = match load_trust() {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    let fresh = trust.add(key);
    if let Err(error) = trust
        .save(&path)
        .map_err(|error| format!("share trust: {error}"))
    {
        eprintln!("{error}");
        return 1;
    }
    let id = share::hex(&share::key_id(&key));
    if fresh {
        println!("share: trusted {id} ({})", path.display());
    } else {
        println!("share: already trusted {id}");
    }
    0
}

fn run_trust_list() -> i32 {
    let (path, trust) = match load_trust() {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    if trust.keys().is_empty() {
        println!("share: no trusted keys ({})", path.display());
        return 0;
    }
    for key in trust.keys() {
        println!("{}  {}", share::hex(&share::key_id(key)), share::hex(key));
    }
    0
}

fn run_trust_remove(wanted: &str) -> i32 {
    let (path, mut trust) = match load_trust() {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("{error}");
            return 1;
        }
    };
    // Full hex matches exactly; a key id matches by prefix of the
    // signer's id, and refuses when it names zero — or more than
    // one — trusted key.
    let wanted = wanted.trim().to_lowercase();
    let mut candidates: Vec<[u8; share::PUBLIC_LEN]> = Vec::new();
    if wanted.len() == 2 * share::PUBLIC_LEN && wanted.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        let mut key = [0u8; share::PUBLIC_LEN];
        for (i, slot) in key.iter_mut().enumerate() {
            slot.clone_from(&u8::from_str_radix(&wanted[2 * i..2 * i + 2], 16).unwrap_or(0));
        }
        candidates.push(key);
    } else {
        for key in trust.keys() {
            if share::hex(&share::key_id(key)).starts_with(&wanted) {
                candidates.push(*key);
            }
        }
    }
    if candidates.is_empty() {
        eprintln!("share: trust-remove: no trusted key matches {wanted:?}");
        return 1;
    }
    if candidates.len() > 1 {
        eprintln!(
            "share: trust-remove: {wanted:?} matches {} keys; name one fully",
            candidates.len()
        );
        return 1;
    }
    let key = candidates[0];
    if !trust.remove(&key) {
        eprintln!("share: trust-remove: key not trusted");
        return 1;
    }
    if let Err(error) = trust
        .save(&path)
        .map_err(|error| format!("share trust: {error}"))
    {
        eprintln!("{error}");
        return 1;
    }
    println!(
        "share: forgot {} ({})",
        share::hex(&share::key_id(&key)),
        path.display()
    );
    0
}

/// Argv entry point: prints the report and exits 0, or prints the
/// reason and exits 1 (usage errors exit 2 through the caller). The
/// verb rides in `argv` the way `probe` does for `wisp mcp probe`;
/// anything else is a usage error.
pub fn run(argv: Vec<String>) -> ! {
    let verb = match parse_share(argv) {
        Err(error) => {
            eprintln!("wisp share: {error}");
            eprintln!("{SHARE_USAGE}");
            std::process::exit(2);
        }
        Ok(verb) => verb,
    };
    let code = match verb {
        ShareVerb::Keygen { priv_out, pub_out } => run_keygen(&priv_out, &pub_out),
        ShareVerb::Export {
            key,
            out,
            days,
            project_dir,
        } => run_export(&key, &out, days, project_dir.as_deref()),
        ShareVerb::Verify { input } => run_verify(&input),
        ShareVerb::Import { input, project_dir } => run_import(&input, project_dir.as_deref()),
        ShareVerb::TrustAdd { key_file } => run_trust_add(&key_file),
        ShareVerb::TrustList => run_trust_list(),
        ShareVerb::TrustRemove { wanted } => run_trust_remove(&wanted),
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_share_needs_a_verb_and_names_unknown_verbs() {
        assert!(parse_share(vec![]).is_err());
        assert!(parse_share(vec!["frobnicate".to_string()]).is_err());
    }

    #[test]
    fn parse_share_keygen_defaults_the_public_half_beside_the_private() {
        let verb = parse_share(vec![
            "keygen".to_string(),
            "--out".to_string(),
            "op.key".to_string(),
        ])
        .expect("parses");
        assert_eq!(
            verb,
            ShareVerb::Keygen {
                priv_out: PathBuf::from("op.key"),
                pub_out: PathBuf::from("op.key.pub"),
            }
        );
    }

    #[test]
    fn parse_share_export_bounds_the_lifetime() {
        let argv = |days: &str| {
            vec![
                "export".to_string(),
                "--key".to_string(),
                "op.key".to_string(),
                "--out".to_string(),
                "cat.wisp".to_string(),
                "--days".to_string(),
                days.to_string(),
            ]
        };
        assert!(parse_share(argv("0")).is_err());
        assert!(parse_share(argv("367")).is_err());
        assert!(parse_share(argv("abc")).is_err());
        let verb = parse_share(argv("90")).expect("parses");
        assert!(matches!(verb, ShareVerb::Export { days: 90, .. }));
    }

    #[test]
    fn parse_share_export_needs_key_and_out() {
        assert!(parse_share(vec![
            "export".to_string(),
            "--key".to_string(),
            "k".to_string()
        ])
        .is_err());
        assert!(parse_share(vec!["trust-list".to_string(), "extra".to_string()]).is_err());
        assert!(parse_share(vec!["trust-remove".to_string()]).is_err());
    }

    #[test]
    fn read_public_key_file_accepts_raw_and_hex() {
        let dir = std::env::temp_dir().join(format!("wisp-share-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        let raw = dir.join("k.raw");
        std::fs::write(&raw, [0xabu8; 32]).expect("fixture");
        assert_eq!(read_public_key_file(&raw).expect("raw"), [0xabu8; 32]);
        let hexed = dir.join("k.hex");
        std::fs::write(&hexed, "ab".repeat(32)).expect("fixture");
        assert_eq!(read_public_key_file(&hexed).expect("hex"), [0xabu8; 32]);
        let bad = dir.join("k.bad");
        std::fs::write(&bad, b"nope").expect("fixture");
        assert!(read_public_key_file(&bad).is_err());
    }
}
