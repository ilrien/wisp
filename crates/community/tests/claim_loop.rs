//! The surface contract gate.
//!
//! The fullscreen terminal surface was retired on 2026-10-29 and
//! returned on 2026-11-12 under `docs/design/tui-return-v0.md`. This
//! gate protects the observable contract on both sides of that
//! change: the archive stays as historical reference with its
//! pre-cut provenance, the renderer is present again as a workspace
//! member behind a feature, the shipped docs describe the surfaces
//! that actually exist, the line loop's byte contract is untouched,
//! and the frozen frontend-v2 `Tui` tag stays byte-for-byte unchanged
//! for the compatibility fixtures that read it.
//!
//! Each assertion names a claim that would be false if the code and
//! the documentation drifted apart, because a gate that only checked
//! that files exist would pass on a tree where the two disagree.

use std::path::{Path, PathBuf};

const PRE_CUT_REVISION: &str = "1187bbc5f849c1fba3cd7da59be5a51b060d53dc";

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("community is two levels under the workspace root")
        .to_path_buf()
}

fn read(path: &str) -> String {
    let path = workspace().join(path);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} is readable: {error}", path.display()))
}

/// The earlier source stays where it was, with the revision it was
/// cut at.
///
/// A restore that deleted the archive would take the history with it,
/// and the history is what says which tree the surface came back
/// from. The provenance anchor does not move.
#[test]
fn the_earlier_renderer_and_its_provenance_remain_archived() {
    let root = workspace();
    let provenance = read("archive/tui/retirement-20261029/PROVENANCE.md");
    assert!(
        provenance.contains(PRE_CUT_REVISION),
        "the archive names the exact pre-cut source revision"
    );
    assert!(
        provenance.contains("No tag was created"),
        "preserving history does not create a release tag"
    );
    for path in [
        "archive/tui/retirement-20261029/crates/tuilib/src/lib.rs",
        "archive/tui/retirement-20261029/crates/cli/src/tui.rs",
        "archive/tui/retirement-20261029/crates/tuilib/tests/golden/empty.snap",
        "archive/tui/retirement-20261029/docs/design/tui-chat-v0.md",
        "archive/tui/retirement-20261029/docs/design/terminal-platform-boundary.md",
        "archive/tui/retirement-20261029/scripts/tui_parity_capture.sh",
    ] {
        assert!(
            root.join(path).is_file(),
            "historical artifact remains: {path}"
        );
    }
}

/// The renderer is an active workspace member again, behind a
/// feature.
///
/// The three facts that make the restore real are checked together:
/// the workspace builds the crate, the CLI depends on it behind the
/// default-on `tui` feature, and the lockfile carries the terminal
/// crates that dependency pulls in. A manifest that named `tui`
/// without the lock carrying it would fail the offline build, and a
/// lock that carried it without the manifest would be a stale
/// artefact.
#[test]
fn the_renderer_is_an_active_workspace_member_behind_the_tui_feature() {
    let root_manifest = read("Cargo.toml");
    let cli_manifest = read("crates/cli/Cargo.toml");
    let lock = read("Cargo.lock");

    assert!(
        root_manifest.contains("crates/tuilib"),
        "the workspace builds the renderer again"
    );
    assert!(
        cli_manifest.contains("tui")
            && cli_manifest.contains("ratatui")
            && cli_manifest.contains("crossterm"),
        "the CLI depends on the renderer and the terminal crates"
    );
    assert!(
        cli_manifest.contains("tui = [\"dep:tuilib\", \"dep:ratatui\", \"dep:crossterm\"]"),
        "the tui feature owns the renderer and terminal dependencies: {cli_manifest}"
    );
    assert!(
        cli_manifest.contains("default = [\"tui\"]"),
        "the feature is default-on: the human surface is what an operator opens"
    );
    for package in ["tuilib", "ratatui", "crossterm"] {
        let package_header = format!("name = {package:?}");
        assert!(
            lock.lines().any(|line| line == package_header),
            "the active lockfile carries {package}"
        );
    }
    // The seam is only real if the terminal deps are optional: a
    // `--no-default-features` build must drop them from the graph. A
    // mandatory dep here would silently pull a terminal crate into the
    // line binary, which is the regression this pins.
    for dep in ["tuilib", "ratatui", "crossterm"] {
        let line = cli_manifest
            .lines()
            .find(|line| line.trim_start().starts_with(&format!("{dep} = ")))
            .unwrap_or_else(|| panic!("the CLI manifest names {dep}"));
        assert!(
            line.contains("optional = true"),
            "{dep} must be optional so the feature-off line binary has no terminal crate: {line}"
        );
    }
    // The renderer is pixels-only: it inherits the workspace lints and
    // reaches no Wisp crate that owns journal, loop or provider state.
    let tui_manifest = read("crates/tuilib/Cargo.toml");
    assert!(
        tui_manifest.contains("[lints]\nworkspace = true"),
        "tui inherits the workspace lints"
    );
    for forbidden in ["corelib", "looplib", "provider"] {
        assert!(
            !tui_manifest.contains(&format!("{forbidden} =")),
            "the renderer is pixels-only and must not depend on {forbidden}"
        );
    }
}

