//! The argv spec, lifted out of the hand parser for shell completion.
//!
//! Every argv-surface command, its second-position verbs, the flags
//! each verb takes, and the closed value sets where a flag or a
//! positional takes one — transcribed from the parsers that accept
//! them. [`render_bash`], [`render_zsh`], and [`render_fish`] all
//! generate from this one table, so the three shells cannot disagree
//! about the grammar. The parsers themselves stay handwritten: this
//! module does not parse, it describes, and the agreement tests below
//! are the bridge — a command the registry resolves but the spec
//! omits (or a spec entry the registry no longer resolves) fails
//! loudly instead of completing stale.
//!
//! Three deliberate omissions:
//!
//! - `--help`/`-h` are answered at the argv layer on path positions
//!   (C11), not by any command's grammar, so no entry lists them.
//! - Flags a verb's parser accepts and ignores (like `plugin list
//!   --bundle`, which the shared store loop takes and the arm drops)
//!   are not offered: a completion that changes nothing is noise.
//! - Open values (paths, URLs, numbers, session ids, JSON) have no
//!   value set: only closed sets the parser enumerates — provider
//!   names, sandbox levels, plugin langs — complete. Each set is
//!   pinned to its parser by an agreement test, so the script can
//!   never offer a value the command refuses.

/// One second-position verb and the flags it takes.
pub struct ArgvVerb {
    /// The verb word, as the parser matches it.
    pub name: &'static str,
    /// The flags this verb accepts, each starting with `-`.
    pub flags: &'static [&'static str],
    /// Positional values past the verb, by 1-based non-flag index.
    pub positionals: &'static [ArgvPositional],
    /// Closed value sets for flags that take one.
    pub values: &'static [ArgvValue],
}

/// One argv-surface command: its verbs, or its flags when it takes none.
///
/// Every verb command parses verb-first — the first token after the
/// command must be the verb — so verbs are offered at the second
/// position and a verb's flags only past it. Verbless commands offer
/// their flags at every depth past the command.
pub struct ArgvCommand {
    /// The command word, as the registry resolves it.
    pub name: &'static str,
    /// The second-position verbs; empty for verbless commands.
    pub verbs: &'static [ArgvVerb],
    /// The flags a verbless command takes; empty for verb commands.
    pub flags: &'static [&'static str],
    /// Positional values past the command, by 1-based non-flag index.
    pub positionals: &'static [ArgvPositional],
    /// Closed value sets for flags that take one.
    pub values: &'static [ArgvValue],
}

/// One positional's closed value set: the 1-based index past the
/// command (verbless) or past the verb, counting non-flag words, and
/// the candidates that go there.
pub struct ArgvPositional {
    pub index: u32,
    pub candidates: &'static [&'static str],
}

/// One flag's closed value set: offered when the previous word is
/// the flag. Flags with open values (paths, URLs, numbers, JSON)
/// have no entry — the shell completes what it can without one.
pub struct ArgvValue {
    /// The flag, exactly as listed in `flags`.
    pub flag: &'static str,
    pub candidates: &'static [&'static str],
}

/// Provider names offered where a provider position completes.
/// Pinned to `known_providers()` by `providers_match_the_table`,
/// so a provider added to the wire matrix cannot be forgotten here.
const PROVIDERS: &[&str] = &[
    "openai",
    "anthropic",
    "gemini",
    "deepseek",
    "xai",
    "groq",
    "mistral",
    "openrouter",
    "opencode-go",
    "together",
    "fireworks",
    "cerebras",
    "moonshot",
    "minimax",
    "minimax-coding-plan",
    "qwen",
    "zai",
    "nvidia",
    "ollama",
    "lmstudio",
    "llamacpp",
    "loopback",
];

/// `--sandbox` levels, as `Sandbox::parse` accepts them.
const SANDBOX_LEVELS: &[&str] = &["off", "workspace", "read-only", "docker"];

/// `plugin new --lang` values, as `PluginLang::parse` accepts them.
const PLUGIN_LANGS: &[&str] = &["rust", "typescript", "python"];

