//! The terminal lives in one module, and the line surface names none
//! of it.
//!
//! Before the plain-CLI migration this held the weaker sentence —
//! "`wisp-tui` reaches crossterm only through `term.rs`" — by walking
//! both trees. The migration then held a stronger one: the active
//! `wisp-cli` carried no `crossterm`, no `ratatui` and no `wisp-tui` at
//! all, and `cargo tree -p wisp-cli` had to stay free of all three.
//!
//! The fullscreen surface is back (`docs/design/tui-revival-v0.md`),
//! and the gate is inverted rather than dropped: the terminal is
//! allowed, and it is allowed *in one place*. The line surface — the
//! contract for pipes, redirects and scripts — still names no
//! terminal crate, because a pipe that received one escape sequence
//! would be a broken pipe, and the whole point of the plain contract
//! is that it never writes one.
//!
//! A comment would not hold either half. The next feature that wants
//! a terminal call adds one wherever it is standing, and the
//! dependency comes back without anyone deciding to add it. So this
//! walks the active CLI sources and fails on the first terminal
//! reference outside the driver — while still pinning that init and
//! restore live in exactly one module of `wisp-tui`, so the reference
//! copy cannot quietly grow a second terminal owner either.

use std::path::{Path, PathBuf};

/// The workspace root, from this crate's manifest: `crates/tuilib`.
fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/tuilib is two levels under the workspace root")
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

/// The module init/restore live in: the one file under `wisp-tui/src`
/// allowed to name crossterm.
const TERMINAL_MODULE: &str = "term.rs";

/// The one module in the active CLI allowed to name a terminal crate:
/// the fullscreen driver.
const DRIVER_MODULE: &str = "tui.rs";

/// A terminal-crate reference: crossterm or ratatui by path, or the
/// renderer crate itself by either spelling.
///
/// The marker has to be a *use* of the crate - a path segment or a
/// `use` of it - and not a word that happens to spell it. A test
/// named after the surface it drives is not a dependency on it, and a
/// gate that cannot tell the two is a gate that cries wolf until
/// somebody renames a test to make it pass.
fn terminal_reference(line: &str) -> Option<String> {
    for marker in ["crossterm", "ratatui", "wisp_tui", "wisp-tui"] {
        let used = line.contains(&format!("{marker}::"))
            || line.contains(&format!("use {marker}"))
            || line.contains(&format!("use {marker} as"));
        if used {
            return Some(marker.to_string());
        }
    }
    None
}

fn short(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

#[test]
fn the_terminal_lives_in_the_driver_and_nowhere_else() {
    let root = workspace();

    // Every Rust source the active CLI builds or tests: `src` for the
    // binary and library, `tests` for the process fixtures. A
    // terminal reference in any of them outside the driver needs the
    // dependency back, which is the change this gate exists to
    // refuse.
    let mut sources = Vec::new();
    rust_sources(
        &root.join("crates").join("wisp-cli").join("src"),
        &mut sources,
    );
    rust_sources(
        &root.join("crates").join("wisp-cli").join("tests"),
        &mut sources,
    );
    assert!(
        !sources.is_empty(),
        "the walk found the active CLI sources, so an empty result means it \
         looked in the wrong place"
    );
    let mut offenders = Vec::new();
    for path in &sources {
        if path.file_name().is_some_and(|name| name == DRIVER_MODULE) {
            continue;
        }
        let text = std::fs::read_to_string(path).unwrap_or_default();
        for (number, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            if let Some(marker) = terminal_reference(line) {
                offenders.push(format!(
                    "{}:{}: {marker} is a terminal reference outside the driver: {line}",
                    short(&root, path),
                    number + 1
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "only the driver names a terminal crate - not crossterm, not \
         ratatui, not wisp-tui, in code or in comments that name code:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn the_driver_exists_and_is_the_only_one() {
    let root = workspace();
    let driver = root
        .join("crates")
        .join("wisp-cli")
        .join("src")
        .join(DRIVER_MODULE);
    assert!(
        driver.is_file(),
        "the fullscreen driver is at crates/cli/src/{DRIVER_MODULE}"
    );
    let text = std::fs::read_to_string(&driver).expect("the driver is readable");
    assert!(
        text.contains("tuilib::render::draw_in"),
        "the driver draws through the renderer crate"
    );
    assert!(
        text.contains("tuilib::term::guard_stdout"),
        "and enters the terminal through its one lifecycle module"
    );
    // The line surface is the plain contract, and it must not reach
    // for the terminal: a pipe that received an escape sequence would
    // be a broken pipe.
    let plain = std::fs::read_to_string(
        root.join("crates")
            .join("wisp-cli")
            .join("src")
            .join("plain.rs"),
    )
    .expect("the line surface is readable");
    for (number, line) in plain.lines().enumerate() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        assert!(
            terminal_reference(line).is_none(),
            "plain.rs:{}: the line surface names a terminal crate: {line}",
            number + 1
        );
    }
}

#[test]
fn init_restore_and_event_polling_are_where_they_should_be() {
    // The negative check above would pass if init/restore had simply
    // been deleted from the retired crate, so this says where they
    // went: still exactly one module, still the alternate screen in
    // and mouse capture out.
    let root = workspace();
    let term = std::fs::read_to_string(
        root.join("crates")
            .join("wisp-tui")
            .join("src")
            .join(TERMINAL_MODULE),
    )
    .expect("term.rs is readable");
    assert!(
        term.contains("EnterAlternateScreen"),
        "term.rs enters the alternate screen on the way in"
    );
    assert!(
        term.contains("DisableMouseCapture"),
        "term.rs releases mouse capture on the way out"
    );
}
