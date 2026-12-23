//! `Cargo.toml` → `wisp-plugin.json` bridge (direction plan, Unit 4).
//!
//! A cargo project declares its plugin identity in
//! `[package.metadata.wisp]`; [`materialize_cargo_manifest`] derives a
//! hashed `wisp-plugin.json` beside its `Cargo.toml` so the existing
//! `install_local` / `install_cargo` flows consume it unchanged:
//!
//! ```toml
//! [package.metadata.wisp]
//! entry = "bin/my-plugin"   # file flow: must be listed in `files`
//! binary = "my-plugin"      # cargo flow: built, never listed
//! files = ["README.md"]     # hashed companions (defaults below)
//! abi = '{"protocol": "v0", ...}'  # JSON string, validated like a manifest block
//! ```
//!
//! Only a deliberately small TOML subset is recognized (string
//! values, string arrays, `#` comments, `[dotted.sections]`); the
//! parse is strict and anything else is refused, never guessed.
//! `name`/`version` default to the `[package]` values. A hand-touched
//! manifest newer than `Cargo.toml` is used as-is; a stale one
//! regenerates, keeping a validated `abi` block the metadata does
//! not replace.

use super::{
    atomic_write, clean_relpath, hex_bytes, parse_abi_descriptor, parse_manifest_bytes,
    render_manifest, AbiDescriptor, InstallError, Manifest, ManifestFile, MANIFEST_NAME, MAX_FILES,
    MAX_FILE_BYTES, MAX_MANIFEST_BYTES,
};
use corelib::ids::PluginId;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Largest `Cargo.toml` accepted.
const MAX_CARGO_TOML_BYTES: u64 = MAX_MANIFEST_BYTES;

/// Ensures `wisp-plugin.json` for a cargo project, returning the
/// manifest path and whether it was (re)generated.
///
/// - Missing manifest → derive and write.
/// - `Cargo.toml` newer than the manifest → the derivation is stale,
///   regenerate (a version bump flows into `update` this way).
/// - Manifest newer → the operator hand-touched it; use as-is, never
///   silently overwrite.
///
/// mtime granularity is filesystem-dependent; edits within the same
/// tick as the derivation are treated as already applied.
pub fn materialize_cargo_manifest(project_dir: &Path) -> Result<PathBuf, InstallError> {
    let destination = project_dir.join(MANIFEST_NAME);
    if let Ok(manifest_meta) = fs::symlink_metadata(&destination) {
        if manifest_meta.file_type().is_symlink() {
            return Err(InstallError::Manifest {
                name: unnamed_name(project_dir),
                reason: "wisp-plugin.json is a symlink".to_string(),
            });
        }
        let cargo_meta = fs::symlink_metadata(project_dir.join("Cargo.toml")).map_err(|_| {
            InstallError::Manifest {
                name: unnamed_name(project_dir),
                reason: "cannot read Cargo.toml".to_string(),
            }
        })?;
        let stale = manifest_meta
            .modified()
            .ok()
            .and_then(|manifest_time| {
                cargo_meta
                    .modified()
                    .ok()
                    .map(|cargo_time| cargo_time > manifest_time)
            })
            .unwrap_or(true);
        if !stale {
            return Ok(destination);
        }
    }
    derive_cargo_manifest(project_dir)
}

