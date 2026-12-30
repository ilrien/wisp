//! `wisp completion` tests (C12): the shell scripts are generated from
//! the one argv spec, and the generated bash script really completes —
//! a command name and a flag — in a fixture shell. zsh's script is
//! syntax-checked and load-checked where zsh exists; fish has no
//! binary on this box, so its script is pinned by content.

use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "wisp-c12-completion-{tag}-{}-{id}",
        std::process::id()
    ))
}

/// The generated script for one shell, or `None` when the command
/// itself is missing (red before C12 lands).
fn script(shell: &str) -> Option<String> {
    let out = Command::new(wisp())
        .args(["completion", shell])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

fn have(program: &str) -> bool {
    Command::new(program)
        .arg("--version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// Run the generated bash script's entry point with a fake command
/// line: `words` is `COMP_WORDS` and `index` is `COMP_CWORD`. Prints
/// one candidate per line.
fn bash_complete(script_path: &std::path::Path, words: &[&str], index: usize) -> Vec<String> {
    let words_literal = words
        .iter()
        .map(|word| format!("{word:?}"))
        .collect::<Vec<_>>()
        .join(" ");
    let program = format!(
        "source {} && COMP_WORDS=({words_literal}) && COMP_CWORD={index} && _wisp && printf '%s\\n' \"${{COMPREPLY[@]}}\"",
        script_path.display(),
    );
    let out = Command::new("bash")
        .args(["-c", &program])
        .output()
        .expect("bash runs the completion");
    assert!(
        out.status.success(),
        "the completion function runs cleanly: {out:?}"
    );
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    text.lines().map(str::to_string).collect()
}

fn write_script(dir: &std::path::Path, shell: &str) -> PathBuf {
    let text = script(shell).expect("wisp completion prints a script");
    let path = dir.join(format!("wisp.{shell}"));
    std::fs::write(&path, &text).unwrap();
    path
}

/// The generated bash script completes a command name.
#[test]
fn bash_completion_offers_a_command_name() {
    if !have("bash") {
        eprintln!("bash is absent; skipping the live completion test");
        return;
    }
    let dir = scratch("bash-command");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "bash");
    let candidates = bash_complete(&path, &["wisp", "ch"], 1);
    assert!(
        candidates.iter().any(|word| word == "chat"),
        "`wisp ch` completes to chat: {candidates:?}"
    );
    assert!(
        candidates.iter().all(|word| word.starts_with("ch")),
        "every candidate honors the prefix: {candidates:?}"
    );
}

/// The generated bash script completes a flag.
#[test]
fn bash_completion_offers_a_flag() {
    if !have("bash") {
        eprintln!("bash is absent; skipping the live completion test");
        return;
    }
    let dir = scratch("bash-flag");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "bash");
    let candidates = bash_complete(&path, &["wisp", "exec", "--sand"], 2);
    assert!(
        candidates.iter().any(|word| word == "--sandbox"),
        "`wisp exec --sand` completes to --sandbox: {candidates:?}"
    );
    assert!(
        candidates.iter().all(|word| word.starts_with("--sand")),
        "every candidate honors the prefix: {candidates:?}"
    );
}

/// The generated bash script completes action verbs past the command.
#[test]
fn bash_completion_offers_action_verbs() {
    if !have("bash") {
        eprintln!("bash is absent; skipping the live completion test");
        return;
    }
    let dir = scratch("bash-verb");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "bash");
    let candidates = bash_complete(&path, &["wisp", "skills", ""], 2);
    for verb in ["list", "install", "run"] {
        assert!(
            candidates.iter().any(|word| word == verb),
            "`wisp skills ` offers {verb}: {candidates:?}"
        );
    }
}

/// The generated bash script completes a provider positional:
/// `wisp login <TAB>` offers the wire table's names, prefix-filtered.
#[test]
fn bash_completion_offers_a_provider_positional() {
    if !have("bash") {
        eprintln!("bash is absent; skipping the live completion test");
        return;
    }
    let dir = scratch("bash-provider");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "bash");
    let candidates = bash_complete(&path, &["wisp", "login", ""], 2);
    for provider in ["openai", "anthropic", "llamacpp", "loopback"] {
        assert!(
            candidates.iter().any(|word| word == provider),
            "`wisp login ` offers {provider}: {candidates:?}"
        );
    }
    let candidates = bash_complete(&path, &["wisp", "login", "an"], 2);
    assert!(
        candidates.iter().any(|word| word == "anthropic"),
        "`wisp login an` completes to anthropic: {candidates:?}"
    );
    assert!(
        candidates.iter().all(|word| word.starts_with("an")),
        "every candidate honors the prefix: {candidates:?}"
    );
}

/// A filled positional falls back to flags: `wisp login openai --<TAB>`
/// offers the oauth set, not providers again.
#[test]
fn bash_completion_offers_flags_after_a_filled_positional() {
    if !have("bash") {
        eprintln!("bash is absent; skipping the live completion test");
        return;
    }
    let dir = scratch("bash-filled");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "bash");
    let candidates = bash_complete(&path, &["wisp", "login", "openai", "--"], 3);
    assert!(
        candidates.iter().any(|word| word == "--oauth"),
        "`wisp login openai --` offers --oauth: {candidates:?}"
    );
    assert!(
        !candidates.iter().any(|word| word == "anthropic"),
        "providers stop offering once one is given: {candidates:?}"
    );
}

