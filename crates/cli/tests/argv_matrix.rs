//! The wider argv matrix at the process boundary: malformed invocations
//! refuse with exit 2 and a usage line, `--help` answers at path
//! positions with the command's own usage, and a refused invocation
//! mints no directory anywhere in the scratch root.
//!
//! The registry fixtures pin the grammar table; this file drives the
//! binary so the exit codes and the minting stay pinned too — a parser
//! that resolves a bad flag to a path would pass every registry check
//! and still hand the operator a `--frobnicate` session root.

use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "wisp-argv-matrix-{tag}-{}-{id}",
        std::process::id()
    ))
}

/// One refused invocation: the exit code, the usage line stderr must
/// carry, and the token that must never become a directory.
struct Refusal {
    args: &'static [&'static str],
    stderr_contains: &'static str,
    never_mint: &'static str,
}

#[test]
fn malformed_invocations_refuse_with_usage_and_mint_nothing() {
    let dir = scratch("refusals");
    std::fs::create_dir_all(&dir).unwrap();
    let cases: &[Refusal] = &[
        Refusal {
            args: &["chat", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["state", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["report", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["usage", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["recall", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["doctor", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["tui", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["exec", "--frobnicate", "--", "hi"],
            stderr_contains: "wisp exec [--session-root <path>]",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["exec", "--format", "bogus", "--", "hi"],
            stderr_contains: "--format takes text, json, or final-json",
            never_mint: "bogus",
        },
        Refusal {
            args: &["exec", "--max-budget-usd", "not-a-number", "--", "hi"],
            stderr_contains: "budget",
            never_mint: "not-a-number",
        },
        Refusal {
            args: &["queue", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["fleet", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["worker", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["login", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["models", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["default", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["logout", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["auth", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["skills", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["plugin", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["share", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["goals", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["events", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["steer", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["cmd", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["worktree", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["answer", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["ui", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["completion", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["changes", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["review", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
        Refusal {
            args: &["mcp", "--frobnicate"],
            stderr_contains: "usage:",
            never_mint: "--frobnicate",
        },
    ];
    for case in cases {
        let out = Command::new(wisp())
            .args(case.args)
            .current_dir(&dir)
            .output()
            .expect("wisp runs");
        assert_eq!(
            out.status.code(),
            Some(2),
            "{:?} exits 2: {}",
            case.args,
            String::from_utf8_lossy(&out.stderr)
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(case.stderr_contains),
            "{:?} carries {stderr_contains:?}: {stderr}",
            case.args,
            stderr_contains = case.stderr_contains
        );
        assert!(
            !dir.join(case.never_mint).exists(),
            "{:?} minted {:?}",
            case.args,
            case.never_mint
        );
    }
}

/// `--help` answers at path positions with the command's own usage and
/// exits 0, across the argv surface.
#[test]
fn help_at_path_positions_prints_the_commands_own_usage() {
    let dir = scratch("help-matrix");
    std::fs::create_dir_all(&dir).unwrap();
    let cases: &[(&[&str], &str)] = &[
        (
            &["exec", "--help"],
            "usage: wisp exec [--session-root <path>]",
        ),
        (&["chat", "--help"], "wisp [chat [session-root]]"),
        (&["state", "--help"], "wisp state [session-root]"),
        (&["usage", "--help"], "wisp usage [session-root]"),
        (
            &["report", "--help"],
            "wisp report [session-root] [--out <file>]",
        ),
        (&["recall", "--help"], "wisp recall"),
        (&["doctor", "--help"], "wisp doctor"),
        (&["queue", "--help"], "wisp queue"),
        (&["fleet", "--help"], "wisp fleet"),
        (&["worker", "--help"], "wisp worker"),
        (&["login", "--help"], "wisp login"),
        (&["models", "--help"], "wisp models"),
        (&["default", "--help"], "wisp default"),
        (&["logout", "--help"], "wisp logout"),
        (&["auth", "--help"], "wisp auth"),
        (&["skills", "--help"], "wisp skills"),
        (&["plugin", "--help"], "wisp plugin"),
        (&["share", "--help"], "wisp share"),
        (&["goals", "--help"], "wisp goals"),
        (&["events", "--help"], "wisp events"),
        (&["steer", "--help"], "wisp steer"),
        (&["cmd", "--help"], "wisp cmd"),
        (&["worktree", "--help"], "wisp worktree"),
        (&["answer", "--help"], "wisp answer"),
        (&["ui", "--help"], "wisp ui"),
        (&["completion", "--help"], "wisp completion"),
        (&["changes", "--help"], "wisp changes"),
        (&["mcp", "--help"], "wisp mcp"),
    ];
    for (args, line) in cases {
        let out = Command::new(wisp())
            .args(*args)
            .current_dir(&dir)
            .output()
            .expect("wisp runs");
        assert!(
            out.status.success(),
            "{args:?} --help exits 0: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(line), "{args:?} prints {line:?}: {text:?}");
    }
    assert!(
        !dir.join("--help").exists(),
        "no --help directory was minted"
    );
}