/// Derives and writes `wisp-plugin.json`, overwriting unconditionally.
/// Prefer [`materialize_cargo_manifest`], which protects hand edits.
fn derive_cargo_manifest(project_dir: &Path) -> Result<PathBuf, InstallError> {
    let unnamed = || InstallError::Manifest {
        name: project_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "<unknown>".to_string()),
        reason: "cannot read Cargo.toml".to_string(),
    };
    if !project_dir.is_absolute() {
        return Err(InstallError::Manifest {
            name: unnamed_name(project_dir),
            reason: "project dir must be an absolute path".to_string(),
        });
    }
    let manifest_path = project_dir.join(MANIFEST_NAME);
    let cargo_bytes = fs::read(project_dir.join("Cargo.toml")).ok();
    // Fast path: hand-maintained manifests (no metadata section to
    // derive from) are used as-is. The substring gate is only a
    // pre-check; the strict parser below validates for real.
    let has_metadata = cargo_bytes
        .as_ref()
        .is_some_and(|bytes| String::from_utf8_lossy(bytes).contains("[package.metadata.wisp]"));
    if manifest_path.is_file() && !has_metadata {
        return Ok(manifest_path);
    }
    let bytes = cargo_bytes.ok_or_else(unnamed)?;
    if bytes.len() as u64 > MAX_CARGO_TOML_BYTES {
        return Err(InstallError::Manifest {
            name: unnamed_name(project_dir),
            reason: "Cargo.toml past 64 KiB".to_string(),
        });
    }
    let text = String::from_utf8(bytes).map_err(|_| InstallError::Manifest {
        name: unnamed_name(project_dir),
        reason: "Cargo.toml is not UTF-8".to_string(),
    })?;
    let doc = parse_toml_subset(&text).map_err(|reason| InstallError::Manifest {
        name: unnamed_name(project_dir),
        reason,
    })?;
    // Hand-maintained manifests (no metadata section) are used
    // as-is; there is nothing to derive.
    if !doc.contains_key("package.metadata.wisp") {
        let destination = project_dir.join(MANIFEST_NAME);
        if destination.is_file() {
            return Ok(destination);
        }
        return Err(InstallError::Manifest {
            name: unnamed_name(project_dir),
            reason: "Cargo.toml has no [package.metadata.wisp]".to_string(),
        });
    }
    let package = doc.get("package").ok_or_else(|| InstallError::Manifest {
        name: unnamed_name(project_dir),
        reason: "Cargo.toml has no [package]".to_string(),
    })?;
    let wisp = doc
        .get("package.metadata.wisp")
        .ok_or_else(|| InstallError::Manifest {
            name: unnamed_name(project_dir),
            reason: "Cargo.toml has no [package.metadata.wisp]".to_string(),
        })?;
    let package_name = required_str(package, "name", project_dir)?;
    let package_version = required_str(package, "version", project_dir)?;
    let name = match opt_str(wisp, "name", project_dir)? {
        Some(value) => value,
        None => package_name.clone(),
    };
    PluginId::new(&name).map_err(|error| InstallError::Manifest {
        name: name.clone(),
        reason: format!("bad plugin name: {error}"),
    })?;
    let version = match opt_str(wisp, "version", project_dir)? {
        Some(value) => value,
        None => package_version.clone(),
    };
    if version.is_empty() {
        return Err(InstallError::Manifest {
            name: name.clone(),
            reason: "empty version".to_string(),
        });
    }
    let bad = |reason: &str| InstallError::Manifest {
        name: name.clone(),
        reason: reason.to_string(),
    };
    let binary = match opt_str(wisp, "binary", project_dir)? {
        Some(value) => {
            if value.is_empty() || value.contains('/') || clean_relpath(&value).is_none() {
                return Err(bad("\"binary\" must name a single file"));
            }
            Some(value)
        }
        None => None,
    };
    // Cargo flow defaults `entry` to the built location; file flow
    // must declare it explicitly.
    let entry_raw = match opt_str(wisp, "entry", project_dir)? {
        Some(value) => value,
        None => match binary.as_ref() {
            Some(binary) => format!("bin/{binary}"),
            None => return Err(bad("metadata.wisp is missing \"entry\"")),
        },
    };
    let entry = clean_relpath(&entry_raw).ok_or_else(|| bad("bad \"entry\" path"))?;
    if let Some(binary) = binary.as_ref() {
        if entry != format!("bin/{binary}") {
            return Err(bad("\"entry\" must be \"bin/<binary>\""));
        }
    }
    let listed: Vec<String> = match wisp.get("files") {
        Some(TomlValue::Arr(items)) => items.clone(),
        Some(_) => return Err(bad("\"files\" must be an array of strings")),
        None => {
            // Defaults: the entry itself for file plugins (so the
            // manifest is complete), the manifest's own Cargo.toml for
            // cargo builds (entry is built, never listed).
            if binary.is_some() {
                vec!["Cargo.toml".to_string()]
            } else {
                vec![entry.clone()]
            }
        }
    };
    if listed.is_empty() || listed.len() > MAX_FILES {
        return Err(bad("\"files\" length out of 1..=1024"));
    }
    let mut files = Vec::with_capacity(listed.len());
    for raw in &listed {
        let clean = clean_relpath(raw).ok_or_else(|| bad("bad file path"))?;
        if files.iter().any(|file: &ManifestFile| file.path == clean) {
            return Err(bad("duplicate file path"));
        }
        let bytes = fs::read(project_dir.join(&clean))
            .map_err(|_| bad(&format!("cannot read listed file {clean:?}")))?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(InstallError::TooLarge {
                name: name.clone(),
                path: clean.clone(),
            });
        }
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        files.push(ManifestFile {
            path: clean,
            sha256: hex_bytes(&hasher.finalize()),
        });
    }
    if binary.is_none() && !files.iter().any(|file: &ManifestFile| file.path == entry) {
        return Err(bad("\"entry\" is not in \"files\""));
    }
    if binary.is_some() && files.iter().any(|file: &ManifestFile| file.path == entry) {
        return Err(bad("cargo entry must be built, not listed"));
    }
    // Static ABI metadata comes from `[package.metadata.wisp] abi`,
    // a JSON string in the manifest `abi` field's own shape (a TOML
    // literal string quotes it without escapes). It is validated by
    // the same parser every install uses, so a derived block is never
    // looser than a hand-written one. Without it, an
    // operator-maintained manifest's validated block is preserved
    // across a metadata-driven regeneration; the host still treats
    // the block as untrusted input and reparses it on every install.
    // A generated manifest never invents ABI metadata: with neither
    // source the block is absent and `enable` says so.
    let abi = match opt_str(wisp, "abi", project_dir)? {
        Some(spec) => Some(parse_abi_json(&name, &spec)?),
        None => fs::read(&manifest_path)
            .ok()
            .and_then(|bytes| parse_manifest_bytes(&bytes).ok())
            .and_then(|manifest| manifest.abi),
    };
    let manifest = Manifest {
        name: name.clone(),
        version,
        entry,
        files,
        build: None,
        cargo_binary: binary,
        abi,
    };
    let rendered = render_manifest(&manifest);
    let destination = project_dir.join(MANIFEST_NAME);
    // Atomic like every other store write: a crash, ENOSPC, or EIO
    // mid-write must leave the previous manifest (or its absence)
    // intact, never a truncated file that poisons later installs.
    atomic_write(&destination, rendered.as_bytes())
        .map_err(|error| InstallError::Io(format!("write {MANIFEST_NAME}: {error}")))?;
    Ok(destination)
}