/// The shipped docs describe the surfaces that exist.
///
/// The front page, the line contract, the development guidance and
/// the release report describe the fullscreen entry and line loop.
/// The front page teaches bare `wisp` for fullscreen.
#[test]
fn the_shipped_docs_describe_the_returned_surface_and_the_line_loop() {
    let readme = read("README.md");
    let plain = read("docs/design/plain-cli-v0.md");
    let development = read("docs/development.md");
    let alpha_readiness = read("docs/release/alpha-readiness.md");
    let design = read("docs/design/tui-return-v0.md");
    let roadmap = read("docs/roadmap.md");
    let ui_contrib = read("docs/design/ui-contrib-v0.md");
    let architecture = read("docs/design/wisp-architecture.md");
    let pi_gap = read("docs/reviews/pi-gap-tasklist.md");

    let readme_prose = readme.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        readme_prose.contains("A bare `wisp` on a terminal (stdin and stdout both tty) starts the local browser companion")
            && readme_prose.contains("`wisp chat`, a pipe, a redirect, and a script run the line-oriented prompt loop")
            ,
        "the front page teaches bare wisp for fullscreen and wisp chat for the line loop: {readme}"
    );
    assert!(
        !readme.contains("fullscreen TUI is retired"),
        "the front page no longer claims the surface is retired"
    );
    let plain_prose = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        plain.contains("tui-return-v0.md")
            && plain.contains("`wisp chat [session-root]`")
            && plain.contains("emit no terminal styling")
            && plain_prose.contains("bare `wisp` on a terminal starts the local browser companion"),
        "the line contract binds the pipe/script path and names the terminal boundary: {plain}"
    );
    // The line editor's boundary is stdin and stderr (the code gates the
    // editor on stderr), not stdout — the fullscreen rule is the one that
    // needs stdout. A prose flip here is invisible to the count gates, so
    // pin the editor sentence itself.
    assert!(
        plain.contains("stdin and stderr are terminals"),
        "the line editor's boundary is stdin and stderr, not stdout: {plain}"
    );
    assert!(
        development.contains("crates/tui` is a workspace member again")
            && development.contains("--no-default-features"),
        "development guidance describes the restored crate and the feature that hides it"
    );
    assert!(
        alpha_readiness.contains("Superseded on 2026-11-12")
            && alpha_readiness.contains("tui-return-v0.md"),
        "the release report labels its fullscreen description historical and states the current surface"
    );
    assert!(
        design.contains("## The seam")
            && design.contains("crates/cli/src/tui.rs` is the only module in the CLI that names")
            && design.contains("both** stdin and stdout"),
        "the contract names the one terminal module and the real frame boundary"
    );
    assert!(
        roadmap.contains("returned")
            && roadmap.contains("tui-return-v0.md")
            && ui_contrib.contains("fullscreen terminal surface")
            && architecture.contains("crates/tui")
            && pi_gap.contains("fullscreen surface returned"),
        "the roadmap, contribution contract, architecture, and gap review all describe the returned surface"
    );
}

