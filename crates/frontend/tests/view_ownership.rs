//! The view model has one home, and this is what holds it there.
//!
//! The shared view model lives in `frontend::view`. It used to live in
//! `eve-web::view`, which made `tui` and `cli` depend on a crate
//! named `eve-web` for a model that has no transport, no socket and no
//! markup in it — a terminal binary whose dependency graph claimed to
//! reach the web.
//!
//! A comment would not hold that. Re-pointing every import once does not
//! either: the next crate to need a role tag will reach for the path it
//! can see, and the dependency comes back without anyone deciding to add
//! it. So this walks the tree and fails on the first `eve_web::view`
//! outside the crate that owns the name.
//!
//! It also fails on a *terminal* crate depending on `eve-web` at all,
//! which is the same mistake one layer out: a terminal surface has no
//! business reaching a web workbench for anything.
//!
//! `eve-web` itself was retired on 2026-Q? per
//! `docs/design/web-retirement.md`: the walker also fails if the crate
//! still ships in the workspace, because "view moves to frontend"
//! and "the workbench stays around to host the check" are two contracts
//! that no longer co-exist after step 7 of the retirement plan.

use std::path::{Path, PathBuf};

/// The workspace root, from this crate's manifest: `crates/frontend`.
fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/frontend is two levels under the workspace root")
        .to_path_buf()
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

/// Crates that draw in a terminal, and so must not reach the web.
/// (`tui` held this slot until the TUI cut retired it; the line
/// loop in `cli` is the terminal surface now.)
const TERMINAL_CRATES: [&str; 1] = ["cli"];

#[test]
fn no_crate_outside_the_web_imports_eve_web_view() {
    let root = workspace();
    let mut sources = Vec::new();
    rust_sources(&root.join("crates"), &mut sources);
    assert!(
        sources.len() > 40,
        "the walk found the workspace's sources, so an empty result means it \
         looked in the wrong place: {} files",
        sources.len()
    );

    let mut offenders = Vec::new();
    for path in &sources {
        // The walker lives in frontend and the contract says the view
        // model lives here. Skipping this file's own source keeps the
        // fixture from tripping over its own assertions and naming.
        // `eve-web` was the one historical host of `eve_web::view`; after
        // the workbench retirement (`docs/design/web-retirement.md` step
        // 7) the crate no longer exists and the skip is a no-op.
        if path.starts_with(root.join("crates").join("eve-web"))
            || path
                == &root
                    .join("crates")
                    .join("frontend")
                    .join("tests")
                    .join("view_ownership.rs")
        {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap_or_default();
        for (number, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            if line.contains("eve_web::view") {
                offenders.push(format!(
                    "{}:{}: {line}",
                    path.strip_prefix(&root).unwrap_or(path).display(),
                    number + 1
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "the view model lives in `frontend::view`; nothing may reach it \
         through `eve_web::view` again:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn no_terminal_crate_depends_on_the_web_workbench() {
    let root = workspace();
    let mut offenders = Vec::new();
    for crate_name in TERMINAL_CRATES {
        let manifest = root.join("crates").join(crate_name).join("Cargo.toml");
        assert!(
            manifest.is_file(),
            "{crate_name}/Cargo.toml ships, so the dependency check below means something"
        );
        let text = std::fs::read_to_string(&manifest).unwrap_or_default();
        if text.lines().any(|line| line.contains("eve-web")) {
            offenders.push(format!(
                "{crate_name}/Cargo.toml depends on eve-web: {}",
                text.lines()
                    .find(|line| line.contains("eve-web"))
                    .unwrap_or("")
            ));
        }
    }
    assert!(
        offenders.is_empty(),
        "a terminal surface reaches the view model through frontend, not \
         through the web workbench:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn the_workbench_crate_no_longer_ships() {
    // After step 7 of `docs/design/web-retirement.md` the `eve-web`
    // workspace member is removed. The negative checks above pass on an
    // empty tree; this one is the positive proof the workbench actually
    // went away, not just stopped being depended on.
    let root = workspace();
    let manifest = root.join("crates").join("eve-web").join("Cargo.toml");
    assert!(
        !manifest.exists(),
        "eve-web/Cargo.toml no longer ships: the workbench is retired"
    );
    let workspace_toml = root.join("Cargo.toml");
    let text = std::fs::read_to_string(&workspace_toml).unwrap_or_default();
    assert!(
        !text.lines().any(|line| line.contains("\"crates/eve-web\"")),
        "the workspace `members = [ … ]` no longer lists crates/eve-web"
    );
}

#[test]
fn the_view_model_is_reachable_where_it_should_be() {
    // The negative checks above would all pass if the move had simply
    // deleted the model, so this says where it went.
    let view = root_of_frontend().join("src").join("view.rs");
    assert!(
        view.is_file(),
        "frontend/src/view.rs holds the shared view model"
    );
}

fn root_of_frontend() -> PathBuf {
    workspace().join("crates").join("frontend")
}