/// What a packager needs: the validated manifest plus its source
/// directory. Hashes are manifest-stored (bridge-computed or
/// hand-maintained); the packager re-verifies them at bundle time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleSpec {
    pub name: String,
    pub version: String,
    pub entry: String,
    pub files: Vec<ManifestFile>,
    pub cargo_binary: Option<String>,
    /// Static ABI-v0 metadata, preserved for packagers and hosts.
    pub abi: Option<super::AbiDescriptor>,
    pub project_dir: PathBuf,
}

/// Ensures the manifest (deriving when the metadata section drives
/// it) and returns the validated spec for packaging.
pub fn read_bundle_spec(project_dir: &Path) -> Result<BundleSpec, InstallError> {
    let manifest_path = materialize_cargo_manifest(project_dir)?;
    let bytes = std::fs::read(&manifest_path)
        .map_err(|error| InstallError::Io(format!("read {}: {error}", manifest_path.display())))?;
    let manifest = parse_manifest_bytes(&bytes)?;
    Ok(BundleSpec {
        name: manifest.name,
        version: manifest.version,
        entry: manifest.entry,
        files: manifest.files,
        cargo_binary: manifest.cargo_binary,
        abi: manifest.abi,
        project_dir: project_dir.to_path_buf(),
    })
}

/// Streaming SHA-256 of a file (bundles can exceed memory caps).
pub fn sha256_hex(path: &Path) -> Result<String, InstallError> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| InstallError::Io(format!("hash {}: {error}", path.display())))?;
    let mut hasher = Sha256::new();
    let mut chunk = [0u8; 65536];
    loop {
        use std::io::Read;
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => hasher.update(&chunk[..read]),
            Err(error) => {
                return Err(InstallError::Io(format!(
                    "hash {}: {error}",
                    path.display()
                )));
            }
        }
    }
    Ok(hex_bytes(&hasher.finalize()))
}

fn unnamed_name(project_dir: &Path) -> String {
    project_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "<unknown>".to_string())
}

fn required_str(
    section: &BTreeMap<String, TomlValue>,
    key: &str,
    project_dir: &Path,
) -> Result<String, InstallError> {
    match section.get(key) {
        Some(TomlValue::Str(value)) if !value.trim().is_empty() => Ok(value.trim().to_string()),
        _ => Err(InstallError::Manifest {
            name: unnamed_name(project_dir),
            reason: format!("missing {key:?}"),
        }),
    }
}