/// The argv surface, one entry per command the registry resolves from
/// a shell, in canonical order.
pub const ARGV_SPEC: &[ArgvCommand] = &[
    ArgvCommand {
        name: "acp",
        verbs: &[],
        flags: &["--demo"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "answer",
        verbs: &[],
        flags: &["--dir", "--session", "--text"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "auth",
        verbs: &[ArgvVerb {
            name: "check",
            flags: &[],
            positionals: &[ArgvPositional {
                index: 1,
                candidates: PROVIDERS,
            }],
            values: &[],
        }],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "chat",
        verbs: &[],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "changes",
        verbs: &[],
        flags: &["--model"],
        positionals: &[],
        values: &[ArgvValue {
            flag: "--model",
            candidates: &["staged", "unstaged"],
        }],
    },
    ArgvCommand {
        name: "channels",
        verbs: &[
            ArgvVerb {
                name: "list",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "serve",
                flags: &["--dir", "--api-base", "--port", "--demo"],
                positionals: &[ArgvPositional {
                    index: 1,
                    candidates: &["discord", "slack", "telegram", "github", "linear", "twilio"],
                }],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "cmd",
        verbs: &[],
        flags: &["--dir", "--session", "--wait"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "completion",
        verbs: &[
            ArgvVerb {
                name: "bash",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "zsh",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "fish",
                flags: &[],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "default",
        verbs: &[],
        flags: &[],
        positionals: &[ArgvPositional {
            index: 1,
            candidates: PROVIDERS,
        }],
        values: &[],
    },
    ArgvCommand {
        name: "eval",
        verbs: &[
            ArgvVerb {
                name: "run",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "behavior",
                flags: &[
                    "--json",
                    "--junit",
                    "--max-concurrency",
                    "--repeat",
                    "--token",
                    "--url",
                ],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "diff",
                flags: &["--json", "--turn"],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "doctor",
        verbs: &[],
        flags: &["--format", "--require-terminal", "--session-root"],
        positionals: &[],
        values: &[ArgvValue {
            flag: "--format",
            candidates: &["text", "json"],
        }],
    },
    ArgvCommand {
        name: "events",
        verbs: &[],
        flags: &["--after", "--dir", "--follow", "--poll-ms", "--session"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "exec",
        verbs: &[],
        flags: &[
            "--demo",
            "--format",
            "--max-budget-usd",
            "--model",
            "--output-schema",
            "--provider",
            "--sandbox",
            "--sandbox-image",
            "--session-root",
            "--stop-after-budget-usd",
            "--",
        ],
        positionals: &[],
        values: &[
            ArgvValue {
                flag: "--provider",
                candidates: PROVIDERS,
            },
            ArgvValue {
                flag: "--sandbox",
                candidates: SANDBOX_LEVELS,
            },
            ArgvValue {
                flag: "--format",
                candidates: &["text", "json", "final-json"],
            },
        ],
    },
    ArgvCommand {
        name: "extension",
        verbs: &[
            ArgvVerb {
                name: "list",
                flags: &["--json"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "init",
                flags: &[],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "fanout",
        verbs: &[],
        flags: &["--worktrees"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "fleet",
        verbs: &[
            ArgvVerb {
                name: "run",
                flags: &[
                    "--concurrency",
                    "--dir",
                    "--project",
                    "--sessions",
                    "--tools",
                    "--turns",
                ],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "status",
                flags: &["--dir", "--follow", "--poll-ms", "--table"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "promote",
                flags: &["--dir"],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "goals",
        verbs: &[
            ArgvVerb {
                name: "status",
                flags: &["--json"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "progress",
                flags: &["--json"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "cursor",
                flags: &["--json"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "quarantine",
                flags: &[],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "help",
        verbs: &[],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "hooks",
        verbs: &[
            ArgvVerb {
                name: "list",
                flags: &["--json"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "receipts",
                flags: &["--json", "--session"],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "list",
        verbs: &[],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "login",
        verbs: &[],
        flags: &[
            "--client-id",
            "--device-url",
            "--oauth",
            "--scope",
            "--token-url",
        ],
        positionals: &[ArgvPositional {
            index: 1,
            candidates: PROVIDERS,
        }],
        values: &[],
    },
    ArgvCommand {
        name: "logout",
        verbs: &[],
        flags: &[],
        positionals: &[ArgvPositional {
            index: 1,
            candidates: PROVIDERS,
        }],
        values: &[],
    },
    ArgvCommand {
        name: "mcp",
        verbs: &[ArgvVerb {
            name: "probe",
            flags: &["--", "--args", "--call"],
            positionals: &[],
            values: &[],
        }],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "models",
        verbs: &[],
        flags: &["--refresh"],
        positionals: &[ArgvPositional {
            index: 1,
            candidates: PROVIDERS,
        }],
        values: &[],
    },
    ArgvCommand {
        name: "plugin",
        verbs: &[
            ArgvVerb {
                name: "new",
                flags: &["--lang"],
                positionals: &[],
                values: &[ArgvValue {
                    flag: "--lang",
                    candidates: PLUGIN_LANGS,
                }],
            },
            ArgvVerb {
                name: "dev",
                flags: &["--watch"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "trace",
                flags: &["--timeout"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "package",
                flags: &["--cargo-bin", "--release", "--tar-bin", "--target"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "add",
                flags: &[
                    "--bundle",
                    "--cargo",
                    "--cargo-bin",
                    "--name",
                    "--replace",
                    "--sha256",
                    "--tar-bin",
                ],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "list",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "status",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "update",
                flags: &[
                    "--bundle",
                    "--cargo",
                    "--cargo-bin",
                    "--sha256",
                    "--tar-bin",
                ],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "remove",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "enable",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "disable",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "approve-build",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "loadout",
                flags: &[],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "queue",
        verbs: &[
            ArgvVerb {
                name: "run",
                flags: &["--events", "--name", "--session-root"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "status",
                flags: &["--json", "--name"],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "replay",
        verbs: &[],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "report",
        verbs: &[],
        flags: &["--out"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "recall",
        verbs: &[],
        flags: &[
            "--session-root",
            "--budget-kb",
            "--provider",
            "--model",
            "--dry-run",
            "--children",
            "--context",
            "--baseline",
        ],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "resume",
        verbs: &[],
        flags: &["--headless"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "review",
        verbs: &[],
        flags: &["--model"],
        positionals: &[],
        values: &[ArgvValue {
            flag: "--model",
            candidates: &["staged", "unstaged"],
        }],
    },
    ArgvCommand {
        name: "run",
        verbs: &[],
        flags: &["--headless"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "schedules",
        verbs: &[
            ArgvVerb {
                name: "list",
                flags: &["--json", "--dynamic"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "add",
                flags: &["--cron", "--at", "--payload"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "update",
                flags: &["--cron", "--at", "--payload"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "enable",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "disable",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "remove",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "check",
                flags: &["--json", "--count"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "run",
                flags: &["--events", "--name", "--session-root"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "status",
                flags: &["--json", "--name"],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "serve",
        verbs: &[],
        flags: &["--port", "--demo"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "share",
        verbs: &[
            ArgvVerb {
                name: "keygen",
                flags: &["--out", "--pub"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "export",
                flags: &["--days", "--key", "--out", "--project-dir"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "verify",
                flags: &["--in"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "import",
                flags: &["--in", "--project-dir"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "trust-add",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "trust-list",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "trust-remove",
                flags: &[],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "skills",
        verbs: &[
            ArgvVerb {
                name: "list",
                flags: &[],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "install",
                flags: &["--replace"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "run",
                flags: &["--params", "--timeout"],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "state",
        verbs: &[],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "steer",
        verbs: &[],
        flags: &["--dir", "--session"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "usage",
        verbs: &[],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "ui",
        verbs: &[],
        flags: &["--dir", "--follow", "--poll-ms", "--session"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "version",
        verbs: &[],
        flags: &[],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "web",
        verbs: &[],
        flags: &["--port", "--demo"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "worker",
        verbs: &[],
        flags: &["--session", "--session-root", "--worktree"],
        positionals: &[],
        values: &[],
    },
    ArgvCommand {
        name: "worktree",
        verbs: &[
            ArgvVerb {
                name: "add",
                flags: &["--name", "--project"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "list",
                flags: &["--name", "--project"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "merge",
                flags: &["--name", "--project"],
                positionals: &[],
                values: &[],
            },
            ArgvVerb {
                name: "remove",
                flags: &["--name", "--project"],
                positionals: &[],
                values: &[],
            },
        ],
        flags: &[],
        positionals: &[],
        values: &[],
    },
];

/// The first-token flags `resolve_argv` answers before any command.
const FIRST_FLAGS: &[&str] = &["--help", "--version", "-h", "-V"];

/// The completion script for bash, generated from [`ARGV_SPEC`].
///
/// Positions mirror the parsers: the first word completes commands,
/// the second completes a command's verbs (or a verbless command's
/// flags), and deeper words complete the verb's flags — or, for
/// verbless commands, the command's flags again. Two refinements
/// ride on top: when the previous word is a flag with a closed
/// value set, its values complete; and where a positional takes a
/// closed set, the values complete while the word being typed is
/// not itself a flag.
pub fn render_bash() -> String {
    let mut out = String::from(
        "# wisp completion for bash. Generated by `wisp completion bash` from the\n\
         # argv spec in crates/cli/src/argv_spec.rs — do not edit; regenerate.\n\
         # Install: eval \"$(wisp completion bash)\" in ~/.bashrc.\n\
         _wisp() {\n\
         \x20   local cur cmd verb prev\n\
         \x20   local _wisp_i _wisp_n\n\
         \x20   COMPREPLY=()\n\
         \x20   cur=\"${COMP_WORDS[COMP_CWORD]}\"\n\
         \x20   if [ \"$COMP_CWORD\" -eq 1 ]; then\n",
    );
    let mut first: Vec<&str> = ARGV_SPEC.iter().map(|entry| entry.name).collect();
    first.extend(FIRST_FLAGS.iter().copied());
    out.push_str(&format!(
        "\x20       COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") )\n\
         \x20       return 0\n\
         \x20   fi\n\
         \x20   cmd=\"${{COMP_WORDS[1]}}\"\n\
         \x20   if [ \"$COMP_CWORD\" -eq 2 ]; then\n",
        first.join(" ")
    ));
    // First positionals: `wisp login <TAB>` offers providers, while
    // `wisp login -<TAB>` still offers flags.
    let first_positionals: Vec<(&ArgvCommand, &ArgvPositional)> = ARGV_SPEC
        .iter()
        .filter(|entry| entry.verbs.is_empty())
        .flat_map(|entry| entry.positionals.iter().map(move |pos| (entry, pos)))
        .filter(|(_, pos)| pos.index == 1)
        .collect();
    if !first_positionals.is_empty() {
        out.push_str(
            "\x20       case \"$cur\" in\n\
             \x20           -* ) ;;\n\
             \x20           * )\n\
             \x20               case \"$cmd\" in\n",
        );
        for (entry, pos) in &first_positionals {
            out.push_str(&format!(
                "\x20                   {} ) COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ); return 0 ;;\n",
                entry.name,
                pos.candidates.join(" ")
            ));
        }
        out.push_str(
            "\x20               esac\n\
             \x20               ;;\n\
             \x20       esac\n",
        );
    }
    out.push_str("\x20       case \"$cmd\" in\n");
    for entry in ARGV_SPEC {
        let words: Vec<&str> = if entry.verbs.is_empty() {
            entry.flags.to_vec()
        } else {
            entry.verbs.iter().map(|verb| verb.name).collect()
        };
        if words.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "\x20           {} ) COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ) ;;\n",
            entry.name,
            words.join(" ")
        ));
    }
    out.push_str(
        "\x20       esac\n\
         \x20       return 0\n\
         \x20   fi\n\
         \x20   verb=\"${COMP_WORDS[2]}\"\n\
         \x20   prev=\"${COMP_WORDS[COMP_CWORD-1]}\"\n",
    );
    // Closed flag values win over every other rule at depth: the
    // previous word names the value being typed. Verbless commands
    // match on the command and the flag alone; verb commands add
    // the verb word.
    let mut bare: Vec<(&ArgvCommand, &ArgvValue)> = Vec::new();
    let mut verbed: Vec<(&ArgvCommand, &ArgvVerb, &ArgvValue)> = Vec::new();
    for entry in ARGV_SPEC {
        for value in entry.values {
            bare.push((entry, value));
        }
        for verb in entry.verbs {
            for value in verb.values {
                verbed.push((entry, verb, value));
            }
        }
    }
    if !bare.is_empty() {
        out.push_str("\x20   case \"$cmd/$prev\" in\n");
        for (entry, value) in &bare {
            out.push_str(&format!(
                "\x20       {}/{} ) COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ); return 0 ;;\n",
                entry.name,
                value.flag,
                value.candidates.join(" ")
            ));
        }
        out.push_str("\x20   esac\n");
    }
    if !verbed.is_empty() {
        out.push_str("\x20   case \"$cmd/$verb/$prev\" in\n");
        for (entry, verb, value) in &verbed {
            out.push_str(&format!(
                "\x20       {}/{}/{} ) COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ); return 0 ;;\n",
                entry.name,
                verb.name,
                value.flag,
                value.candidates.join(" ")
            ));
        }
        out.push_str("\x20   esac\n");
    }
    // Positional values past a verb: `wisp auth check <TAB>` counts
    // the non-flag words since the verb, so flags never shift the
    // positions. A word being typed as a flag still gets flags.
    let verbed_positionals: Vec<(&ArgvCommand, &ArgvVerb, &ArgvPositional)> = ARGV_SPEC
        .iter()
        .flat_map(|entry| {
            entry
                .verbs
                .iter()
                .flat_map(move |verb| verb.positionals.iter().map(move |pos| (entry, verb, pos)))
        })
        .collect();
    if !verbed_positionals.is_empty() {
        out.push_str(
            "\x20   case \"$cur\" in\n\
             \x20       -* ) ;;\n\
             \x20       * )\n\
             \x20           _wisp_n=0\n\
             \x20           _wisp_i=3\n\
             \x20           while [ \"$_wisp_i\" -lt \"$COMP_CWORD\" ]; do\n\
             \x20               case \"${COMP_WORDS[$_wisp_i]}\" in -* ) ;; * ) _wisp_n=$((_wisp_n+1)) ;; esac\n\
             \x20               _wisp_i=$((_wisp_i+1))\n\
             \x20           done\n\
             \x20           case \"$cmd/$verb/$_wisp_n\" in\n",
        );
        for (entry, verb, pos) in &verbed_positionals {
            out.push_str(&format!(
                "\x20               {}/{}/{} ) COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ); return 0 ;;\n",
                entry.name,
                verb.name,
                pos.index - 1,
                pos.candidates.join(" ")
            ));
        }
        out.push_str(
            "\x20           esac\n\
             \x20           ;;\n\
             \x20   esac\n",
        );
    }
    out.push_str("\x20   case \"$cmd/$verb\" in\n");
    for entry in ARGV_SPEC {
        for verb in entry.verbs {
            if verb.flags.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "\x20       {}/{} ) COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ) ;;\n",
                entry.name,
                verb.name,
                verb.flags.join(" ")
            ));
        }
    }
    out.push_str(
        "\x20   esac\n\
         \x20   case \"$cmd\" in\n",
    );
    for entry in ARGV_SPEC {
        if entry.verbs.is_empty() && !entry.flags.is_empty() {
            out.push_str(&format!(
                "\x20       {} ) COMPREPLY=( $(compgen -W \"{}\" -- \"$cur\") ) ;;\n",
                entry.name,
                entry.flags.join(" ")
            ));
        }
    }
    out.push_str("\x20   esac\n}\ncomplete -F _wisp wisp\n");
    out
}

/// The completion script for zsh, generated from [`ARGV_SPEC`].
///
/// Source it after `compinit` (`eval "$(wisp completion zsh)"`); the
/// guarded `compdef` below registers the entry point when the
/// completion system exists and skips registration when it does not.
/// Sourcing always succeeds either way, so a `set -e` shell init is
/// never cut short by a completion script.
pub fn render_zsh() -> String {
    let mut out = String::from(
        "#compdef wisp\n\
         # wisp completion for zsh. Generated by `wisp completion zsh` from the\n\
         # argv spec in crates/cli/src/argv_spec.rs — do not edit; regenerate.\n\
         # Install: eval \"$(wisp completion zsh)\" in ~/.zshrc, after compinit.\n\
         _wisp() {\n\
         \x20   emulate -L zsh\n\
         \x20   local -a words match\n\
         \x20   if (( CURRENT == 2 )); then\n",
    );
    let mut first: Vec<&str> = ARGV_SPEC.iter().map(|entry| entry.name).collect();
    first.extend(FIRST_FLAGS.iter().copied());
    out.push_str(&format!(
        "\x20       match=({})\n\
         \x20       _describe -t commands 'wisp command' match\n\
         \x20       return\n\
         \x20   fi\n\
         \x20   local cmd=\"${{words[2]}}\"\n\
         \x20   if (( CURRENT == 3 )); then\n",
        first.join(" ")
    ));
    // First positionals: `wisp login <TAB>` offers providers, while
    // `wisp login -<TAB>` still offers flags.
    let first_positionals: Vec<(&ArgvCommand, &ArgvPositional)> = ARGV_SPEC
        .iter()
        .filter(|entry| entry.verbs.is_empty())
        .flat_map(|entry| entry.positionals.iter().map(move |pos| (entry, pos)))
        .filter(|(_, pos)| pos.index == 1)
        .collect();
    if !first_positionals.is_empty() {
        out.push_str(
            "\x20       case \"${words[CURRENT]}\" in\n\
             \x20           -* ) ;;\n\
             \x20           * )\n\
             \x20               case \"$cmd\" in\n",
        );
        for (entry, pos) in &first_positionals {
            out.push_str(&format!(
                "\x20                   {} ) match=({}); _describe -t values 'wisp' match; return ;;\n",
                entry.name,
                pos.candidates.join(" ")
            ));
        }
        out.push_str(
            "\x20               esac\n\
             \x20               ;;\n\
             \x20       esac\n",
        );
    }
    out.push_str("\x20       case \"$cmd\" in\n");
    for entry in ARGV_SPEC {
        let words: Vec<&str> = if entry.verbs.is_empty() {
            entry.flags.to_vec()
        } else {
            entry.verbs.iter().map(|verb| verb.name).collect()
        };
        if words.is_empty() {
            continue;
        }
        out.push_str(&format!(
            "\x20           {} ) match=({}) ;;\n",
            entry.name,
            words.join(" ")
        ));
    }
    out.push_str(
        "\x20       esac\n\
         \x20       (( $#match )) && _describe -t words 'wisp' match\n\
         \x20       return\n\
         \x20   fi\n\
         \x20   local verb=\"${words[3]}\"\n\
         \x20   local prev=\"${words[CURRENT-1]}\"\n",
    );
    // Closed flag values win over every other rule at depth: the
    // previous word names the value being typed.
    let mut bare: Vec<(&ArgvCommand, &ArgvValue)> = Vec::new();
    let mut verbed: Vec<(&ArgvCommand, &ArgvVerb, &ArgvValue)> = Vec::new();
    for entry in ARGV_SPEC {
        for value in entry.values {
            bare.push((entry, value));
        }
        for verb in entry.verbs {
            for value in verb.values {
                verbed.push((entry, verb, value));
            }
        }
    }
    if !bare.is_empty() {
        out.push_str("\x20   case \"$cmd/$prev\" in\n");
        for (entry, value) in &bare {
            out.push_str(&format!(
                "\x20       {}/{} ) match=({}); _describe -t values 'wisp' match; return ;;\n",
                entry.name,
                value.flag,
                value.candidates.join(" ")
            ));
        }
        out.push_str("\x20   esac\n");
    }
    if !verbed.is_empty() {
        out.push_str("\x20   case \"$cmd/$verb/$prev\" in\n");
        for (entry, verb, value) in &verbed {
            out.push_str(&format!(
                "\x20       {}/{}/{} ) match=({}); _describe -t values 'wisp' match; return ;;\n",
                entry.name,
                verb.name,
                value.flag,
                value.candidates.join(" ")
            ));
        }
        out.push_str("\x20   esac\n");
    }
    // Positional values past a verb: count the non-flag words since
    // the verb, so flags never shift the positions.
    let verbed_positionals: Vec<(&ArgvCommand, &ArgvVerb, &ArgvPositional)> = ARGV_SPEC
        .iter()
        .flat_map(|entry| {
            entry
                .verbs
                .iter()
                .flat_map(move |verb| verb.positionals.iter().map(move |pos| (entry, verb, pos)))
        })
        .collect();
    if !verbed_positionals.is_empty() {
        out.push_str(
            "\x20   case \"${words[CURRENT]}\" in\n\
             \x20       -* ) ;;\n\
             \x20       * )\n\
             \x20           local _wisp_n=0 _wisp_i=4\n\
             \x20           while (( _wisp_i < CURRENT )); do\n\
             \x20               case \"${words[_wisp_i]}\" in -* ) ;; * ) _wisp_n=$((_wisp_n + 1)) ;; esac\n\
             \x20               (( _wisp_i++ ))\n\
             \x20           done\n\
             \x20           case \"$cmd/$verb/$_wisp_n\" in\n",
        );
        for (entry, verb, pos) in &verbed_positionals {
            out.push_str(&format!(
                "\x20               {}/{}/{} ) match=({}); _describe -t values 'wisp' match; return ;;\n",
                entry.name,
                verb.name,
                pos.index - 1,
                pos.candidates.join(" ")
            ));
        }
        out.push_str(
            "\x20           esac\n\
             \x20           ;;\n\
             \x20   esac\n",
        );
    }
    out.push_str("\x20   case \"$cmd/$verb\" in\n");
    for entry in ARGV_SPEC {
        for verb in entry.verbs {
            if verb.flags.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "\x20       {}/{} ) match=({}) ;;\n",
                entry.name,
                verb.name,
                verb.flags.join(" ")
            ));
        }
    }
    out.push_str("\x20   esac\n\x20   case \"$cmd\" in\n");
    for entry in ARGV_SPEC {
        if entry.verbs.is_empty() && !entry.flags.is_empty() {
            out.push_str(&format!(
                "\x20       {} ) match=({}) ;;\n",
                entry.name,
                entry.flags.join(" ")
            ));
        }
    }
    out.push_str(
        "\x20   esac\n\
         \x20   (( $#match )) && _describe -t words 'wisp' match\n\
         }\n\
         (( $+functions[compdef] )) && compdef _wisp wisp\n\
         true\n",
    );
    out
}

/// The completion script for fish, generated from [`ARGV_SPEC`].
///
/// One `complete` line per position: commands while no subcommand is
/// on the line, verbs while the command is on it but no verb is, and
/// a verb's flags once both are. Closed value sets add their own
/// lines: a flag's values while it is the previous word, a
/// positional's values while the command (and verb) are on the line
/// but none of the values is yet. File completion stays on as the
/// fallback, so path positions still complete paths.
pub fn render_fish() -> String {
    let mut out = String::from(
        "# wisp completion for fish. Generated by `wisp completion fish` from the\n\
         # argv spec in crates/cli/src/argv_spec.rs — do not edit; regenerate.\n\
         # Install: wisp completion fish > ~/.config/fish/completions/wisp.fish\n",
    );
    let commands: Vec<&str> = ARGV_SPEC.iter().map(|entry| entry.name).collect();
    out.push_str(&format!(
        "complete -c wisp -n '__fish_use_subcommand' -a '{}'\n\
         complete -c wisp -n '__fish_use_subcommand' -s h -l help\n\
         complete -c wisp -n '__fish_use_subcommand' -s V -l version\n",
        commands.join(" ")
    ));
    for entry in ARGV_SPEC {
        if entry.verbs.is_empty() {
            if !entry.flags.is_empty() {
                out.push_str(&format!(
                    "complete -c wisp -n '__fish_seen_subcommand_from {}' -a '{}'\n",
                    entry.name,
                    entry.flags.join(" ")
                ));
            }
            continue;
        }
        let verbs: Vec<&str> = entry.verbs.iter().map(|verb| verb.name).collect();
        out.push_str(&format!(
            "complete -c wisp -n '__fish_seen_subcommand_from {}; and not __fish_seen_subcommand_from {}' -a '{}'\n",
            entry.name,
            verbs.join(" "),
            verbs.join(" ")
        ));
        for verb in entry.verbs {
            if verb.flags.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "complete -c wisp -n '__fish_seen_subcommand_from {}; and __fish_seen_subcommand_from {}' -a '{}'\n",
                entry.name,
                verb.name,
                verb.flags.join(" ")
            ));
        }
    }
    // Closed value sets. Flag values fire while the flag is the
    // previous word; positional values fire while their values are
    // not on the line yet, so a filled position stops offering.
    for entry in ARGV_SPEC {
        for value in entry.values {
            out.push_str(&format!(
                "complete -c wisp -n '__fish_seen_subcommand_from {}; and __fish_prev_arg_in {}' -a '{}'\n",
                entry.name,
                value.flag,
                value.candidates.join(" ")
            ));
        }
        for pos in entry.positionals {
            out.push_str(&format!(
                "complete -c wisp -n '__fish_seen_subcommand_from {}; and not __fish_seen_subcommand_from {}' -a '{}'\n",
                entry.name,
                pos.candidates.join(" "),
                pos.candidates.join(" ")
            ));
        }
        for verb in entry.verbs {
            for value in verb.values {
                out.push_str(&format!(
                    "complete -c wisp -n '__fish_seen_subcommand_from {}; and __fish_seen_subcommand_from {}; and __fish_prev_arg_in {}' -a '{}'\n",
                    entry.name,
                    verb.name,
                    value.flag,
                    value.candidates.join(" ")
                ));
            }
            for pos in verb.positionals {
                out.push_str(&format!(
                    "complete -c wisp -n '__fish_seen_subcommand_from {}; and __fish_seen_subcommand_from {}; and not __fish_seen_subcommand_from {}' -a '{}'\n",
                    entry.name,
                    verb.name,
                    pos.candidates.join(" "),
                    pos.candidates.join(" ")
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::ARGV_SPEC;
    use cli::command_registry::{CommandId, CommandRegistry, InvocationSource};

    /// The spec covers the supported argv commands. The fullscreen
    /// compatibility alias is intentionally absent.
    #[test]
    fn spec_covers_wispry_argv_command() {
        let registry = CommandRegistry::builtins().expect("built-in registry");
        let mut missing = Vec::new();
        for spec in registry.specs() {
            let argv = matches!(spec.surface.as_str(), "argv" | "argv+session");
            let listed = ARGV_SPEC.iter().any(|entry| entry.name == spec.canonical);
            if spec.id == CommandId::Tui {
                assert!(!listed, "the compatibility alias stays out of completion");
            } else if argv && !listed {
                missing.push(spec.canonical.to_string());
            }
        }
        assert!(
            missing.is_empty(),
            "the argv spec omits commands the registry resolves: {missing:?}"
        );
    }

    /// Every spec entry resolves in the registry from a shell: a spec
    /// entry for a command that no longer resolves is stale completion.
    #[test]
    fn spec_names_resolve_in_the_registry() {
        let registry = CommandRegistry::builtins().expect("built-in registry");
        for entry in ARGV_SPEC {
            let invocation = registry
                .resolve_argv(&[entry.name.to_string()])
                .unwrap_or_else(|error| {
                    panic!("spec entry {:?} no longer resolves: {error}", entry.name)
                });
            assert_eq!(
                invocation.source,
                InvocationSource::Argv,
                "spec entry {:?} resolves from a shell",
                entry.name
            );
        }
    }

    /// The value sets complete what the parsers accept: providers
    /// are the wire table's names, levels parse as sandbox levels,
    /// langs as plugin langs. A value the parser refuses would
    /// complete a word the command rejects.
    #[test]
    fn providers_match_the_table() {
        let table: Vec<&str> = provider::known_providers()
            .iter()
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(
            super::PROVIDERS,
            table.as_slice(),
            "the completed providers are the wire table's names, in order"
        );
    }

    #[test]
    fn sandbox_levels_parse() {
        for level in super::SANDBOX_LEVELS {
            crate::session::Sandbox::parse(level)
                .unwrap_or_else(|_| panic!("the completed level {level:?} parses"));
        }
        assert!(
            crate::session::Sandbox::parse("jail").is_err(),
            "the parser still refuses what the script omits"
        );
    }

    #[test]
    fn plugin_langs_parse() {
        for lang in super::PLUGIN_LANGS {
            crate::plugin::PluginLang::parse(lang)
                .unwrap_or_else(|_| panic!("the completed lang {lang:?} parses"));
        }
        assert!(
            crate::plugin::PluginLang::parse("go").is_err(),
            "the parser still refuses what the script omits"
        );
    }

    /// The table is well-formed: names unique, flags flagged, verbs
    /// not, nothing empty. A malformed entry would generate a script
    /// that completes nonsense.
    #[test]
    fn spec_entries_are_well_formed() {
        let mut names = std::collections::BTreeSet::new();
        for entry in ARGV_SPEC {
            assert!(!entry.name.is_empty(), "no empty command names");
            assert!(
                names.insert(entry.name),
                "command {:?} listed twice",
                entry.name
            );
            assert!(
                entry.verbs.is_empty() || entry.flags.is_empty(),
                "command {:?} has both verbs and flags; verbs carry the flags",
                entry.name
            );
            let mut verbs = std::collections::BTreeSet::new();
            for verb in entry.verbs {
                assert!(!verb.name.is_empty(), "no empty verb names");
                assert!(
                    !verb.name.starts_with('-'),
                    "verb {:?} is not a flag",
                    verb.name
                );
                assert!(
                    verbs.insert(verb.name),
                    "command {:?} lists verb {:?} twice",
                    entry.name,
                    verb.name
                );
                for flag in verb.flags {
                    assert!(
                        flag.starts_with('-'),
                        "command {:?} verb {:?} flag {flag:?} starts with a dash",
                        entry.name,
                        verb.name
                    );
                }
            }
            for flag in entry.flags {
                assert!(
                    flag.starts_with('-'),
                    "command {:?} flag {flag:?} starts with a dash",
                    entry.name
                );
            }
            // A value set names a listed flag and offers something;
            // a positional names a 1-based index, once per scope.
            for value in entry.values {
                assert!(
                    entry.flags.contains(&value.flag),
                    "command {:?} values an unlisted flag {:?}",
                    entry.name,
                    value.flag
                );
                assert!(
                    !value.candidates.is_empty(),
                    "command {:?} flag {:?} offers no values",
                    entry.name,
                    value.flag
                );
            }
            let mut indices = std::collections::BTreeSet::new();
            for pos in entry.positionals {
                assert!(
                    pos.index >= 1,
                    "command {:?} positional index starts at 1",
                    entry.name
                );
                assert!(
                    indices.insert(pos.index),
                    "command {:?} lists positional {} twice",
                    entry.name,
                    pos.index
                );
                assert!(
                    !pos.candidates.is_empty(),
                    "command {:?} positional {} offers no values",
                    entry.name,
                    pos.index
                );
            }
            for verb in entry.verbs {
                for value in verb.values {
                    assert!(
                        verb.flags.contains(&value.flag),
                        "command {:?} verb {:?} values an unlisted flag {:?}",
                        entry.name,
                        verb.name,
                        value.flag
                    );
                    assert!(
                        !value.candidates.is_empty(),
                        "command {:?} verb {:?} flag {:?} offers no values",
                        entry.name,
                        verb.name,
                        value.flag
                    );
                }
                let mut vindices = std::collections::BTreeSet::new();
                for pos in verb.positionals {
                    assert!(
                        vindices.insert(pos.index),
                        "command {:?} verb {:?} lists positional {} twice",
                        entry.name,
                        verb.name,
                        pos.index
                    );
                }
            }
        }
    }
}
