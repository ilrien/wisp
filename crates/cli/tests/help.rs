//! `wisp <cmd> --help` tests (C11): a leading dash in a path position
//! is a flag, never a path. `--help` prints the command's usage and
//! exits 0; any other dash token is refused with exit 2; neither
//! mints a directory.

use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::env::temp_dir().join(format!("wisp-c11-help-{tag}-{}-{id}", std::process::id()))
}

/// `wisp chat --help` prints chat's usage and mints nothing — the
/// defect as reported: it used to mint a `--help` directory.
#[test]
fn chat_help_prints_usage_and_mints_no_directory() {
    let dir = scratch("chat-help");
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(wisp())
        .args(["chat", "--help"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "chat --help exits 0: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("wisp [chat [session-root]]"),
        "chat's own usage line: {text:?}"
    );
    assert!(
        !dir.join("--help").exists(),
        "no --help directory was minted"
    );
    assert!(
        !dir.join(".wisp-chat").exists(),
        "no default root was minted either"
    );
}

/// The rule is shared, not a chat special-case: `wisp state --help`
/// prints state's usage and mints nothing.
#[test]
fn state_help_prints_usage_and_mints_no_directory() {
    let dir = scratch("state-help");
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(wisp())
        .args(["state", "--help"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "state --help exits 0: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("wisp state [session-root]"),
        "state's own usage line: {text:?}"
    );
    assert!(
        !dir.join("--help").exists(),
        "no --help directory was minted"
    );
}

/// Any other dash token in a path position is refused, not minted.
#[test]
fn chat_unknown_flag_is_refused_and_mints_no_directory() {
    let dir = scratch("chat-flag");
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(wisp())
        .args(["chat", "--frobnicate"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!out.status.success(), "an unknown flag exits non-zero");
    let text = String::from_utf8_lossy(&out.stderr);
    assert!(
        text.contains("unknown flag"),
        "the refusal names the token as a flag: {text:?}"
    );
    assert!(
        !dir.join("--frobnicate").exists(),
        "no --frobnicate directory was minted"
    );
}

/// The rule reaches the nested parsers' path positions too: a skill
/// install into `--help` answers with the install usage instead of
/// creating a `--help` skill root.
#[test]
fn skills_install_into_a_flag_is_refused_and_mints_no_directory() {
    let dir = scratch("skills-install");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let out = Command::new(wisp())
        .args(["skills", "install", "src", "--help"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "the --help refusal exits 0: {out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("wisp skills install <local-dir> [skill-root] [--replace]"),
        "the install usage line: {text:?}"
    );
    assert!(
        !dir.join("--help").exists(),
        "no --help skill root was minted"
    );
}

/// Every per-command `--help` line is the grammar's own line: each
/// path-taking command answers `--help` with its usage, and the full
/// usage carries the same line, so the literals cannot drift apart.
#[test]
fn every_command_help_line_matches_the_full_usage() {
    let dir = scratch("usage-drift");
    std::fs::create_dir_all(&dir).unwrap();
    let full = Command::new(wisp())
        .args(["chat", "--frobnicate"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!full.status.success(), "an unknown flag exits non-zero");
    let full_text = String::from_utf8_lossy(&full.stderr).to_string();
    let cases: &[(&[&str], &str)] = &[
        (&["completion", "--help"], "wisp completion <bash|zsh|fish>"),
        (&["chat", "--help"], "wisp [chat [session-root]]"),
        (&["usage", "--help"], "wisp usage [session-root]"),
        (&["state", "--help"], "wisp state [session-root]"),
        (&["doctor", "--help"], "wisp doctor [--session-root <path>]"),
        (
            &["report", "--help"],
            "wisp report [session-root] [--out <file>]",
        ),
        (
            &["replay", "--help", "some-session"],
            "wisp replay <session-segments-dir> <session-id>",
        ),
        (
            &["run", "--headless", "--help"],
            "wisp run --headless <session-root> [session-id]",
        ),
        (&["list", "--help"], "wisp list <session-segments-dir>"),
        (
            &["resume", "--headless", "--help", "some-session"],
            "wisp resume --headless <session-root> <session-id>",
        ),
        (&["eval", "run", "--help"], "wisp eval run <fixtures-dir>"),
        (
            &["eval", "behavior", "--help"],
            "wisp eval behavior <cases-dir> --url <url>",
        ),
        (
            &["eval", "diff", "--help"],
            "wisp eval diff <segments-dir> <session-id> [--turn n] [--json]",
        ),
        (
            &["fanout", "--help", "1", "task"],
            "wisp fanout <session-root> <workers> <task words...>",
        ),
        (
            &["skills", "list", "--help"],
            "wisp skills list [skill-root]",
        ),
        (
            &["skills", "install", "--help"],
            "wisp skills install <local-dir> [skill-root] [--replace]",
        ),
        (
            &["skills", "run", "s", "t", "--help"],
            "wisp skills run <skill> <tool> [skill-root] [--params <json>] [--timeout <secs>]",
        ),
        (
            &["plugin", "new", "name", "--help"],
            "wisp plugin new <name> <dir> [--lang rust|typescript|python]",
        ),
        (
            &["plugin", "dev", "--help"],
            "wisp plugin dev [dir] [--watch]",
        ),
        (
            &["plugin", "trace", "--help", "frames"],
            "wisp plugin trace <binary> <frames-file> [--timeout <secs>]",
        ),
    ];
    for (args, line) in cases {
        let out = Command::new(wisp())
            .args(*args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?} exits 0: {out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(line), "{args:?} prints its line: {text:?}");
        assert!(
            full_text.contains(line),
            "the full usage still carries {line:?}"
        );
    }
    assert!(
        !dir.join("--help").exists(),
        "no --help directory was minted by any of them"
    );
}

/// Supported shell commands appear in the usage shown after a refusal.
///
/// `usage()` is a hand-written literal, while the registry, `wisp help`
/// and the completion spec are generated from one table. Nothing
/// compared the two, so `wisp answer` and `wisp ui` — the two commands a
/// supervisor needs to answer a parked question and watch an outbox —
/// were absent from every usage refusal while `wisp help` listed them.
/// The literal is what an operator sees when they mistype a flag, so
/// the missing rows are the surface lying about what ships.
#[test]
fn the_full_usage_list_names_supported_shell_commands() {
    let dir = scratch("usage-complete");
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(wisp())
        .args(["chat", "--frobnicate"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!out.status.success(), "an unknown flag exits non-zero");
    let usage = String::from_utf8_lossy(&out.stderr).to_string();

    // The words this literal actually advertises: the token after
    // `wisp `, with a leading `[` (an optional spelling) or a trailing
    // `|` (a verb union) stripped.
    let mut advertised: Vec<String> = Vec::new();
    for item in usage.split("wisp ").skip(1) {
        let Some(token) = item.split_whitespace().next() else {
            continue;
        };
        let word = token
            .trim_start_matches('[')
            .trim_end_matches(['|', ']'])
            .trim_end_matches('|');
        if !word.is_empty() {
            advertised.push(word.to_string());
        }
    }

    let registry =
        cli::command_registry::CommandRegistry::builtins().expect("the built-in registry builds");
    // `web` is retired and says so in prose rather than in a usage item;
    // `help` and `version` are the `--help`/`--version` flags, answered
    // before any command word is read.
    // The legacy terminal alias is omitted in favor of bare wisp.
    const NOT_A_WORD: &[&str] = &["web", "help", "version", "tui"];
    assert!(!advertised.iter().any(|word| word == "tui"), "{usage}");
    let mut missing = Vec::new();
    for spec in registry.specs() {
        if !matches!(spec.surface.as_str(), "argv" | "argv+session") {
            continue;
        }
        if NOT_A_WORD.contains(&spec.canonical) {
            continue;
        }
        if !advertised.iter().any(|word| word == spec.canonical) {
            missing.push(spec.canonical.to_string());
        }
    }
    assert!(
        missing.is_empty(),
        "the full usage list omits commands a shell can resolve: {missing:?}\n{usage}"
    );
}