fn opt_str(
    section: &BTreeMap<String, TomlValue>,
    key: &str,
    project_dir: &Path,
) -> Result<Option<String>, InstallError> {
    match section.get(key) {
        None => Ok(None),
        Some(TomlValue::Str(value)) => Ok(Some(value.trim().to_string())),
        Some(_) => Err(InstallError::Manifest {
            name: unnamed_name(project_dir),
            reason: format!("{key:?} must be a string"),
        }),
    }
}

/// Parses an `abi` JSON string from `[package.metadata.wisp]` with the
/// same validator the manifest path uses.
fn parse_abi_json(name: &str, spec: &str) -> Result<AbiDescriptor, InstallError> {
    let value = provider::parse_json(spec.as_bytes()).map_err(|error| InstallError::Manifest {
        name: name.to_string(),
        reason: format!("bad \"abi\" JSON: {error}"),
    })?;
    parse_abi_descriptor(name, &value)
}

/// Minimal TOML values: strings and string arrays only.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TomlValue {
    Str(String),
    Arr(Vec<String>),
}

/// Sections (`[dotted.name]`) to key/value maps. Strict subset:
/// string values, string arrays (multi-line allowed), `#` comments
/// outside strings, `[section]` headers. Anything else fails.
fn parse_toml_subset(text: &str) -> Result<BTreeMap<String, BTreeMap<String, TomlValue>>, String> {
    let mut sections: BTreeMap<String, BTreeMap<String, TomlValue>> = BTreeMap::new();
    let mut current = String::new();
    // Join multi-line arrays before parsing lines.
    let mut logical = Vec::new();
    let mut pending = String::new();
    let mut depth = 0usize;
    let mut in_string: Option<u8> = None;
    for raw_line in text.lines() {
        let mut line_body = String::new();
        let mut chars = raw_line.chars().peekable();
        while let Some(char) = chars.next() {
            if let Some(quote) = in_string {
                line_body.push(char);
                if char == '\\' && quote == b'"' {
                    if let Some(escaped) = chars.next() {
                        line_body.push(escaped);
                    }
                    continue;
                }
                if char as u8 == quote {
                    in_string = None;
                }
                continue;
            }
            match char {
                '#' => break,
                '"' | '\'' => {
                    in_string = Some(char as u8);
                    line_body.push(char);
                }
                '[' => {
                    depth += 1;
                    line_body.push(char);
                }
                ']' => {
                    depth = depth.saturating_sub(1);
                    line_body.push(char);
                }
                _ => line_body.push(char),
            }
        }
        if in_string.is_some() {
            return Err("unterminated string".to_string());
        }
        if !pending.is_empty() {
            pending.push('\n');
        }
        pending.push_str(&line_body);
        if depth == 0 {
            logical.push(std::mem::take(&mut pending));
        }
    }
    if !pending.trim().is_empty() || depth != 0 {
        return Err("unbalanced array".to_string());
    }
    for line in logical {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let header = header.trim();
            if header.is_empty()
                || !header
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
            {
                return Err(format!("bad section {line:?}"));
            }
            current = header.to_string();
            sections.entry(current.clone()).or_default();
            continue;
        }
        if current.is_empty() {
            return Err(format!("key outside any section: {line:?}"));
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!("expected `key = value`, got {line:?}"));
        };
        let key = key.trim();
        if key.is_empty()
            || !key.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            })
        {
            return Err(format!("bad key {key:?}"));
        }
        let table = sections.entry(current.clone()).or_default();
        if table.contains_key(key) {
            return Err(format!("duplicate key {key:?}"));
        }
        table.insert(key.to_string(), parse_value(value.trim())?);
    }
    Ok(sections)
}

fn parse_value(raw: &str) -> Result<TomlValue, String> {
    if let Some(string) = parse_basic_string(raw).or_else(|| parse_literal_string(raw)) {
        return string.map(TomlValue::Str);
    }
    // Bare scalars (`true`, `42`): kept as raw text. Only the keys
    // the bridge reads are interpreted; everything else just needs
    // to parse so real-world manifests are accepted.
    if !raw.is_empty()
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'+'))
    {
        return Ok(TomlValue::Str(raw.to_string()));
    }
    if raw.starts_with('[') && raw.ends_with(']') && raw.len() >= 2 {
        return parse_string_array(&raw[1..raw.len() - 1])
            .map(TomlValue::Arr)
            .ok_or_else(|| format!("bad array {raw:?}"));
    }
    Err(format!("unsupported value {raw:?}"))
}