/// The line loop's byte contract is untouched, and the fullscreen
/// surface is an argv surface rather than a slash command.
///
/// The two claims are one boundary: the same registry holds both
/// openers, so the line loop's bytes staying clean is what lets them
/// share it. The fixtures that pin them live in the CLI's own suite;
/// this gate checks that the negative controls survived the flip — a
/// retired-command test that was simply deleted proves nothing.
#[test]
fn the_cli_suite_pins_both_openers_and_the_line_loops_bytes() {
    let registry_test = read("crates/cli/tests/command_registry.rs");
    let surface_test = read("crates/cli/tests/default_surface.rs");

    assert!(
        registry_test.contains("help_teaches_bare_wisp_and_hides_the_legacy_tui_alias"),
        "the registry suite pins the argv surface and the absent slash command"
    );
    assert!(
        surface_test.contains("bare_wisp_on_a_terminal_starts_the_browser_companion")
            && surface_test.contains("wisp_tui_on_a_pipe_refuses_and_creates_no_session_root"),
        "the surface suite pins both openers and the refusal on a pipe"
    );
    assert!(
        surface_test.contains("a_piped_bare_wisp_runs_prompts_and_quits_cleanly")
            && surface_test.contains("a_chat_on_a_terminal_runs_the_plain_prompt_loop"),
        "and the line loop's own byte contract stays pinned"
    );
    assert!(
        registry_test.contains("CommandId::Tui")
            && registry_test.contains("bare wisp resolves through the shared opener"),
        "the registry fixture pins the compatibility alias and the implicit opener"
    );
    // The fixture names alone would pass on a gutted body, so pin the
    // bytes the surface fixtures actually assert: the alternate-screen
    // escape is entered, and the pipe refusal creates no session root.
    assert!(
        surface_test.contains(r"\u{1b}[?1049h"),
        "the fullscreen fixture asserts the alternate-screen byte, not just a test name"
    );
    assert!(
        surface_test.contains("!root.exists()"),
        "the pipe-refusal fixture asserts no session root is created"
    );
}

/// The terminal lives in one module.
///
/// The archived boundary gate is restored as an active workspace
/// test, and this is the community-side statement of the same rule: a
/// terminal reference anywhere else in the CLI would put escape
/// sequences one refactor away from the line loop's bytes.
#[test]
fn the_terminal_lives_in_one_module() {
    let boundary = read("crates/tuilib/tests/crossterm_boundary.rs");
    let driver = read("crates/cli/src/tui.rs");
    assert!(
        boundary.contains("crossterm")
            && boundary.contains("crates")
            && boundary.contains("cli")
            && boundary.contains("src")
            && boundary.contains("tests")
            && boundary.contains("DRIVER_MODULE")
            && boundary.contains("TERMINAL_MODULE"),
        "the restored boundary gate pins its walk roots and allow-list"
    );
    assert!(
        driver.contains("//! The fullscreen terminal surface."),
        "the driver module is the one the gate names"
    );
    assert!(
        driver.contains("tuilib::render::draw_in") && driver.contains("tuilib::term::guard_stdout"),
        "the driver names the renderer and terminal lifecycle it owns"
    );
    assert!(
        read("crates/tuilib/src/render.rs").contains("pub fn draw_in("),
        "the restored renderer exposes the frame entry point the driver uses"
    );
    assert!(
        read("crates/tuilib/src/term.rs").contains("EnterAlternateScreen")
            && read("crates/tuilib/src/term.rs").contains("DisableMouseCapture"),
        "the terminal lifecycle enters the alternate screen and releases mouse capture"
    );
}

/// The frontend-v2 `Tui` kind stays frozen for compatibility.
///
/// The wire tag predates both the retirement and the restore, and it
/// is frozen: compatibility fixtures and a v1 frontend read it, so
/// the restore neither changed it nor may change it.
#[test]
fn the_frontend_v2_tui_kind_stays_frozen_for_compatibility() {
    let source = read("crates/frontend/src/lib.rs");
    let contract_doc = read("docs/design/frontend-host-v0.md");
    assert!(
        source.contains("pub const CONTRACT_VERSION: u32 = 2;")
            && source.contains("Self::Tui")
            && source.contains(r#"Self::Tui => "tui""#)
            && source.contains(r#""tui" => Ok(Self::Tui)"#),
        "the surface's v2 wire kind stays parseable and unchanged"
    );
    assert!(
        contract_doc.contains("FrontendKind::Tui")
            && contract_doc.contains("compatibility")
            && contract_doc.contains("byte-for-byte unchanged"),
        "the public contract distinguishes compatibility from a shipped UI"
    );
    assert!(
        !contract_doc.contains("no active TUI command"),
        "and no longer claims there is no active renderer"
    );
}