/// The generated bash script completes closed flag values:
/// `wisp exec --sandbox <TAB>` offers every legal level.
#[test]
fn bash_completion_offers_a_flag_value() {
    if !have("bash") {
        eprintln!("bash is absent; skipping the live completion test");
        return;
    }
    let dir = scratch("bash-value");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "bash");
    let candidates = bash_complete(&path, &["wisp", "exec", "--sandbox", ""], 3);
    for level in ["off", "workspace", "read-only", "docker"] {
        assert!(
            candidates.iter().any(|word| word == level),
            "`wisp exec --sandbox ` offers {level}: {candidates:?}"
        );
    }
    let candidates = bash_complete(&path, &["wisp", "plugin", "new", "--lang", "ty"], 4);
    assert_eq!(
        candidates,
        vec!["typescript".to_string()],
        "`wisp plugin new --lang ty` completes the lang: {candidates:?}"
    );
}

/// The generated bash script completes a positional past a verb:
/// `wisp auth check <TAB>` offers providers.
#[test]
fn bash_completion_offers_a_verb_positional() {
    if !have("bash") {
        eprintln!("bash is absent; skipping the live completion test");
        return;
    }
    let dir = scratch("bash-verb-pos");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "bash");
    let candidates = bash_complete(&path, &["wisp", "auth", "check", ""], 3);
    assert!(
        candidates.iter().any(|word| word == "openai"),
        "`wisp auth check ` offers providers: {candidates:?}"
    );
}

/// `plugin` verbs include the report verb: `wisp plugin <TAB>` offers
/// `loadout` alongside the store verbs.
#[test]
fn bash_completion_offers_plugin_verbs_including_loadout() {
    if !have("bash") {
        eprintln!("bash is absent; skipping the live completion test");
        return;
    }
    let dir = scratch("bash-plugin-verbs");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "bash");
    let candidates = bash_complete(&path, &["wisp", "plugin", ""], 2);
    for verb in ["add", "loadout", "enable"] {
        assert!(
            candidates.iter().any(|word| word == verb),
            "`wisp plugin ` offers {verb}: {candidates:?}"
        );
    }
}

/// zsh's script parses, defines the entry point, and carries the same
/// wordlists bash completes from.
#[test]
fn zsh_script_loads_and_carries_the_wordlists() {
    let dir = scratch("zsh");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "zsh");
    let text = std::fs::read_to_string(&path).unwrap();
    for word in [
        "chat",
        "--sandbox",
        "list",
        "install",
        "run",
        "loadout",
        "anthropic",
        "read-only",
        "typescript",
    ] {
        assert!(text.contains(word), "the zsh script carries {word:?}");
    }
    if !have("zsh") {
        eprintln!("zsh is absent; skipping the load check");
        return;
    }
    let check = Command::new("zsh")
        .args(["-n", path.to_str().unwrap()])
        .output()
        .expect("zsh syntax-checks the script");
    assert!(check.status.success(), "the zsh script parses: {check:?}");
    let load = Command::new("zsh")
        .args([
            "-c",
            &format!("source {}; (( $+functions[_wisp] ))", path.display()),
        ])
        .output()
        .expect("zsh loads the script");
    assert!(
        load.status.success(),
        "sourcing the script defines _wisp: {load:?}"
    );
}

/// No fish binary ships on this box, so its script is pinned by
/// content: the same wordlists, in fish's `complete` grammar.
#[test]
fn fish_script_carries_the_wordlists() {
    let text = script("fish").expect("wisp completion prints a fish script");
    assert!(
        text.contains("complete"),
        "the fish script uses the complete builtin"
    );
    for word in ["chat", "--sandbox", "list", "install", "run"] {
        assert!(text.contains(word), "the fish script carries {word:?}");
    }
    for word in ["loadout", "anthropic", "read-only", "typescript"] {
        assert!(text.contains(word), "the fish script carries {word:?}");
    }
    assert!(
        text.contains("__fish_prev_arg_in --sandbox"),
        "a flag value fires while its flag is previous: {text:?}"
    );
    assert!(
        text.contains("not __fish_seen_subcommand_from openai"),
        "a positional stops offering once filled: {text:?}"
    );
}

/// An unknown shell is refused by name, with the three that exist.
#[test]
fn completion_rejects_an_unknown_shell() {
    let out = Command::new(wisp())
        .args(["completion", "powershell"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "an unknown shell exits non-zero");
    let text = String::from_utf8_lossy(&out.stderr).to_string();
    for shell in ["bash", "zsh", "fish"] {
        assert!(text.contains(shell), "the refusal lists {shell}: {text:?}");
    }
}

/// The generated shell wordlist follows the built-in provider table,
/// so the MiniMax plan row is completable without a login.
#[test]
fn bash_completion_offers_minimax_plan_provider() {
    if !have("bash") {
        eprintln!("bash is absent; skipping the live completion test");
        return;
    }
    let dir = scratch("bash-minimax-plan");
    std::fs::create_dir_all(&dir).unwrap();
    let path = write_script(&dir, "bash");
    let candidates = bash_complete(&path, &["wisp", "auth", "check", ""], 3);
    assert!(
        candidates.iter().any(|word| word == "minimax-coding-plan"),
        "`wisp auth check ` offers minimax-coding-plan: {candidates:?}"
    );
}