fn parse_basic_string(raw: &str) -> Option<Result<String, String>> {
    let body = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(char) = chars.next() {
        if char != '\\' {
            if (char as u32) < 0x20 {
                return Some(Err("control character in string".to_string()));
            }
            out.push(char);
            continue;
        }
        let Some(escaped) = chars.next() else {
            return Some(Err("trailing escape".to_string()));
        };
        match escaped {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            _ => return Some(Err(format!("unsupported escape \\{escaped}"))),
        }
    }
    Some(Ok(out))
}

fn parse_literal_string(raw: &str) -> Option<Result<String, String>> {
    let body = raw.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(Ok(body.to_string()))
}

fn parse_string_array(raw: &str) -> Option<Vec<String>> {
    // Quote-aware split on commas (arrays were already joined across
    // lines by the section parser).
    let mut items = Vec::new();
    let mut current = String::new();
    let mut quote: Option<u8> = None;
    let mut chars = raw.chars();
    while let Some(char) = chars.next() {
        if let Some(open) = quote {
            current.push(char);
            if char == '\\' && open == b'"' {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
                continue;
            }
            if char as u8 == open {
                quote = None;
            }
            continue;
        }
        match char {
            '"' | '\'' => {
                quote = Some(char as u8);
                current.push(char);
            }
            ',' => {
                let item = current.trim();
                if !item.is_empty() {
                    items.push(item.to_string());
                }
                current.clear();
            }
            _ => current.push(char),
        }
    }
    if quote.is_some() {
        return None;
    }
    let tail = current.trim();
    if !tail.is_empty() {
        items.push(tail.to_string());
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let parsed = match parse_basic_string(&item).or_else(|| parse_literal_string(&item)) {
            Some(Ok(value)) => value,
            _ => return None,
        };
        out.push(parsed);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str, cargo_toml: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wisp-cargo-manifest-{}-{}",
            name,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let absolute = std::fs::canonicalize(dir.parent().expect("temp has a parent"))
            .expect("temp dir")
            .join(dir.file_name().expect("name"));
        std::fs::create_dir_all(&absolute).expect("project");
        std::fs::write(absolute.join("Cargo.toml"), cargo_toml).expect("manifest source");
        for (rel, body) in files {
            std::fs::write(absolute.join(rel), body).expect("resource");
        }
        absolute
    }

    const FILE_PROJECT: &str = "[package]\nname = \"demo-plug\"\nversion = \"0.2.0\"\n\n[package.metadata.wisp]\nentry = \"run.sh\"\nfiles = [\"run.sh\", \"README.md\"]\n";

    /// A `Cargo.toml` with no `[package.metadata.wisp]` is only
    /// hand-maintained when an `wisp-plugin.json` is already beside it.
    /// With nothing to derive from and nothing present, the call
    /// refuses rather than inventing a plugin identity — the doc used
    /// to say the missing section alone meant "used as-is".
    #[test]
    fn missing_metadata_section_is_only_used_as_is_when_a_manifest_exists() {
        const PLAIN: &str = "[package]\nname = \"plain\"\nversion = \"0.1.0\"\n";

        // No metadata section and no manifest: refused, nothing derived.
        let bare = project("no-meta", PLAIN, &[]);
        match materialize_cargo_manifest(&bare) {
            Err(InstallError::Manifest { reason, .. }) => {
                assert!(
                    reason.contains("no [package.metadata.wisp]"),
                    "names the missing section: {reason}"
                );
            }
            other => panic!("a missing section with no manifest must refuse: {other:?}"),
        }
        assert!(
            !bare.join(MANIFEST_NAME).exists(),
            "a refused derivation writes nothing"
        );

        // Same `Cargo.toml`, but an operator hand-wrote the manifest:
        // used as-is, and left byte-identical.
        let hand = project("no-meta-manifest", PLAIN, &[]);
        let manifest = hand.join(MANIFEST_NAME);
        let authored = "{\"schema\":0,\"name\":\"operator\"}";
        std::fs::write(&manifest, authored).expect("hand-written");
        assert_eq!(
            materialize_cargo_manifest(&hand).expect("used as-is"),
            manifest
        );
        assert_eq!(
            std::fs::read_to_string(&manifest).expect("readable"),
            authored,
            "a hand-written manifest is never overwritten"
        );
        let _ = std::fs::remove_dir_all(&bare);
        let _ = std::fs::remove_dir_all(&hand);
    }

    #[test]
    fn file_flow_hashes_listed_files() {
        let dir = project(
            "file",
            FILE_PROJECT,
            &[("run.sh", "#!/bin/sh\n"), ("README.md", "demo\n")],
        );
        let manifest_path = materialize_cargo_manifest(&dir).expect("materializes");
        assert_eq!(manifest_path, dir.join("wisp-plugin.json"));
        let text = std::fs::read_to_string(&manifest_path).expect("readable");
        assert!(text.contains("\"name\":\"demo-plug\""), "{text}");
        assert!(text.contains("\"version\":\"0.2.0\""), "{text}");
        assert!(text.contains("\"entry\":\"run.sh\""), "{text}");
        assert!(!text.contains("\"cargo\""), "{text}");
        // Idempotent: identical content regenerates quietly.
        materialize_cargo_manifest(&dir).expect("idempotent");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cargo_flow_emits_binary_section() {
        let toml = "[package]\nname = \"built-plug\"\nversion = \"1.0.0\"\n\n[package.metadata.wisp]\nentry = \"bin/built-plug\"\nbinary = \"built-plug\"\nfiles = [\"README.md\"]\n";
        let dir = project("cargo", toml, &[("README.md", "built\n")]);
        let manifest_path = materialize_cargo_manifest(&dir).expect("materializes");
        let text = std::fs::read_to_string(&manifest_path).expect("readable");
        assert!(
            text.contains("\"cargo\":{\"binary\":\"built-plug\"}"),
            "{text}"
        );
        assert!(text.contains("\"entry\":\"bin/built-plug\""), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_derivation_regenerates_hand_edits_win() {
        let dir = project(
            "stale",
            FILE_PROJECT,
            &[("run.sh", "x"), ("README.md", "y")],
        );
        materialize_cargo_manifest(&dir).expect("first");
        // Cargo.toml newer (version bump) → regenerate.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let bumped = FILE_PROJECT.replace("0.2.0", "0.3.0");
        std::fs::write(dir.join("Cargo.toml"), bumped).expect("bump");
        materialize_cargo_manifest(&dir).expect("regenerates");
        let text = std::fs::read_to_string(dir.join("wisp-plugin.json")).expect("readable");
        assert!(text.contains("\"version\":\"0.3.0\""), "{text}");
        // Hand-newer manifest → kept as-is, never overwritten.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(dir.join("wisp-plugin.json"), "{\"hand\":true}").expect("hand edit");
        let kept = materialize_cargo_manifest(&dir).expect("kept");
        assert_eq!(kept, dir.join("wisp-plugin.json"));
        let text = std::fs::read_to_string(&kept).expect("readable");
        assert_eq!(text, "{\"hand\":true}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `[package.metadata.wisp] abi` is a JSON string in the manifest
    /// `abi` field's shape: the deriver validates it with the same
    /// parser every install uses, so a source tree yields an
    /// enableable plugin with no sidecar JSON to hand-write.
    #[test]
    fn metadata_abi_string_derives_an_enableable_manifest() {
        const ABI: &str = "{\"protocol\":\"v0\",\"contributions\":[{\"kind\":\"tool\",\"name\":\"demo-tool\"}],\"tools\":[{\"name\":\"demo-tool\",\"description\":\"demo\",\"params\":{\"required\":[],\"optional\":[]}}],\"args\":[]}";
        let toml = format!(
            "[package]\nname = \"abi-plug\"\nversion = \"0.1.0\"\n\n[package.metadata.wisp]\nentry = \"run.sh\"\nfiles = [\"run.sh\"]\nabi = '{ABI}'\n"
        );
        let dir = project("abi-meta", &toml, &[("run.sh", "#!/bin/sh\n")]);
        let manifest_path = materialize_cargo_manifest(&dir).expect("materializes");
        let bytes = std::fs::read(&manifest_path).expect("readable");
        let manifest = parse_manifest_bytes(&bytes).expect("the derived manifest validates");
        let abi = manifest.abi.expect("the derived manifest carries abi");
        assert_eq!(abi.protocol, "v0");
        assert_eq!(abi.tools.len(), 1, "the declared tool survives");
        assert_eq!(abi.tools[0].name, "demo-tool");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A metadata `abi` that is not JSON — or not a valid descriptor —
    /// fails the derivation loudly, and the unquoted inline-table form
    /// stays outside the strict TOML subset.
    #[test]
    fn bad_metadata_abi_fails_loudly() {
        for (case, abi_line, expected) in [
            (
                "not-json",
                "abi = '{\"protocol\": broken'",
                "bad \"abi\" JSON",
            ),
            (
                "bad-protocol",
                "abi = '{\"protocol\":\"v9\",\"contributions\":[],\"tools\":[],\"args\":[]}'",
                "unsupported ABI protocol",
            ),
            (
                "inline-table",
                "abi = { protocol = \"v0\" }",
                "unsupported value",
            ),
        ] {
            let toml = format!(
                "[package]\nname = \"bad-abi\"\nversion = \"0.1.0\"\n\n[package.metadata.wisp]\nentry = \"run.sh\"\nfiles = [\"run.sh\"]\n{abi_line}\n"
            );
            let dir = project(&format!("bad-abi-{case}"), &toml, &[("run.sh", "x")]);
            match materialize_cargo_manifest(&dir) {
                Err(InstallError::Manifest { reason, .. }) => {
                    assert!(
                        reason.contains(expected),
                        "{case} names the problem: {reason}"
                    );
                }
                other => panic!("{case} must refuse: {other:?}"),
            }
            assert!(!dir.join(MANIFEST_NAME).exists(), "{case} writes nothing");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// An explicit metadata `abi` wins over a preserved manifest
    /// block: the metadata section drives regeneration, so what it
    /// declares is current intent, not carried-over state. Derives
    /// directly — the point is regeneration precedence, and freshness
    /// has its own test above.
    #[test]
    fn metadata_abi_wins_over_a_preserved_manifest_block() {
        const A: &str = "{\"protocol\":\"v0\",\"contributions\":[{\"kind\":\"tool\",\"name\":\"tool-a\"}],\"tools\":[{\"name\":\"tool-a\",\"description\":\"a\",\"params\":{\"required\":[],\"optional\":[]}}],\"args\":[]}";
        const B: &str = "{\"protocol\":\"v0\",\"contributions\":[{\"kind\":\"tool\",\"name\":\"tool-b\"}],\"tools\":[{\"name\":\"tool-b\",\"description\":\"b\",\"params\":{\"required\":[],\"optional\":[]}}],\"args\":[]}";
        let toml_b = format!(
            "[package]\nname = \"abi-prec\"\nversion = \"0.1.0\"\n\n[package.metadata.wisp]\nentry = \"run.sh\"\nfiles = [\"run.sh\"]\nabi = '{B}'\n"
        );
        let dir = project("abi-prec", &toml_b, &[("run.sh", "x")]);
        materialize_cargo_manifest(&dir).expect("first derivation carries B");
        let toml_a = format!(
            "[package]\nname = \"abi-prec\"\nversion = \"0.1.0\"\n\n[package.metadata.wisp]\nentry = \"run.sh\"\nfiles = [\"run.sh\"]\nabi = '{A}'\n"
        );
        std::fs::write(dir.join("Cargo.toml"), toml_a).expect("metadata now declares A");
        derive_cargo_manifest(&dir).expect("regenerates");
        let bytes = std::fs::read(dir.join(MANIFEST_NAME)).expect("readable");
        let manifest = parse_manifest_bytes(&bytes).expect("validates");
        let abi = manifest.abi.expect("abi present");
        let tools: Vec<&str> = abi.tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(
            tools,
            vec!["tool-a"],
            "the declared block wins over the carried-over one"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Without a metadata `abi`, a validated manifest block is
    /// preserved across regeneration: package and approval commits
    /// stay lossless.
    #[test]
    fn regeneration_without_metadata_abi_preserves_a_validated_block() {
        const B: &str = "{\"protocol\":\"v0\",\"contributions\":[{\"kind\":\"tool\",\"name\":\"tool-b\"}],\"tools\":[{\"name\":\"tool-b\",\"description\":\"b\",\"params\":{\"required\":[],\"optional\":[]}}],\"args\":[]}";
        let toml_b = format!(
            "[package]\nname = \"abi-keep\"\nversion = \"0.1.0\"\n\n[package.metadata.wisp]\nentry = \"run.sh\"\nfiles = [\"run.sh\"]\nabi = '{B}'\n"
        );
        let dir = project("abi-keep", &toml_b, &[("run.sh", "x"), ("README.md", "y")]);
        materialize_cargo_manifest(&dir).expect("first derivation carries B");
        std::fs::write(dir.join("Cargo.toml"), FILE_PROJECT).expect("metadata drops abi");
        derive_cargo_manifest(&dir).expect("regenerates");
        let bytes = std::fs::read(dir.join(MANIFEST_NAME)).expect("readable");
        let manifest = parse_manifest_bytes(&bytes).expect("validates");
        let abi = manifest.abi.expect("abi present");
        let tools: Vec<&str> = abi.tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(
            tools,
            vec!["tool-b"],
            "the validated block survives regeneration"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_inputs_fail_loudly() {
        // No metadata section.
        let bare = project(
            "bare",
            "[package]\nname = \"x\"\nversion = \"1.0.0\"\n",
            &[],
        );
        assert!(materialize_cargo_manifest(&bare).is_err());
        // Absolute entry.
        let abs = project(
            "abs",
            "[package]\nname = \"x\"\nversion = \"1.0.0\"\n\n[package.metadata.wisp]\nentry = \"/bin/x\"\n",
            &[],
        );
        assert!(materialize_cargo_manifest(&abs).is_err());
        // Entry not listed (file flow).
        let unlisted = project(
            "unlisted",
            "[package]\nname = \"x\"\nversion = \"1.0.0\"\n\n[package.metadata.wisp]\nentry = \"run.sh\"\nfiles = [\"other.sh\"]\n",
            &[("other.sh", "x")],
        );
        assert!(materialize_cargo_manifest(&unlisted).is_err());
        // Binary with a slash.
        let slash = project(
            "slash",
            "[package]\nname = \"x\"\nversion = \"1.0.0\"\n\n[package.metadata.wisp]\nentry = \"bin/x\"\nbinary = \"a/b\"\n",
            &[],
        );
        assert!(materialize_cargo_manifest(&slash).is_err());
        // Relative project dir.
        assert!(materialize_cargo_manifest(Path::new("relative")).is_err());
        for dir in [&bare, &abs, &unlisted, &slash] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn name_version_defaults_come_from_package() {
        let toml = "[package]\nname = \"pkg-name\"\nversion = \"3.1.4\"\n\n[package.metadata.wisp]\nentry = \"run.sh\"\n";
        let dir = project("defaults", toml, &[("run.sh", "x")]);
        let manifest_path = materialize_cargo_manifest(&dir).expect("materializes");
        let text = std::fs::read_to_string(&manifest_path).expect("readable");
        assert!(text.contains("\"name\":\"pkg-name\""), "{text}");
        assert!(text.contains("\"version\":\"3.1.4\""), "{text}");
        // `files` defaulted to the entry.
        assert!(text.contains("\"path\":\"run.sh\""), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
    /// Regeneration replaces atomically by rename: the inode changes.
    /// An in-place `fs::write` truncation would keep the inode — and a
    /// crash mid-truncation would leave a half-written manifest that
    /// poisons every later install in the project.
    #[test]
    #[cfg(unix)]
    fn regeneration_replaces_atomically_by_rename() {
        use std::os::unix::fs::MetadataExt;
        let dir = project(
            "atomic",
            FILE_PROJECT,
            &[("run.sh", "x"), ("README.md", "y")],
        );
        materialize_cargo_manifest(&dir).expect("first");
        let manifest = dir.join("wisp-plugin.json");
        let before = std::fs::metadata(&manifest).expect("meta").ino();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let bumped = FILE_PROJECT.replace("0.2.0", "0.3.0");
        std::fs::write(dir.join("Cargo.toml"), bumped).expect("bump");
        materialize_cargo_manifest(&dir).expect("regenerates");
        let after = std::fs::metadata(&manifest).expect("meta").ino();
        assert_ne!(
            before, after,
            "rename swaps the inode; truncation would keep it"
        );
        let scratch: Vec<_> = std::fs::read_dir(&dir)
            .expect("readdir")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp."))
            .collect();
        assert!(
            scratch.is_empty(),
            "no atomic scratch survives the swap: {scratch:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
