//! License declaration gate (EVE-81): the root LICENSE file is the
//! license of record, the workspace manifest states its SPDX
//! identifier, and every member crate inherits it. A crate without
//! a license declaration — or with a contradicting one — fails.

use std::path::{Path, PathBuf};

/// The `[package] license` value of one manifest.
fn package_value(manifest: &Path, key: &str) -> Option<String> {
    let text = std::fs::read_to_string(manifest).expect("member manifest readable");
    section_value(&text, "[package]", key)
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn section_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line == section;
            continue;
        }
        if in_section && line.starts_with(key) {
            let rest = line[key.len()..].trim_start();
            if let Some(value) = rest.strip_prefix('=') {
                return Some(value.trim().to_string());
            }
            if rest.starts_with(".workspace") {
                if let Some(value) = rest[".workspace".len()..].trim_start().strip_prefix('=') {
                    return Some(format!("workspace = {}", value.trim()));
                }
            }
        }
    }
    None
}

/// A path list from the `[workspace]` table (`members` or `exclude`),
/// read from the root manifest. The gate used to walk `crates/*` off the
/// filesystem, so a crate added anywhere else — a new `members` path, a
/// nested workspace — was never license-checked while the gate still
/// reported coverage.
fn workspace_paths(text: &str, key: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let mut collecting = false;
    let mut pending = String::new();
    let flush = |pending: &str, paths: &mut Vec<String>| {
        let body = pending.split_once('[').map(|(_, rest)| rest).unwrap_or("");
        let body = body.split(']').next().unwrap_or("");
        for entry in body.split(',') {
            let entry = entry.trim().trim_matches('"');
            if !entry.is_empty() {
                paths.push(entry.to_string());
            }
        }
    };
    for line in text.lines() {
        let line = line.trim();
        if collecting {
            pending.push_str(line);
            if line.contains(']') {
                flush(&pending, &mut paths);
                collecting = false;
                pending.clear();
            }
            continue;
        }
        if line.starts_with('[') {
            // A new table or key ends the list being collected.
            continue;
        }
        if line.starts_with(key) {
            pending.clear();
            pending.push_str(line);
            if line.contains(']') {
                flush(&pending, &mut paths);
            } else {
                collecting = true;
            }
        }
    }
    paths
}

#[test]
fn every_crate_declares_the_workspace_license() {
    let root = workspace_root();
    assert!(
        root.join("LICENSE").is_file(),
        "root LICENSE file is the license of record"
    );
    let root_manifest =
        std::fs::read_to_string(root.join("Cargo.toml")).expect("root manifest readable");
    let license = section_value(&root_manifest, "[workspace.package]", "license")
        .expect("workspace license declared");
    assert_eq!(license, "\"MIT\"", "workspace license is MIT");
    // Members and excluded nested workspaces are both in this repository
    // and both ship; coverage is the union, cross-checked against disk.
    let mut declared: Vec<String> = workspace_paths(&root_manifest, "members");
    declared.extend(workspace_paths(&root_manifest, "exclude"));
    declared.sort();
    declared.dedup();
    let mut checked = 0;
    let mut entries: Vec<PathBuf> = declared
        .iter()
        .map(|member| root.join(member).join("Cargo.toml"))
        .collect();
    entries.sort();
    for manifest in entries {
        assert!(
            manifest.is_file(),
            "workspace member {} has no manifest",
            manifest.display()
        );
        let text = std::fs::read_to_string(&manifest).expect("member manifest readable");
        if text.lines().any(|line| line.trim() == "[workspace]") {
            // Nested workspaces (wasm guest fixture) declare their own
            // license; it must agree with the root.
            let nested = section_value(&text, "[workspace.package]", "license")
                .expect("nested workspace license declared");
            assert_eq!(
                nested,
                "\"MIT\"",
                "{} disagrees with the root license",
                manifest.display()
            );
        }
        let declared = package_value(&manifest, "license").unwrap_or_else(|| {
            panic!("{} declares no license", manifest.display());
        });
        assert!(
            declared == "workspace = true" || declared == "\"MIT\"",
            "{} declares {declared}, not the workspace license",
            manifest.display()
        );
        checked += 1;
    }
    // Coverage must be cross-checked, or deriving it from the manifest
    // would be vacuous: a crate directory that was never declared would
    // simply be invisible to the gate.
    let mut on_disk: Vec<String> = std::fs::read_dir(root.join("crates"))
        .expect("crates dir readable")
        .map(|entry| entry.expect("crate entry").path())
        .filter(|path| path.join("Cargo.toml").is_file())
        .map(|path| {
            path.file_name()
                .map(|name| format!("crates/{}", name.to_string_lossy()))
                .expect("crate dir name")
        })
        .collect();
    on_disk.sort();
    assert_eq!(
        declared, on_disk,
        "every crate on disk is declared in the manifest and every declared path is a crate on disk"
    );
    assert_eq!(
        checked,
        declared.len(),
        "the gate must check every declared member, saw {checked} of {}",
        declared.len()
    );
}

/// The LICENSE file is the license of record, so its identity is part
/// of the contract, not just its existence: the gate used to assert
/// only that the file was there, so replacing the full text with any
/// other license kept it green.
///
/// MIT is three clauses and a disclaimer, so the identity check is the
/// grant, the disclaimer and the copyright line — the parts a stub
/// would not carry — rather than a line count.
#[test]
fn the_license_file_is_the_mit_text() {
    let root = workspace_root();
    let text = std::fs::read_to_string(root.join("LICENSE")).expect("LICENSE readable");
    let head: String = text.lines().take(3).collect::<Vec<_>>().join("\n");
    assert!(head.contains("MIT License"), "LICENSE names MIT: {head}");
    assert!(
        text.contains("without restriction, including without limitation the rights"),
        "LICENSE carries the grant, not a stub"
    );
    assert!(
        text.contains("THE SOFTWARE IS PROVIDED \"AS IS\""),
        "LICENSE carries the warranty disclaimer"
    );
    assert!(
        text.contains("Copyright (c) 2026 ilrien"),
        "LICENSE names the holder"
    );
    assert!(
        text.lines().count() >= 15,
        "LICENSE carries the whole MIT body: {} lines",
        text.lines().count()
    );
}
