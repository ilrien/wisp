//! Wisp CLI: binary wiring for the core, terminal, web and headless hosts.
//!
//! The local browser companion is loopback-only and serves the static shell
//! from `dist/web`; session projection work follows the contract in
//! `docs/design/web-companion-v0.md`.

//!
//! The `session/` subdirectory is intentionally absent: a 2026-10-14 audit
//! found its files undeclared by any mod statement and therefore not
//! compiled. Do not recreate it without first declaring the modules here
//! and resolving the missing `SessionView::set_mask_input` API the picker
//! depends on. See `docs/design/pi-terminal-parity.md`.

mod agents;
mod answer;
mod argv_spec;
mod branch;
mod callargs;
mod cmd;
mod command_contrib;
mod complete;
mod doctor;
mod events;
mod export_html;
mod export_md;
mod external_auth;
mod external_editor;
mod fanout;
mod find;
mod fleet;
mod goals;
mod history;
mod keybindings;
mod loadout;
mod mcp;
mod memory;
mod oauth;
mod paint;
mod plain;
mod plugin;
mod plugin_lifecycle;
mod plugin_provider;
mod queue;
mod recall;
mod recovery;
mod repo;
mod report;
mod result_schema;
mod session;
mod share;
mod spend;
mod steer;
mod stop;
mod summary;
#[cfg(feature = "tui")]
mod tui;
mod turn;
mod ui;
mod web;
mod web_state;
mod worktree;

use cli::command_registry::{
    CommandError, CommandId, CommandRegistry, InvocationSource, EXEC_USAGE,
};
use plugin_lifecycle::{diagnostic, install_error_stage, recovery_member, LifecycleStage};
use std::path::{Path, PathBuf};

/// Resolve one path-position token: a leading dash is a flag, never
/// a path. `--help`/`-h` prints this command's usage line and exits 0;
/// any other dash token names itself as an unknown flag and falls into
/// the full usage with exit 2. Before this, `wisp chat --help` minted a
/// `--help` directory; now no dash token can become a path.
fn argv_path(token: String, command: &str, usage_line: &str) -> PathBuf {
    argv_flag_check(&token, command, usage_line);
    PathBuf::from(token)
}

/// The refusal half of [`argv_path`], for sites that keep the token as
/// a `String`: exits on a flag, returns on a path.
fn argv_flag_check(token: &str, command: &str, usage_line: &str) {
    if token == "--help" || token == "-h" {
        println!("usage: {usage_line}");
        std::process::exit(0);
    }
    if token.starts_with('-') {
        eprintln!("wisp {command}: unknown flag {token:?}");
        usage();
    }
}

fn usage() -> ! {
    eprintln!("usage: wisp [chat [session-root]]");
    eprintln!("       wisp web [workspace-root] [--port <port>] [--demo]");
    eprintln!("       {}", EXEC_USAGE);
    eprintln!("       {}", doctor::USAGE);
    eprintln!("       wisp usage [session-root]");
    eprintln!("       wisp state [session-root]");
    eprintln!("       wisp report [session-root] [--out <file>]");
    eprintln!(
        "       wisp recall [--session-root <dir>] [--budget-kb <n>] [--provider <p>] [--model <m>] [--dry-run] <question>"
    );
    eprintln!("       wisp fanout <session-root> <workers> <task words...>");
    eprintln!("       wisp fleet run --dir <dir> [--sessions N] [--turns M] [--tools a,b] [--project <repo>]");
    eprintln!(
        "       wisp fleet status --dir <dir> [--table] [--follow] [--poll-ms <milliseconds>]"
    );
    eprintln!("       wisp fleet promote --dir <dir> <session>");
    eprintln!("       wisp worker --session-root <dir> --session <id>");
    eprintln!("       wisp login <provider> [base-url] < key.txt");
    eprintln!("       wisp login --oauth <provider> --device-url <u> --token-url <u> --client-id <id> [--scope <s>]");
    eprintln!("       wisp auth check [provider]");
    eprintln!("       wisp models <provider> [--refresh]");
    eprintln!("       wisp default <provider> <model>");
    eprintln!("       wisp logout <provider>");
    eprintln!("       wisp skills list [skill-root]");
    eprintln!("       wisp skills install <local-dir> [skill-root] [--replace]");
    eprintln!(
        "       wisp skills run <skill> <tool> [skill-root] [--params <json>] [--timeout <secs>]"
    );
    eprintln!("       wisp plugin new <name> <dir> [--lang rust|typescript|python]");
    eprintln!("       wisp plugin dev [dir] [--watch]");
    eprintln!("       wisp plugin trace <binary> <frames-file> [--timeout <secs>]");
    eprintln!("       wisp plugin package [--release] <project-dir> <out-dir> [--cargo-bin <path>] [--tar-bin <path>] [--target <triple>]");
    eprintln!("       wisp plugin add <local-path> --name <n> [plugins-dir] [--replace]");
    eprintln!("       wisp plugin add --cargo <project-dir> --name <n> [plugins-dir] [--replace] [--cargo-bin <path>]");
    eprintln!("       wisp plugin add --bundle <file> --sha256 <hex> --name <n> [plugins-dir] [--replace] [--tar-bin <path>]");
    eprintln!("       wisp plugin list [plugins-dir]");
    eprintln!("       wisp plugin status <name> [plugins-dir]");
    eprintln!("       wisp plugin update <name> <local-path> [plugins-dir]");
    eprintln!("       wisp plugin remove <name> [plugins-dir]");
    eprintln!("       wisp plugin approve-build <name> [plugins-dir]");
    eprintln!("       wisp plugin enable|disable <name> [plugins-dir]");
    eprintln!("       wisp plugin loadout");
    eprintln!("       wisp replay <session-segments-dir> <session-id>");
    eprintln!("       wisp run --headless <session-root> [session-id]");
    eprintln!("       wisp list <session-segments-dir>");
    eprintln!("       wisp resume --headless <session-root> <session-id>");
    eprintln!("       wisp eval run <fixtures-dir>");
    eprintln!("       wisp mcp probe [--call <tool> [--args <json>]] -- <binary> [args...]");
    eprintln!(
        "       wisp share keygen|export|verify|import|trust-add|trust-list|trust-remove ..."
    );
    eprintln!("       wisp goals status [session-root] [--json]");
    eprintln!("       wisp goals progress [session-root] [--json]");
    eprintln!("       wisp goals cursor [session-root] [--json]");
    eprintln!("       wisp goals quarantine [session-root]");
    eprintln!("       wisp queue run <queue-file> [--session-root <dir>] [--name <queue>] [--events <path>] [--retry-unknown]");
    eprintln!("       wisp events --dir <session-root> --session <id> [--after <sequence>] [--follow] [--poll-ms <milliseconds>]");
    eprintln!("       wisp steer --dir <session-root> --session <id> <message>");
    eprintln!("       wisp cmd --dir <session-root> --session <id> <command>");
    eprintln!("       wisp worktree <add|list|merge|remove> [--project <dir>] [--name <name>]");
    eprintln!("       wisp queue status [session-root] [--name <queue>] [--json]");
    eprintln!("       wisp answer --dir <session-root> --session <id> <qid> <y|n>");
    eprintln!(
        "       wisp ui --dir <session-root> --session <id> [--follow] [--poll-ms <milliseconds>]"
    );
    eprintln!("       wisp completion <bash|zsh|fish>");
    eprintln!("       wisp changes [status|staged|unstaged] [path] | wisp review [path]");
    eprintln!("Run `wisp` in a terminal for the local browser companion.");
    eprintln!("`wisp chat` opens the prompt loop. `wisp tui` opens the terminal interface. `wisp exec` runs one pipe-safe turn.");
    std::process::exit(2);
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let registry = CommandRegistry::builtins().unwrap_or_else(|error| {
        eprintln!("command registry failed: {error}");
        std::process::exit(2);
    });
    let invocation = match registry.resolve_argv(&argv) {
        Ok(invocation) => invocation,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let implicit = invocation.implicit;
    let mut args = invocation.args.into_iter();
    match invocation.id {
        CommandId::Version => println!("wisp {}", env!("CARGO_PKG_VERSION")),
        CommandId::Help => print!("{}", registry.help()),
        CommandId::Completion => {
            let (shell, extra) = (args.next(), args.next());
            let (Some(shell), None) = (shell, extra) else {
                usage();
            };
            const LINE: &str = "wisp completion <bash|zsh|fish>";
            argv_flag_check(&shell, "completion", LINE);
            match shell.as_str() {
                "bash" => print!("{}", argv_spec::render_bash()),
                "zsh" => print!("{}", argv_spec::render_zsh()),
                "fish" => print!("{}", argv_spec::render_fish()),
                _ => {
                    eprintln!(
                        "wisp completion: unknown shell {shell:?}; expected bash, zsh, or fish"
                    );
                    std::process::exit(2);
                }
            }
        }
        CommandId::Recall => {
            let rest: Vec<String> = args.collect();
            let mut root = std::path::PathBuf::from(".wisp-chat");
            let mut budget_kb = recall::RECALL_BUDGET_BYTES / 1024;
            let mut provider = None;
            let mut model = None;
            let mut dry_run = false;
            let mut baseline = false;
            // The context policy, named per question rather than chosen
            // silently by the harness: whole journal, or a compression of
            // it. Same session, same question, two answers on purpose.
            // (`memory` already means remembered facts — `/memory` — so
            // this knob is named for what it decides: the context.)
            let mut context_mode = "whole";
            // Include the board's worker journals: a coordinator reading
            // its whole team, not a summary of each worker.
            let mut with_children = false;
            let mut question: Vec<String> = Vec::new();
            let mut index = 0;
            while index < rest.len() {
                match rest[index].as_str() {
                    "--help" | "-h" => {
                        println!(
                            "usage: wisp recall [--session-root <dir>] [--budget-kb <n>] \
                             [--provider <p>] [--model <m>] [--dry-run] \\
                             [--children] [--context whole|summary] \\
                             [--baseline summary] <question>"
                        );
                        return;
                    }
                    "--dry-run" => dry_run = true,
                    "--children" => with_children = true,
                    "--context" => {
                        index += 1;
                        match rest.get(index).map(String::as_str) {
                            Some("whole") => context_mode = "whole",
                            Some("summary") => context_mode = "summary",
                            _ => {
                                eprintln!("wisp recall: --context takes whole or summary");
                                std::process::exit(2);
                            }
                        }
                    }
                    "--baseline" => {
                        index += 1;
                        match rest.get(index).map(String::as_str) {
                            Some("summary") => baseline = true,
                            _ => {
                                eprintln!("wisp recall: --baseline takes one value: summary");
                                std::process::exit(2);
                            }
                        }
                    }
                    "--session-root" | "--budget-kb" | "--provider" | "--model" => {
                        let flag = rest[index].clone();
                        index += 1;
                        let Some(value) = rest.get(index) else {
                            eprintln!("wisp recall: {flag} needs a value");
                            std::process::exit(2);
                        };
                        match flag.as_str() {
                            "--session-root" => root = std::path::PathBuf::from(value),
                            "--budget-kb" => {
                                budget_kb = value.parse::<u64>().unwrap_or_else(|_| {
                                    eprintln!("wisp recall: --budget-kb must be a number");
                                    std::process::exit(2);
                                })
                            }
                            "--provider" => provider = Some(value.clone()),
                            _ => model = Some(value.clone()),
                        }
                    }
                    "--" => {}
                    value if value.starts_with('-') => {
                        eprintln!("wisp recall: unknown flag {value:?}");
                        std::process::exit(2);
                    }
                    value => question.push(value.to_string()),
                }
                index += 1;
            }
            let question = question.join(" ");
            if question.trim().is_empty() {
                eprintln!("wisp recall: name the question to answer from the whole session");
                std::process::exit(2);
            }
            // The model the session itself used, unless the operator names
            // one: a recall answers questions about *this* journal, so the
            // model that wrote it is the honest default.
            let (default_provider, default_model) =
                session::recall_model(&root).unwrap_or(("openai".to_string(), String::new()));
            let provider = provider.unwrap_or(default_provider);
            let model = model.unwrap_or(default_model);
            // The journals this one question reads: this session, and with
            // `--children` every worker journal the board started beside it.
            let mut roots = vec![root.clone()];
            if with_children {
                let kids = recall::children(&root);
                if kids.is_empty() {
                    eprintln!(
                        "wisp recall: no worker journals beside {} — start a task on the board first \
                         (worker journals are named {}-board-<id>)",
                        root.display(),
                        root.file_name().and_then(|n| n.to_str()).unwrap_or(".wisp-chat")
                    );
                }
                roots.extend(kids.iter().cloned());
            }
            let plan = recall::plan_sessions(&roots, &question, budget_kb.saturating_mul(1024))
                .unwrap_or_else(|error| {
                    eprintln!("wisp recall: {error}");
                    std::process::exit(3);
                });
            let mut out = std::io::stdout();
            let mut err = std::io::stderr();
            if dry_run {
                let _ = recall::report(&plan, &provider, &model, true, &mut out, &mut err);
                return;
            }
            if model.trim().is_empty() {
                eprintln!("wisp recall: no model is recorded for this session — pass --model <id>");
                std::process::exit(2);
            }
            let adapter = recall::adapter(&provider).unwrap_or_else(|error| {
                eprintln!("wisp recall: {error}");
                std::process::exit(2);
            });
            let ask = |request: &provider::ChatRequest, echo: bool| -> String {
                let cancel = provider::CancelFlag::new();
                let mut text = String::new();
                let mut failure = None;
                let finish = adapter.stream(request, &cancel, &mut |chunk| {
                    if let provider::Chunk::Text(fragment) = chunk {
                        text.push_str(&fragment);
                        if echo {
                            use std::io::Write as _;
                            print!("{fragment}");
                            let _ = std::io::stdout().flush();
                        }
                    }
                });
                if let Err(error) = finish {
                    failure = Some(error.to_string());
                }
                if let Some(error) = failure {
                    eprintln!("\neve recall: {error}");
                    std::process::exit(1);
                }
                text
            };
            let mut summary_len = 0u64;
            let answer = if context_mode == "summary" && !baseline {
                // The ordinary harness, chosen out loud: compress, then
                // answer from the compression. The receipt says how much of
                // the session survived, because that is the trade the
                // operator just made.
                eprintln!(
                    "context: summary · compressing {} first (request 1 of 2)…",
                    recall::human(plan.transcript_bytes)
                );
                let summary = ask(&recall::summary_request(&plan, &model), false);
                summary_len = summary.len() as u64;
                if summary.trim().is_empty() {
                    eprintln!("wisp recall: the model wrote no summary; nothing to answer from");
                    std::process::exit(1);
                }
                eprintln!(
                    "context: summary kept {:.1}% of the session ({} → {})",
                    recall::kept_percent(plan.transcript_bytes, summary.len() as u64),
                    recall::human(plan.transcript_bytes),
                    recall::human(summary.len() as u64)
                );
                ask(&recall::baseline_request(&summary, &question, &model), true)
            } else if baseline {
                // The comparison the angle rests on: the same session, the
                // same question, once from a compression of it and once
                // from all of it. Three requests, and each one is named.
                eprintln!(
                    "baseline: compressing {} of session first (request 1 of 3)…",
                    recall::human(plan.transcript_bytes)
                );
                let summary = ask(&recall::summary_request(&plan, &model), false);
                summary_len = summary.len() as u64;
                if summary.trim().is_empty() {
                    eprintln!("wisp recall: the model wrote no summary; nothing to compare");
                    std::process::exit(1);
                }
                println!("── baseline · answer from the compressed session ──");
                let from_summary =
                    ask(&recall::baseline_request(&summary, &question, &model), true);
                if !from_summary.ends_with('\n') {
                    println!();
                }
                eprintln!(
                    "baseline kept {:.1}% of the session ({} → {}, request 2 of 3)",
                    recall::kept_percent(plan.transcript_bytes, summary.len() as u64),
                    recall::human(plan.transcript_bytes),
                    recall::human(summary.len() as u64)
                );
                println!("\n── recall · answer from the whole session ──");
                ask(&recall::request(&plan, &model), true)
            } else {
                ask(&recall::request(&plan, &model), true)
            };
            if !answer.ends_with('\n') {
                println!();
            }
            if context_mode == "summary" && !baseline {
                eprintln!(
                    "context: summary · 2 requests · answered from {:.1}% of the session · \
                     {provider}/{model}",
                    recall::kept_percent(plan.transcript_bytes, summary_len)
                );
            } else {
                eprintln!("{}", plan.receipt(&provider, &model));
            }
            if baseline {
                // Three requests were made, so a bare "1 request" receipt
                // would be true of one leg and misleading about the run.
                eprintln!(
                    "comparison · 3 requests · baseline answered from {:.1}% of the session · \
                     recall answered from all of it",
                    recall::kept_percent(plan.transcript_bytes, summary_len)
                );
            }
        }
        CommandId::Web => {
            let rest: Vec<String> = args.collect();
            let mut root = None;
            let mut port = 4173_u16;
            let mut demo = false;
            let mut index = 0;
            while index < rest.len() {
                match rest[index].as_str() {
                    "--help" | "-h" => {
                        println!("usage: wisp web [workspace-root] [--port <port>] [--demo]");
                        return;
                    }
                    "--demo" => demo = true,
                    "--port" => {
                        index += 1;
                        let Some(value) = rest.get(index) else {
                            usage()
                        };
                        port = value.parse().unwrap_or_else(|_| {
                            eprintln!("wisp web: --port must be a number");
                            std::process::exit(2);
                        });
                    }
                    value if value.starts_with('-') => {
                        eprintln!("wisp web: unknown flag {value:?}");
                        usage();
                    }
                    value => {
                        if root.is_some() {
                            usage();
                        }
                        root = Some(argv_path(
                            value.to_string(),
                            "web",
                            "wisp web [workspace-root] [--port <port>] [--demo]",
                        ));
                    }
                }
                index += 1;
            }
            web::run(
                root.as_deref().unwrap_or_else(|| Path::new(".")),
                port,
                demo,
            );
        }
        CommandId::Chat => {
            let (dir, extra) = (args.next(), args.next());
            if extra.is_some() {
                usage();
            }
            let root = dir
                .map(|dir| argv_path(dir, "chat", "wisp [chat [session-root]]"))
                .unwrap_or_else(|| PathBuf::from(".wisp-chat"));
            let root = root.as_path();
            // A bare `wisp` is the browser opener. It stays loopback-only
            // and chooses an ephemeral port so repeated local launches do
            // not collide. `wisp chat` names the line loop explicitly,
            // while `wisp tui` remains available for terminal operators.
            //
            // The line loop owns every other arrangement — a pipe, a
            // redirect, a script — and it stays byte-for-byte the
            // same contract: one prompt in, one settled result out,
            // no escape sequence ever.
            use std::io::IsTerminal;
            if implicit && std::io::stdin().is_terminal() && std::io::stdout().is_terminal() {
                web::run(Path::new("."), 0, false);
            } else {
                run_plain(root);
            }
        }
        CommandId::Tui => {
            let (dir, extra) = (args.next(), args.next());
            if extra.is_some() {
                usage();
            }
            let root = dir
                .map(|dir| argv_path(dir, "tui", "wisp tui [session-root]"))
                .unwrap_or_else(|| PathBuf::from(".wisp-chat"));
            run_tui(root.as_path());
        }
        CommandId::Exec => {
            let rest: Vec<String> = args.collect();
            let parsed = match parse_exec_args(&rest) {
                Ok(parsed) => parsed,
                Err(ExecParseError::Help) => {
                    println!("usage: {EXEC_USAGE}");
                    println!("  --provider <name>         select a configured provider explicitly");
                    println!("  --model <id>              select a model id explicitly");
                    println!(
                        "  --max-budget-usd          Strict ceiling. Reserves a bounded canonical Anthropic API-key route; other routes refuse."
                    );
                    println!(
                        "  --stop-after-budget-usd   Estimated threshold checked between requests. One request can exceed it."
                    );
                    println!("  --demo                    labeled local echo");
                    println!(
                        "  --output-schema <path>    validate the completed final reply as JSON against a bounded schema (with --format final-json)"
                    );
                    println!(
                        "  Tools run unattended by default. Use /policy ask to require approval."
                    );
                    return;
                }
                Err(ExecParseError::FullUsage) => usage(),
                Err(ExecParseError::DirectExit2(message)) => {
                    eprintln!("{message}");
                    std::process::exit(2);
                }
                Err(ExecParseError::ExecUsage(reason)) => exec_usage(&reason),
            };
            let output_schema = match parsed.output_schema.as_deref() {
                Some(path) => match result_schema::ResultSchema::load(Path::new(path)) {
                    Ok(schema) => Some(schema),
                    Err(error) => {
                        eprintln!("wisp exec: {error}");
                        std::process::exit(2);
                    }
                },
                None => None,
            };
            run_exec(
                Path::new(parsed.root.as_deref().unwrap_or(".wisp-chat")),
                parsed.level,
                parsed.budget,
                parsed.format,
                parsed.demo,
                parsed.provider.as_deref(),
                parsed.model.as_deref(),
                &parsed.prompt,
                output_schema.as_ref(),
            );
        }
        CommandId::Login => {
            let rest: Vec<String> = args.collect();
            if rest.iter().any(|arg| arg == "--oauth") {
                run_oauth_login(&rest);
                return;
            }
            let mut items = rest.into_iter();
            let (provider, base_url, extra) = (items.next(), items.next(), items.next());
            let (Some(provider), extra) = (provider, extra) else {
                usage();
            };
            if extra.is_some() {
                usage();
            }
            run_login(&provider, base_url.as_deref());
        }
        CommandId::Auth => {
            let rest: Vec<String> = args.collect();
            match rest
                .iter()
                .map(|arg| arg.as_str())
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["check"] => run_auth_check(None),
                ["check", provider] => run_auth_check(Some(provider)),
                _ => usage(),
            }
        }
        CommandId::Default => {
            let (provider, model, extra) = (args.next(), args.next(), args.next());
            let (Some(provider), Some(model), None) = (provider, model, extra) else {
                usage();
            };
            run_default(&provider, &model);
        }
        CommandId::Logout => {
            let (provider, extra) = (args.next(), args.next());
            let Some(provider) = provider else {
                usage();
            };
            if extra.is_some() {
                usage();
            }
            run_logout(&provider);
        }
        CommandId::Usage => {
            let (dir, extra) = (args.next(), args.next());
            if extra.is_some() {
                usage();
            }
            let dir = dir
                .map(|dir| argv_path(dir, "usage", "wisp usage [session-root]"))
                .unwrap_or_else(|| PathBuf::from(".wisp-chat"));
            run_usage(&dir);
        }
        CommandId::State => {
            let (dir, extra) = (args.next(), args.next());
            if extra.is_some() {
                usage();
            }
            let dir = dir
                .map(|dir| argv_path(dir, "state", "wisp state [session-root]"))
                .unwrap_or_else(|| PathBuf::from(".wisp-chat"));
            run_state(&dir);
        }
        CommandId::Report => {
            let rest: Vec<String> = args.collect();
            const LINE: &str = "wisp report [session-root] [--out <file>]";
            let (dir, out) = match rest.as_slice() {
                [] => (PathBuf::from(".wisp-chat"), None),
                [dir] if dir != "--out" => (argv_path(dir.clone(), "report", LINE), None),
                [flag, path] if flag == "--out" => {
                    argv_flag_check(path, "report", LINE);
                    (PathBuf::from(".wisp-chat"), Some(path.clone()))
                }
                [dir, flag, path] if flag == "--out" => {
                    argv_flag_check(path, "report", LINE);
                    (argv_path(dir.clone(), "report", LINE), Some(path.clone()))
                }
                _ => usage(),
            };
            run_report(&dir, out.as_deref());
        }
        CommandId::Changes => {
            let rest: Vec<String> = args.collect();
            let invoked = argv.first().map(String::as_str).unwrap_or("");
            run_changes_or_review(invoked, &rest);
        }
        CommandId::Models => {
            let rest: Vec<String> = args.collect();
            let (provider, force_refresh) = match rest
                .iter()
                .map(|arg| arg.as_str())
                .collect::<Vec<_>>()
                .as_slice()
            {
                [provider] => (*provider, false),
                [provider, "--refresh"] => (*provider, true),
                _ => usage(),
            };
            run_models(provider, force_refresh);
        }
        CommandId::Skills => run_skills(args),
        CommandId::Plugin => run_plugin(args),
        CommandId::Replay => {
            let (dir, session, extra) = (args.next(), args.next(), args.next());
            let (Some(dir), Some(session), None) = (dir, session, extra) else {
                usage();
            };
            replay(
                &argv_path(
                    dir,
                    "replay",
                    "wisp replay <session-segments-dir> <session-id>",
                ),
                &session,
            );
        }
        CommandId::Run => {
            let (flag, dir, session, extra) = (args.next(), args.next(), args.next(), args.next());
            let (Some("--headless"), Some(dir), session, None) =
                (flag.as_deref(), dir, session, extra)
            else {
                usage();
            };
            run_headless(
                &argv_path(
                    dir,
                    "run",
                    "wisp run --headless <session-root> [session-id]",
                ),
                session.as_deref(),
                false,
            );
        }
        CommandId::List => {
            let (dir, extra) = (args.next(), args.next());
            let (Some(dir), None) = (dir, extra) else {
                usage();
            };
            list(&argv_path(dir, "list", "wisp list <session-segments-dir>"));
        }
        CommandId::Resume => {
            let (flag, dir, session, extra) = (args.next(), args.next(), args.next(), args.next());
            let (Some("--headless"), Some(dir), Some(session), None) =
                (flag.as_deref(), dir, session, extra)
            else {
                usage();
            };
            run_headless(
                &argv_path(
                    dir,
                    "resume",
                    "wisp resume --headless <session-root> <session-id>",
                ),
                Some(&session),
                true,
            );
        }
        CommandId::Eval => {
            let (verb, dir, extra) = (args.next(), args.next(), args.next());
            let (Some("run"), Some(dir), None) = (verb.as_deref(), dir, extra) else {
                usage();
            };
            run_eval(&argv_path(dir, "eval", "wisp eval run <fixtures-dir>"));
        }
        CommandId::Mcp => mcp::run(args.collect()),
        CommandId::Share => share::run(args.collect()),
        CommandId::Goals => goals::run(args.collect()),
        CommandId::Queue => queue::run(args.collect()),
        CommandId::Doctor => std::process::exit(doctor::run(args.as_slice())),
        CommandId::Events => events::run(args.collect()),
        CommandId::Steer => steer::run(args.collect()),
        CommandId::Cmd => cmd::run(args.collect()),
        CommandId::Answer => answer::run(args.collect()),
        CommandId::Ui => ui::run(args.collect()),
        CommandId::Worktree => worktree::run(args.collect()),
        CommandId::Fleet => fleet::run(args.collect()),
        CommandId::Fanout => {
            let rest: Vec<String> = args.collect();
            run_fanout(&rest);
        }
        CommandId::Worker => {
            let rest: Vec<String> = args.collect();
            run_worker(&rest);
        }
        CommandId::Model
        | CommandId::Thinking
        | CommandId::Docs
        | CommandId::Policy
        | CommandId::Trust
        | CommandId::Edit
        | CommandId::Checkpoint
        | CommandId::Restore
        | CommandId::Tree
        | CommandId::Fork
        | CommandId::Clone
        | CommandId::ForkTo
        | CommandId::Compact
        | CommandId::Diff
        | CommandId::Recover
        | CommandId::Find
        | CommandId::Undo
        | CommandId::Loadout
        | CommandId::Tools
        | CommandId::Status
        | CommandId::Styles
        | CommandId::New
        | CommandId::Name
        | CommandId::Copy
        | CommandId::Export
        | CommandId::Import
        | CommandId::Image
        | CommandId::Notify
        | CommandId::Reload
        | CommandId::Hotkeys
        | CommandId::Session
        | CommandId::Quit
        | CommandId::Goal
        | CommandId::Settings
        | CommandId::Agents
        | CommandId::Init
        | CommandId::Redo
        | CommandId::Remember
        | CommandId::Memory
        | CommandId::Cancel => {
            eprintln!(
                "{}",
                CommandError::Unavailable {
                    id: invocation.id,
                    source: InvocationSource::Argv,
                    guidance: "use it from an interactive session",
                }
            );
            std::process::exit(2);
        }
    }
}

fn run_changes_or_review(invoked: &str, args: &[String]) {
    const REVIEW_USAGE: &str =
        "usage: wisp review [path] | wisp review --model [staged|unstaged] [path]";
    const CHANGES_USAGE: &str = "usage: wisp changes [status|staged|unstaged] [path]";
    if matches!(args, [flag] if flag == "--help" || flag == "-h") {
        println!(
            "{}",
            if invoked == "review" {
                REVIEW_USAGE
            } else {
                CHANGES_USAGE
            }
        );
        return;
    }
    if args.first().is_some_and(|arg| arg == "--model") {
        let selection = &args[1..];
        if selection
            .first()
            .is_some_and(|word| !matches!(word.as_str(), "staged" | "unstaged"))
            || selection.iter().any(|word| word.contains(['\n', '\r']))
        {
            eprintln!("usage: wisp review --model [staged|unstaged] [path]");
            std::process::exit(2);
        }
        run_exec(
            Path::new(".wisp-chat"),
            session::SandboxLevel::Off,
            None,
            ExecFormat::Text,
            false,
            None,
            None,
            &format!("/review --model {}", selection.join(" ")),
            None,
        );
        return;
    }
    if invoked == "review" {
        let (path_args, literal) = match args.first() {
            Some(first) if first == "--" => (&args[1..], true),
            _ => (args, false),
        };
        if (!literal && path_args.iter().any(|arg| arg.starts_with('-')))
            || path_args.iter().any(|arg| arg.contains(['\n', '\r']))
        {
            eprintln!("{REVIEW_USAGE}");
            std::process::exit(2);
        }
        let path = path_args.join(" ");
        let tail = if path.is_empty() {
            "unstaged".to_string()
        } else {
            format!("unstaged {path}")
        };
        print_changes("wisp review", &tail);
        return;
    }
    let (mode, path_args): (&str, &[String]) = match args.split_first() {
        None => ("status", &[]),
        Some((mode, rest)) if matches!(mode.as_str(), "status" | "staged" | "unstaged") => {
            (mode.as_str(), rest)
        }
        Some(_) => {
            eprintln!("{CHANGES_USAGE}");
            std::process::exit(2);
        }
    };
    let path_args = match path_args.split_first() {
        Some((first, rest)) if first == "--" => rest,
        _ => path_args,
    };
    if path_args.iter().any(|arg| arg.contains(['\n', '\r'])) {
        eprintln!("{CHANGES_USAGE}");
        std::process::exit(2);
    }
    let path = path_args.join(" ");
    let tail = if path.is_empty() {
        mode.to_string()
    } else {
        format!("{mode} {path}")
    };
    print_changes("wisp changes", &tail);
}

fn print_changes(label: &str, tail: &str) {
    match crate::repo::changes(
        &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        tail,
    ) {
        Ok((title, patch)) => {
            println!("{title}");
            println!("{patch}");
        }
        Err(error) => {
            eprintln!("{label}: {error}");
            std::process::exit(1);
        }
    }
}

/// Makes a message safe to put in a plugin frame. A frame's error message
/// is a token, so a session banner containing a quote, a backslash, a
/// control byte, or non-ASCII text would otherwise turn a worker's honest
/// failure into the transport's generic `invalid_handler_output`.
fn encodable(message: &str) -> String {
    message
        .chars()
        .filter(|c| c.is_ascii_graphic() && *c != '"' && *c != '\\')
        .take(1024)
        .collect()
}

/// `wisp fanout <session-root> <workers> <task words...>`: runs one bounded
/// fan-out of supervised worker agents and prints one line per worker.
///
/// The fan-out writes the session's own handoff journal
/// (`<root>/handoffs`), the same record `/fanout` reads (the retired
/// workbench read it too before `docs/design/web-retirement.md`).
/// It deliberately does *not* open the session's turn loop: a fan-out is
/// not a turn, and taking the session's kernel lock would make it refuse to
/// run against a session an operator is already using.
///
/// Exit 0: every worker completed. Exit 1: a refusal, or at least one
/// worker that did not complete.
fn run_fanout(args: &[String]) {
    if args.len() < 3 {
        usage();
    }
    let root = argv_path(
        args[0].clone(),
        "fanout",
        "wisp fanout <session-root> <workers> <task words...>",
    );
    let count: usize = match args[1].parse() {
        Ok(count) if count >= 1 => count,
        _ => usage(),
    };
    // `--worktrees` is the one word of the task that is a flag: each
    // worker gets its own working tree, so a hundred workers do not
    // fight over one repository's index, its lock file and its branch.
    // It is taken out of the task rather than being a separate
    // argument, because the task is the rest of the line.
    let mut worktrees = false;
    let mut words: Vec<&str> = Vec::new();
    for word in &args[2..] {
        if *word == "--worktrees" {
            worktrees = true;
            continue;
        }
        words.push(word);
    }
    let task = words.join(" ");
    if task.trim().is_empty() {
        usage();
    }
    std::fs::create_dir_all(&root).unwrap_or_else(|error| {
        eprintln!("cannot create session root {}: {error}", root.display());
        std::process::exit(1);
    });
    let launch = fanout::WorkerLaunch::default_launch().unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    let stop = fanoutlib::StopFlag::new();
    // SIGINT (Ctrl-C) is the headless / CLI cancel documented at
    // `docs/design/subagent-fanout-v0.md:169-173`. The handler raises
    // the local stop flag; the supervision layer's
    // `stop_fanout_watch` thread inside `fanout::run` polls it
    // every 20 ms and drives the cooperative cancel + bounded
    // kill ladder for every worker, so the report that follows
    // carries the per-worker `Unknown` cancel terminal the
    // subagent-fanout doc promises. The handler is installed
    // after the pre-run validation above so a refused run does
    // not leave a stale SIGINT installer behind, and it runs on
    // its own thread (the `Signals` iterator blocks on `read`)
    // so the signal is read promptly and forwarded to the stop
    // flag without blocking the main thread.
    #[cfg(unix)]
    {
        let stop_for_signal = stop.clone();
        match signal_hook::iterator::Signals::new([signal_hook::consts::SIGINT]) {
            Ok(mut signals) => {
                std::thread::Builder::new()
                    .name("wisp-fanout-sigint".into())
                    .spawn(move || {
                        // The first signal is what we want; subsequent
                        // SIGINTs are no-ops because the stop flag is
                        // idempotent, and the iterator stays open until
                        // the process exits.
                        if signals.forever().next().is_some() {
                            stop_for_signal.raise();
                        }
                    })
                    .ok();
            }
            Err(error) => eprintln!(
                "wisp fanout: cannot install SIGINT handler: {error}; Ctrl-C will exit the process instead of cancelling the run"
            ),
        }
    }
    let report = fanout::run(
        &root,
        &launch,
        &fanout::specs(count, &task),
        &stop,
        worktrees,
    )
    .unwrap_or_else(|error| {
        eprintln!("wisp fanout: {error}");
        std::process::exit(1);
    });
    for line in fanout::report_lines(&report) {
        println!("{line}");
    }
    if report.unsettled() == 0 {
        std::process::exit(0);
    }
    std::process::exit(1);
}

/// `wisp worker --session-root <dir> --session <id>`: the worker half of a
/// fan-out. A human never starts this; a parent does, through the
/// supervision layer.
///
/// The worker speaks the plugin protocol on stdio and answers one
/// `subagent/run` call by running one bounded turn in its *own* session
/// root. It inherits this user's authority, environment, and working
/// directory: it is a subprocess, not a sandbox (see
/// `docs/design/orchestration-v0.md`).
///
/// A worker that cannot be told where it is refuses. The session root it
/// is given must be named for the identity the parent assigned, because the
/// parent's journaled promise and this process's own journal have to name
/// the same worker.
fn run_worker(args: &[String]) {
    use fanoutlib::{Brief, ERR_BRIEF, ERR_OUTPUT_CAP, ERR_TASK_SHAPE, ERR_TURN, RUN_METHOD};
    use pluginapi::{decode_frame, encode_frame, Payload, PluginProtocol, RpcError};
    use std::io::{BufRead, Write};

    let mut session_root: Option<String> = None;
    let mut session: Option<String> = None;
    let mut worktree: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--session-root" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("wisp worker: --session-root needs a directory");
                    std::process::exit(2);
                };
                session_root = Some(value.clone());
            }
            "--session" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("wisp worker: --session needs an identity");
                    std::process::exit(2);
                };
                session = Some(value.clone());
            }
            "--worktree" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    eprintln!("wisp worker: --worktree needs a name");
                    std::process::exit(2);
                };
                if worktree.is_some() {
                    eprintln!("wisp worker: --worktree given twice");
                    std::process::exit(2);
                }
                worktree = Some(value.clone());
            }
            other => {
                eprintln!("wisp worker: unknown argument {other:?}");
                std::process::exit(2);
            }
        }
        index += 1;
    }
    let (Some(session_root), Some(session)) = (session_root, session) else {
        eprintln!("wisp worker: --session-root <dir> --session <id> are both required");
        std::process::exit(2);
    };
    if corelib::SessionId::new(session.clone()).is_err() {
        eprintln!("wisp worker: {session:?} is not a valid session identity");
        std::process::exit(2);
    }
    let root = Path::new(&session_root);
    // The parent's durable worker identity is the name of the root it
    // allocated. A mismatch means the parent and this process disagree about
    // who this worker is, which is exactly what must never be papered over.
    if root.file_name().and_then(|name| name.to_str()) != Some(session.as_str()) {
        eprintln!(
            "wisp worker: session root {} is not named for worker {session}; refusing to journal under someone else's identity",
            root.display()
        );
        std::process::exit(2);
    }
    // The worker's own working tree, when it was given one: the worker
    // works in it and journals in its own root, so the two never have to
    // be the same place. The tree is made *before* the session opens —
    // it is the session's working directory, not something the session
    // makes for itself.
    if let Some(name) = worktree {
        worktree::enter(&name);
    }
    let live = discover_live(Some(root)).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    let mut chat = session::ChatSession::open(root, live).unwrap_or_else(|error| {
        eprintln!("wisp worker: {error}");
        std::process::exit(1);
    });

    let input = std::io::stdin();
    let mut input = std::io::BufReader::new(input.lock());
    let output = std::io::stdout();
    let mut out = output.lock();
    let mut protocol = PluginProtocol::default();
    loop {
        let mut line = Vec::new();
        match input.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                eprintln!("wisp worker: stdin read failed: {error}");
                std::process::exit(1);
            }
        }
        if line.len() > pluginapi::MAX_FRAME_BYTES as usize {
            eprintln!("wisp worker: oversized frame on stdin");
            std::process::exit(1);
        }
        let frame = match decode_frame(&line) {
            Ok(frame) => frame,
            Err(error) => {
                eprintln!("wisp worker: unreadable frame: {error}");
                std::process::exit(1);
            }
        };
        // A cancel between calls stops the worker cooperatively. A call
        // already running cannot be preempted: the parent's cancel ladder
        // kills the process after its grace, and the parent journals that
        // worker's effects as unknown.
        if let Payload::Event { name, .. } = &frame.payload {
            if name == "eve/cancel" {
                break;
            }
        }
        let reply = protocol.receive(&frame, &[RUN_METHOD], |_, params| {
            let brief = Brief::decode(params).map_err(|error| RpcError {
                code: ERR_BRIEF,
                message: error.to_string(),
            })?;
            // The fresh context is what a worker is allowed to see: the
            // task plus the bounded facts the parent chose to hand over.
            // The composed prompt is the string `exec_turn` will see, so
            // it is the thing the shape guard inspects: a context that
            // begins with `/` or `!` would land in `exec_turn` and run
            // a session command in this worker's session -- including
            // `/fanout`, which would nest a fan-out inside a worker with
            // no depth cap. `brief.context` is public contract and any
            // host may set it, so a worker refuses composed prompts
            // that lead with one. The slash check itself lives in
            // `fanoutlib::composed_prompt_is_task` so the rule and
            // its tests are co-located with the brief contract.
            let prompt = if brief.context.is_empty() {
                String::from_utf8_lossy(&brief.task).into_owned()
            } else {
                format!(
                    "{}\n\n{}",
                    String::from_utf8_lossy(&brief.context),
                    String::from_utf8_lossy(&brief.task)
                )
            };
            if !fanoutlib::composed_prompt_is_task(&prompt) {
                // The message is a fixed shape, not the brief: an error
                // message has to be an encodable token, and brief bytes are
                // untrusted text that need not be one.
                return Err(RpcError {
                    code: ERR_TASK_SHAPE,
                    message: "a worker brief must be a task, not a session command".to_string(),
                });
            }
            let reply = chat.exec_turn(&prompt).map_err(|reason| RpcError {
                code: ERR_TURN,
                message: encodable(&reason),
            })?;
            // One call, one bounded answer: a worker that would overflow
            // the call cap says so instead of being truncated by the host.
            if reply.len() > pluginapi::MAX_FRAME_BYTES as usize {
                return Err(RpcError {
                    code: ERR_OUTPUT_CAP,
                    message: encodable(&format!(
                        "worker answer is {} bytes, over the call cap",
                        reply.len()
                    )),
                });
            }
            Ok(reply.into_bytes())
        });
        let reply = match reply {
            Ok(reply) => reply,
            Err(error) => {
                eprintln!("wisp worker: protocol error: {error}");
                std::process::exit(1);
            }
        };
        if let Some(reply) = reply {
            let encoded = match encode_frame(&reply) {
                Ok(encoded) => encoded,
                Err(error) => {
                    eprintln!("wisp worker: cannot encode reply: {error}");
                    std::process::exit(1);
                }
            };
            if out.write_all(encoded.as_bytes()).is_err() || out.flush().is_err() {
                // The parent is gone: a worker with nobody to answer stops.
                std::process::exit(0);
            }
        }
    }
    // Reaching here is stdin EOF or a cancel: exit cleanly so the parent's
    // shutdown is a graceful reap rather than a kill.
    std::process::exit(0);
}

/// Recovers a skills root after a crashed replacement.
///
/// A replacement parks the installed tree aside and renames the new
/// tree into place. A crash between the two renames leaves the root
/// with no skill at all — the parked tree is a dot-directory the scan
/// skips — so the skill vanishes from the catalog until something
/// restores it. The recovery rolls the parked tree back, so the
/// catalog the operator reads is the state the root is really in.
/// Repo-local skills follow the project's trust decision: `/trust never`
/// disables the repo-local `skills` argv commands (list, install, run),
/// exactly as it drops foreign docs and keeps agents, commands, and
/// memory out of a session. Unreadable trust storage fails closed for
/// repo-local skills; an explicit root outside the project is the
/// operator's own choice and is not project content.
fn check_skills_trust(root: &Path) -> Result<(), String> {
    use config::trust::{canonical_key, default_path, Trust, TrustStore};
    let cwd = std::env::current_dir()
        .map_err(|error| format!("skills: current directory unreachable: {error}"))?;
    let key = canonical_key(&cwd).map_err(|error| format!("skills: {error}"))?;
    let project = PathBuf::from(key.as_str());
    let absolute = if root.is_absolute() {
        root.to_path_buf()
    } else {
        project.join(root)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if !normalized.starts_with(&project) {
        return Ok(());
    }
    let store_path = default_path().map_err(|error| error.to_string())?;
    let store = TrustStore::load(&store_path)
        .map_err(|error| format!("project trust unchecked: {error}"))?;
    if store.decide(&key) == Some(Trust::Never) {
        return Err("project untrusted: skills disabled (/trust always to load them)".to_string());
    }
    Ok(())
}

fn recover_skills_root(root: &Path) {
    match skills::recover_install_root(root) {
        Ok(report) => {
            for name in report.restored {
                eprintln!("recovered skill {name} from a crashed replacement");
            }
        }
        Err(error) => eprintln!("skill root recovery failed: {error}"),
    }
}

/// Local, offline skill management. Installation validates a skill, writes
/// it atomically under the explicit root, then rebuilds the approval catalog
/// so the printed names prove the registry/catalog projection.
fn run_skills(mut args: impl Iterator<Item = String>) -> ! {
    let Some(action) = args.next() else {
        usage();
    };
    match action.as_str() {
        "list" => {
            let explicit = args
                .next()
                .map(|root| argv_path(root, "skills list", "wisp skills list [skill-root]"));
            let default_root = explicit.is_none();
            let root = explicit.unwrap_or_else(|| PathBuf::from(".wisp-chat/skills"));
            if args.next().is_some() {
                usage();
            }
            if let Err(error) = check_skills_trust(&root) {
                eprintln!("skills list refused: {error}");
                std::process::exit(1);
            }
            recover_skills_root(&root);
            if default_root && !root.exists() {
                eprintln!(
                    "skills: no skills installed yet; the default root .wisp-chat/skills is missing (wisp skills install <local-dir> adds one)"
                );
                std::process::exit(0);
            }
            let report =
                skills::SkillCatalog::discover(&[Path::new(&root)]).unwrap_or_else(|error| {
                    eprintln!("skill discovery failed: {error}");
                    std::process::exit(1);
                });
            for (_, skill) in report.index.iter() {
                let tools: Vec<String> = skill
                    .descriptors()
                    .into_iter()
                    .map(|descriptor| descriptor.name)
                    .collect();
                println!("{}\t{}", skill.manifest.name, tools.join(","));
            }
            if !report.malformed.is_empty() || !report.collisions.is_empty() {
                eprintln!(
                    "skills={} malformed={} collisions={} identical-shadows={}",
                    report.index.len(),
                    report.malformed.len(),
                    report.collisions.len(),
                    report.identical_shadows.len()
                );
            }
            std::process::exit(0);
        }
        "install" => {
            const LINE: &str = "wisp skills install <local-dir> [skill-root] [--replace]";
            let Some(source) = args.next() else {
                usage();
            };
            let source = argv_path(source, "skills install", LINE);
            let mut root = ".wisp-chat/skills".to_string();
            let mut replace = false;
            for argument in args {
                if argument == "--replace" {
                    replace = true;
                } else if root == ".wisp-chat/skills" {
                    argv_flag_check(&argument, "skills install", LINE);
                    root = argument;
                } else {
                    usage();
                }
            }
            if let Err(error) = check_skills_trust(Path::new(&root)) {
                eprintln!("skills install refused: {error}");
                std::process::exit(1);
            }
            recover_skills_root(Path::new(&root));
            let installed = skills::SkillInstaller::new(&root)
                .install_local(Path::new(&source), skills::InstallOptions { replace })
                .unwrap_or_else(|error| {
                    eprintln!("skill install failed: {error}");
                    std::process::exit(1);
                });
            let report =
                skills::SkillCatalog::discover(&[Path::new(&root)]).unwrap_or_else(|error| {
                    eprintln!("skill catalog failed: {error}");
                    std::process::exit(1);
                });
            let mut registry = pluginapi::registry::Registry::new();
            let catalog = report
                .index
                .build_tool_catalog(&mut registry, Vec::new())
                .unwrap_or_else(|error| {
                    eprintln!("skill catalog activation failed: {error}");
                    std::process::exit(1);
                });
            println!(
                "installed skill {} at {} ({} catalog tool(s))",
                installed.name,
                installed.destination.display(),
                catalog.len()
            );
            for (name, _) in catalog.iter() {
                println!("tool {name}");
            }
            std::process::exit(0);
        }
        "run" => {
            let (Some(skill_name), Some(tool_name)) = (args.next(), args.next()) else {
                usage();
            };
            let mut root = ".wisp-chat/skills".to_string();
            let mut params = "{}".to_string();
            let mut timeout_secs: u64 = skills::DEFAULT_SCRIPT_TIMEOUT_SECS;
            let mut rest = args;
            while let Some(argument) = rest.next() {
                if argument == "--params" {
                    let Some(value) = rest.next() else {
                        usage();
                    };
                    params = value;
                } else if argument == "--timeout" {
                    let Some(value) = rest.next() else {
                        usage();
                    };
                    timeout_secs = value.parse().unwrap_or(0);
                    if !(1..=skills::MAX_SCRIPT_TIMEOUT_SECS).contains(&timeout_secs) {
                        usage();
                    }
                } else if root == ".wisp-chat/skills" {
                    argv_flag_check(
                        &argument,
                        "skills run",
                        "wisp skills run <skill> <tool> [skill-root] [--params <json>] [--timeout <secs>]",
                    );
                    root = argument;
                } else {
                    usage();
                }
            }
            if let Err(error) = check_skills_trust(Path::new(&root)) {
                eprintln!("skills run refused: {error}");
                std::process::exit(1);
            }
            let report =
                skills::SkillCatalog::discover(&[Path::new(&root)]).unwrap_or_else(|error| {
                    eprintln!("skill discovery failed: {error}");
                    std::process::exit(1);
                });
            let Some(skill) = report.index.get(&skill_name) else {
                eprintln!("unknown skill {skill_name:?} in {root}");
                std::process::exit(1);
            };
            let (hard_denies, legacy_notice) =
                crate::session::ChatSession::hard_deny_tools_from_files(
                    &config::default_config_path(),
                    &config::default_project_config_path(),
                )
                .unwrap_or_else(|error| {
                    eprintln!("skills run refused: policy config: {error}");
                    std::process::exit(1);
                });
            if let Some(notice) = legacy_notice {
                eprintln!("{notice}");
            }
            let qualified = skill.qualified_tool_name(&tool_name);
            if hard_denies.contains(&qualified) {
                eprintln!(
                    "skills run refused: tool {qualified:?}: denied (DeniedByHardDeny): tool is in the hard-deny set"
                );
                std::process::exit(1);
            }
            match skills::run_skill_tool(
                skill,
                &tool_name,
                &params,
                std::time::Duration::from_secs(timeout_secs),
            ) {
                Ok(result) => {
                    use std::io::Write;
                    let stdout = std::io::stdout();
                    let mut out = stdout.lock();
                    out.write_all(&result.output).unwrap_or_else(|error| {
                        eprintln!("cannot write result: {error}");
                        std::process::exit(1);
                    });
                    if !result.stderr.is_empty() {
                        eprintln!("stderr: {}", result.stderr);
                    }
                    if result.truncated {
                        eprintln!("warning: output truncated (descendants held pipes)");
                    }
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!("skill run failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        _ => usage(),
    }
}

/// Builds a distributable plugin bundle from a project directory
/// (bridge manifest, optional cargo build, deterministic tarball,
/// checksum sidecar). No registry, no upload, no network.
fn run_plugin_package(args: impl Iterator<Item = String>) -> ! {
    let mut release = false;
    let mut cargo_bin: Option<String> = None;
    let mut tar_bin: Option<String> = None;
    let mut target: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut rest = args;
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--release" => release = true,
            "--cargo-bin" => {
                if cargo_bin.is_some() {
                    usage();
                }
                let Some(value) = rest.next() else {
                    usage();
                };
                cargo_bin = Some(value);
            }
            "--tar-bin" => {
                if tar_bin.is_some() {
                    usage();
                }
                let Some(value) = rest.next() else {
                    usage();
                };
                tar_bin = Some(value);
            }
            "--target" => {
                if target.is_some() {
                    usage();
                }
                let Some(value) = rest.next() else {
                    usage();
                };
                target = Some(value);
            }
            _ if argument.starts_with("--") => usage(),
            _ => positionals.push(argument),
        }
    }
    if positionals.len() != 2 {
        usage();
    }
    let project = plugin::canonical_source_dir(&positionals[0]).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(2);
    });
    // The output dir may not exist yet: absolutize without resolving.
    let out_dir = {
        let path = Path::new(&positionals[1]);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    };
    let cargo = plugin::resolve_tool_binary(cargo_bin.as_deref().unwrap_or("cargo"))
        .unwrap_or_else(|error| {
            eprintln!("{error}");
            std::process::exit(2);
        });
    let tar =
        plugin::resolve_tool_binary(tar_bin.as_deref().unwrap_or("tar")).unwrap_or_else(|error| {
            eprintln!("{error}");
            std::process::exit(2);
        });
    match plugin::package_plugin(
        &project,
        &out_dir,
        &cargo,
        &tar,
        release,
        target.as_deref(),
        None,
    ) {
        Ok(report) => {
            println!("bundled {} ({})", report.bundle.display(), report.sha256);
            println!(
                "files: {}; {}",
                report.files,
                if report.deterministic {
                    "deterministic archive"
                } else {
                    "non-deterministic tar: record the sha256 above"
                }
            );
            println!(
                "install: wisp plugin add --bundle {} --sha256 {} --name <n>",
                report.bundle.display(),
                report.sha256
            );
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("plugin package failed: {error}");
            std::process::exit(1);
        }
    }
}

/// Install-store management over `install`. Every source is
/// operator-named (local path, local bundle, or cargo project);
/// nothing is discovered, resolved, or fetched implicitly.
/// Fresh installs are disabled until `enable` says otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoreAction {
    Add,
    List,
    Status,
    Update,
    Remove,
    Enable,
    Disable,
    ApproveBuild,
}

fn user_plugin_settings() -> Result<(std::path::PathBuf, Vec<String>), String> {
    let mut config = config::Config::default();
    config
        .load(&config::default_config_path(), config::LayerKind::User)
        .map_err(|error| format!("user plugin config failed: {error}"))?;
    config
        .load(
            &config::default_project_config_path(),
            config::LayerKind::Project,
        )
        .map_err(|error| format!("project plugin config failed: {error}"))?;
    let settings = config
        .user_plugin_settings()
        .map_err(|error| format!("user plugin config failed: {error}"))?;
    Ok((
        settings
            .dir
            .unwrap_or_else(|| std::path::PathBuf::from(plugin::DEFAULT_PLUGINS_DIR)),
        settings.allow,
    ))
}

fn print_plugin_status(label: &str, status: &install::PluginStatus) {
    let state = if status.build_pending {
        "build-pending"
    } else if status.enabled {
        "enabled"
    } else {
        "disabled"
    };
    println!(
        "{label}\t{}\t{}\t{}\tinert\tabi={}\ttools={}\tentry={}\tvalidation={}",
        status.name,
        status.version,
        state,
        status.abi.as_deref().unwrap_or("missing"),
        status.tool_count,
        status.entry,
        status.validation
    );
}

fn run_plugin_store(args: impl Iterator<Item = String>, action: StoreAction) -> ! {
    let mut positionals: Vec<String> = Vec::new();
    let mut name: Option<String> = None;
    let mut replace = false;
    let mut cargo = false;
    let mut cargo_bin: Option<String> = None;
    let mut bundle: Option<String> = None;
    let mut sha256: Option<String> = None;
    let mut tar_bin: Option<String> = None;
    let mut rest = args;
    while let Some(argument) = rest.next() {
        match argument.as_str() {
            "--name" => {
                if name.is_some() {
                    usage();
                }
                let Some(value) = rest.next() else {
                    usage();
                };
                name = Some(value);
            }
            "--replace" => replace = true,
            "--bundle" => {
                if bundle.is_some() {
                    usage();
                }
                let Some(value) = rest.next() else {
                    usage();
                };
                bundle = Some(value);
            }
            "--sha256" => {
                if sha256.is_some() {
                    usage();
                }
                let Some(value) = rest.next() else {
                    usage();
                };
                sha256 = Some(value);
            }
            "--tar-bin" => {
                if tar_bin.is_some() {
                    usage();
                }
                let Some(value) = rest.next() else {
                    usage();
                };
                tar_bin = Some(value);
            }
            "--cargo" => cargo = true,
            "--cargo-bin" => {
                if cargo_bin.is_some() {
                    usage();
                }
                let Some(value) = rest.next() else {
                    usage();
                };
                cargo_bin = Some(value);
            }
            _ if argument.starts_with("--") => usage(),
            _ => positionals.push(argument),
        }
    }
    if cargo_bin.is_some() && !cargo {
        usage();
    }
    // Source kinds are exclusive; bundles carry their own checksum.
    let kinds = usize::from(bundle.is_some()) + usize::from(cargo);
    if kinds > 1 {
        usage();
    }
    if bundle.is_some() {
        match sha256.as_deref() {
            Some(hex) if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) => {}
            _ => usage(),
        }
        if cargo_bin.is_some() {
            usage();
        }
    } else if sha256.is_some() || tar_bin.is_some() {
        usage();
    }
    let (configured_store, allowed_plugins) = user_plugin_settings().unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    let mut store_dir = configured_store.to_string_lossy().into_owned();
    let mut positional = positionals.into_iter();
    // Per-action arity: trailing positional is always the store dir.
    let (source, target_name) = match action {
        StoreAction::Add => {
            // Bundles arrive through the flag; every other kind
            // takes the source positionally. The trailing store
            // dir is allowed in both cases.
            let source = if let Some(file) = bundle.clone() {
                file
            } else {
                let Some(source) = positional.next() else {
                    usage();
                };
                source
            };
            if positional.len() > 1 {
                usage();
            }
            if let Some(dir) = positional.next() {
                store_dir = dir;
            }
            let Some(name) = name else {
                usage();
            };
            (Some(source), Some(name))
        }
        StoreAction::Update => {
            let Some(target) = positional.next() else {
                usage();
            };
            // Bundles arrive through the flag; every other kind
            // takes the source positionally.
            let source = if bundle.is_some() {
                String::new()
            } else {
                let Some(source) = positional.next() else {
                    usage();
                };
                source
            };
            if positional.len() > 1 {
                usage();
            }
            if name.is_some() || replace {
                usage();
            }
            if let Some(dir) = positional.next() {
                store_dir = dir;
            }
            (Some(source), Some(target))
        }
        StoreAction::Remove
        | StoreAction::Enable
        | StoreAction::Disable
        | StoreAction::ApproveBuild => {
            let Some(target) = positional.next() else {
                usage();
            };
            if positional.len() > 1 {
                usage();
            }
            if name.is_some() || replace || cargo || cargo_bin.is_some() {
                usage();
            }
            if let Some(dir) = positional.next() {
                store_dir = dir;
            }
            (None, Some(target))
        }
        StoreAction::List => {
            // `list` takes only the optional store dir.
            if positional.len() > 1 || name.is_some() || replace || cargo || cargo_bin.is_some() {
                usage();
            }
            if let Some(dir) = positional.next() {
                store_dir = dir;
            }
            (None, None)
        }
        StoreAction::Status => {
            let Some(target) = positional.next() else {
                usage();
            };
            if positional.len() > 1 || name.is_some() || replace || cargo || cargo_bin.is_some() {
                usage();
            }
            if let Some(dir) = positional.next() {
                store_dir = dir;
            }
            (None, Some(target))
        }
    };
    if matches!(action, StoreAction::List | StoreAction::Status) {
        let inspector = install::PluginInspector::new(Path::new(&store_dir));
        match action {
            StoreAction::List => {
                for status in inspector.list() {
                    print_plugin_status("plugin", &status);
                }
                std::process::exit(0);
            }
            StoreAction::Status => {
                let Some(name) = target_name else {
                    usage();
                };
                match inspector.status(&name) {
                    Ok(status) => {
                        print_plugin_status("plugin", &status);
                        std::process::exit(0);
                    }
                    Err(error) => {
                        eprintln!(
                            "plugin status failed: {}",
                            diagnostic(&name, LifecycleStage::Discovery, &error.to_string())
                        );
                        std::process::exit(1);
                    }
                }
            }
            _ => unreachable!("read-only plugin action dispatch"),
        }
    }
    if action == StoreAction::Enable {
        let target = target_name.as_deref().unwrap_or_default();
        if !allowed_plugins.iter().any(|allowed| allowed == target) {
            eprintln!(
                "plugin enable failed: {}",
                diagnostic(
                    target,
                    LifecycleStage::Enable,
                    &format!("plugin {target:?} is not allowlisted in the user layer")
                )
            );
            std::process::exit(1);
        }
        let inspector = install::PluginInspector::new(Path::new(&store_dir));
        let status = inspector.status(target).unwrap_or_else(|error| {
            eprintln!(
                "plugin enable failed: {}",
                diagnostic(target, LifecycleStage::Discovery, &error.to_string())
            );
            std::process::exit(1);
        });
        if !status.abi_valid || status.build_pending {
            let stage = if status.build_pending {
                LifecycleStage::Approval
            } else {
                LifecycleStage::Discovery
            };
            eprintln!(
                "plugin enable failed: {}",
                diagnostic(
                    target,
                    stage,
                    &format!(
                        "plugin {target:?} has no valid static ABI-v0 descriptor or still needs build approval"
                    )
                )
            );
            std::process::exit(1);
        }
    }
    let (mut installer, recovery) =
        install::Installer::open(Path::new(&store_dir)).unwrap_or_else(|error| {
            eprintln!("cannot open plugin store {store_dir}: {error}");
            std::process::exit(1);
        });
    for tag in &recovery.discarded_staging {
        eprintln!(
            "recovered: {}",
            diagnostic(
                recovery_member(tag),
                LifecycleStage::Rollback,
                &format!("discarded staging {tag}")
            )
        );
    }
    for tag in &recovery.restored_from_backup {
        eprintln!(
            "recovered: {}",
            diagnostic(
                recovery_member(tag),
                LifecycleStage::Rollback,
                &format!("restored {tag} from backup")
            )
        );
    }
    for tag in &recovery.dropped_backup {
        eprintln!(
            "recovered: {}",
            diagnostic(
                recovery_member(tag),
                LifecycleStage::Rollback,
                &format!("dropped committed backup {tag}")
            )
        );
    }
    match action {
        StoreAction::Remove => {
            let target = target_name.unwrap_or_default();
            match installer.remove(&target) {
                Ok(install::RemoveOutcome::Removed) => {
                    println!("removed plugin {target}");
                    std::process::exit(0);
                }
                Ok(install::RemoveOutcome::Absent) => {
                    println!("plugin {target} was not installed");
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!(
                        "plugin remove failed: {}",
                        diagnostic(
                            &target,
                            install_error_stage(&error, LifecycleStage::Removal),
                            &error.to_string()
                        )
                    );
                    std::process::exit(1);
                }
            }
        }
        StoreAction::Enable => {
            let target = target_name.unwrap_or_default();
            match installer.enable(&target) {
                Ok(_) => {
                    println!("enabled plugin {target}");
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!(
                        "plugin enable failed: {}",
                        diagnostic(
                            &target,
                            install_error_stage(&error, LifecycleStage::Enable),
                            &error.to_string()
                        )
                    );
                    std::process::exit(1);
                }
            }
        }
        StoreAction::Disable => {
            let target = target_name.unwrap_or_default();
            match installer.disable(&target) {
                Ok(_) => {
                    println!("disabled plugin {target}");
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!(
                        "plugin disable failed: {}",
                        diagnostic(
                            &target,
                            install_error_stage(&error, LifecycleStage::Disable),
                            &error.to_string()
                        )
                    );
                    std::process::exit(1);
                }
            }
        }
        StoreAction::ApproveBuild => {
            let target = target_name.unwrap_or_default();
            match installer.approve_build(&target) {
                Ok(output) => {
                    if !output.is_empty() {
                        print!("{}", String::from_utf8_lossy(&output));
                    }
                    println!("approved build for plugin {target}");
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!(
                        "plugin approve-build failed: {}",
                        diagnostic(
                            &target,
                            install_error_stage(&error, LifecycleStage::Approval),
                            &error.to_string()
                        )
                    );
                    std::process::exit(1);
                }
            }
        }
        StoreAction::Add | StoreAction::Update => {
            let target = target_name.unwrap_or_default();
            let source = source.unwrap_or_default();
            let is_update = matches!(action, StoreAction::Update);
            // Resolve operator binaries up front so misuse fails
            // before any staging starts.
            let cargo_binary = cargo_bin
                .as_deref()
                .map(|bin| {
                    plugin::resolve_tool_binary(bin).unwrap_or_else(|error| {
                        eprintln!("{error}");
                        std::process::exit(2);
                    })
                })
                .or_else(|| {
                    if cargo {
                        Some(
                            plugin::resolve_tool_binary("cargo").unwrap_or_else(|error| {
                                eprintln!("{error}");
                                std::process::exit(2);
                            }),
                        )
                    } else {
                        None
                    }
                });
            let tar_binary = tar_bin
                .as_deref()
                .map(|bin| {
                    plugin::resolve_tool_binary(bin).unwrap_or_else(|error| {
                        eprintln!("{error}");
                        std::process::exit(2);
                    })
                })
                .or_else(|| {
                    bundle.as_ref().map(|_| {
                        plugin::resolve_tool_binary("tar").unwrap_or_else(|error| {
                            eprintln!("{error}");
                            std::process::exit(2);
                        })
                    })
                });
            let outcome = if let Some(bundle_file) = bundle {
                let tarball = plugin::canonical_source_dir(&bundle_file).unwrap_or_else(|error| {
                    eprintln!("{error}");
                    std::process::exit(2);
                });
                let sha = sha256.unwrap_or_default();
                let tar = tar_binary.unwrap_or_default();
                if is_update {
                    installer
                        .upgrade_prebuilt(
                            &target,
                            &tarball,
                            &sha,
                            &tar,
                            &install::UpgradeOpts::default(),
                        )
                        .map(|outcome| match outcome {
                            install::UpgradeOutcome::Upgraded { version, .. } => {
                                format!("updated plugin {target} to {version}")
                            }
                            install::UpgradeOutcome::AlreadyCurrent { version } => {
                                format!("plugin {target} already at {version}")
                            }
                        })
                } else {
                    let opts = install::InstallOpts {
                        replace,
                        fail_after_files: None,
                    };
                    installer
                        .install_prebuilt(&target, &tarball, &sha, &tar, &opts)
                        .map(|outcome| match outcome {
                            install::InstallOutcome::Installed { version } => {
                                format!("installed plugin {target} {version}")
                            }
                            install::InstallOutcome::Replaced { version, .. } => {
                                format!("updated plugin {target} to {version}")
                            }
                            install::InstallOutcome::AlreadyCurrent { version } => {
                                format!("plugin {target} already at {version}")
                            }
                        })
                }
            } else if cargo {
                let project = plugin::canonical_source_dir(&source).unwrap_or_else(|error| {
                    eprintln!("{error}");
                    std::process::exit(2);
                });
                ensure_cargo_manifest(&project);
                if is_update {
                    installer
                        .upgrade_cargo(
                            &target,
                            &project,
                            &cargo_binary.unwrap_or_default(),
                            &install::UpgradeOpts::default(),
                        )
                        .map(|outcome| match outcome {
                            install::UpgradeOutcome::Upgraded { version, .. } => {
                                format!("updated plugin {target} to {version}")
                            }
                            install::UpgradeOutcome::AlreadyCurrent { version } => {
                                format!("plugin {target} already at {version}")
                            }
                        })
                } else {
                    let opts = install::InstallOpts {
                        replace,
                        fail_after_files: None,
                    };
                    installer
                        .install_cargo(&target, &project, &cargo_binary.unwrap_or_default(), &opts)
                        .map(|outcome| match outcome {
                            install::InstallOutcome::Installed { version } => {
                                format!("installed plugin {target} {version}")
                            }
                            install::InstallOutcome::Replaced { version, .. } => {
                                format!("updated plugin {target} to {version}")
                            }
                            install::InstallOutcome::AlreadyCurrent { version } => {
                                format!("plugin {target} already at {version}")
                            }
                        })
                }
            } else {
                let dir = plugin::canonical_source_dir(&source).unwrap_or_else(|error| {
                    eprintln!("{error}");
                    std::process::exit(2);
                });
                // Cargo projects declare their manifest; anything
                // else must already carry `wisp-plugin.json`.
                ensure_cargo_manifest(&dir);
                if is_update {
                    installer
                        .upgrade_local(&target, &dir, &install::UpgradeOpts::default())
                        .map(|outcome| match outcome {
                            install::UpgradeOutcome::Upgraded { version, .. } => {
                                format!("updated plugin {target} to {version}")
                            }
                            install::UpgradeOutcome::AlreadyCurrent { version } => {
                                format!("plugin {target} already at {version}")
                            }
                        })
                } else {
                    let opts = install::InstallOpts {
                        replace,
                        fail_after_files: None,
                    };
                    installer
                        .install_local(&target, &dir, &opts)
                        .map(|outcome| match outcome {
                            install::InstallOutcome::Installed { version } => {
                                format!("installed plugin {target} {version}")
                            }
                            install::InstallOutcome::Replaced { version, .. } => {
                                format!("updated plugin {target} to {version}")
                            }
                            install::InstallOutcome::AlreadyCurrent { version } => {
                                format!("plugin {target} already at {version}")
                            }
                        })
                }
            };
            match outcome {
                Ok(summary) => {
                    println!("{summary}");
                    // The next-step hint must branch on what the
                    // catalog actually still requires. A fresh
                    // install whose manifest declares a build script
                    // cannot pass `wisp plugin enable` until the build
                    // has been approved and run; pointing the operator
                    // at the wrong command produces a "still needs
                    // build approval" error and hides the public
                    // `approve-build` argv behind it.
                    if !is_update {
                        if let Ok(status) = installer.status(&target) {
                            if !status.enabled {
                                if status.build_pending {
                                    println!("next: wisp plugin approve-build {target}");
                                } else {
                                    println!("next: wisp plugin enable {target}");
                                }
                            }
                        }
                    }
                    std::process::exit(0);
                }
                Err(error) => {
                    let fallback = if is_update {
                        LifecycleStage::Update
                    } else {
                        LifecycleStage::Install
                    };
                    eprintln!(
                        "plugin store failed: {}",
                        diagnostic(
                            &target,
                            install_error_stage(&error, fallback),
                            &error.to_string()
                        )
                    );
                    std::process::exit(1);
                }
            }
        }
        StoreAction::List | StoreAction::Status => {
            unreachable!("read-only plugin actions return before installer mutation")
        }
    }
}

/// Ensures `wisp-plugin.json` for cargo projects: derived when
/// missing, regenerated when `Cargo.toml` is newer (a version bump
/// flows into `update`), and hand-maintained manifests (no metadata
/// section, or newer than the derivation) used as-is.
fn ensure_cargo_manifest(project: &Path) {
    let manifest = project.join("wisp-plugin.json");
    let before = std::fs::read(&manifest).ok();
    match install::materialize_cargo_manifest(project) {
        Ok(path) => {
            let after = std::fs::read(&path).ok();
            if before.as_deref() != after.as_deref() {
                println!("derived {}", path.display());
            }
        }
        Err(error) => {
            eprintln!("cannot derive plugin manifest: {error}");
            std::process::exit(1);
        }
    }
}

/// Local, offline plugin authoring: scaffold a standalone plugin,
// build it and run binary-agnostic conformance, or trace raw frames
// through a plugin binary. All effects stay under explicit paths;
// installation/registration arrive separately (direction plan Unit 4).
fn run_plugin(mut args: impl Iterator<Item = String>) -> ! {
    let Some(action) = args.next() else {
        usage();
    };
    match action.as_str() {
        "new" => {
            let (name, dir) = (args.next(), args.next());
            let (Some(name), Some(dir)) = (name, dir) else {
                usage();
            };
            let dir = argv_path(
                dir,
                "plugin new",
                "wisp plugin new <name> <dir> [--lang rust|typescript|python]",
            );
            // Optional trailing `--lang <rust|typescript|python>`;
            // anything else is a usage error, never silently ignored.
            let mut lang = plugin::PluginLang::Rust;
            let mut rest: Vec<String> = args.collect();
            while !rest.is_empty() {
                let flag = rest.remove(0);
                if flag != "--lang" || rest.is_empty() {
                    usage();
                }
                lang = match plugin::PluginLang::parse(&rest.remove(0)) {
                    Ok(lang) => lang,
                    Err(error) => {
                        eprintln!("plugin new failed: {error}");
                        std::process::exit(1);
                    }
                };
            }
            match plugin::scaffold_lang(Path::new(&dir), &name, lang) {
                Ok(written) => {
                    println!(
                        "scaffolded plugin {name} in {} ({} files)",
                        dir.display(),
                        written.len()
                    );
                    for path in &written {
                        println!("  {}", path.display());
                    }
                    println!("next: wisp plugin dev {}", dir.display());
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!("plugin new failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        "dev" => {
            // No dir means the current directory: dev projects are
            // found where the author stands (local-dir auto-discovery).
            let mut dir = args.next().unwrap_or_else(|| ".".to_string());
            let mut watch = false;
            if dir == "--watch" {
                dir = ".".to_string();
                watch = true;
            } else {
                argv_flag_check(&dir, "plugin dev", "wisp plugin dev [dir] [--watch]");
            }
            for argument in args {
                if argument == "--watch" && !watch {
                    watch = true;
                } else {
                    usage();
                }
            }
            let dir = Path::new(&dir);
            let mut seen: Option<plugin::Snapshot> = None;
            loop {
                let now = plugin::snapshot(dir);
                if seen.as_ref() == Some(&now) {
                    if !watch {
                        // Unreachable: the first iteration always runs
                        // (seen starts empty), and non-watch exits
                        // after that run.
                        std::process::exit(0);
                    }
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    continue;
                }
                seen = Some(now);
                let report = plugin::dev_once(dir);
                if !report.build_ok {
                    eprintln!("dev: build failed:\n{}", report.build_log_tail(15));
                }
                print!("{}", report.conformance);
                if !report.conformance.ends_with('\n') {
                    println!();
                }
                if !watch {
                    std::process::exit(i32::from(!report.ok()));
                }
                if report.ok() {
                    println!("dev: watching {} (Ctrl-C to stop)", dir.display());
                } else {
                    eprintln!("dev: failing; fix and save to rebuild");
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        }
        "trace" => {
            let (binary, frames_file) = (args.next(), args.next());
            let (Some(binary), Some(frames_file)) = (binary, frames_file) else {
                usage();
            };
            const LINE: &str = "wisp plugin trace <binary> <frames-file> [--timeout <secs>]";
            let binary = argv_path(binary, "plugin trace", LINE);
            let frames_file = argv_path(frames_file, "plugin trace", LINE);
            let mut timeout_secs: u64 = 10;
            let mut rest = args;
            if let Some(flag) = rest.next() {
                if flag != "--timeout" {
                    usage();
                }
                let Some(value) = rest.next() else {
                    usage();
                };
                timeout_secs = value.parse().unwrap_or(0);
                if !(1..=600).contains(&timeout_secs) {
                    usage();
                }
            }
            if rest.next().is_some() {
                usage();
            }
            let text = std::fs::read_to_string(&frames_file).unwrap_or_else(|error| {
                eprintln!("trace: cannot read {}: {error}", frames_file.display());
                std::process::exit(1);
            });
            let frames: Vec<String> = text.lines().map(str::to_string).collect();
            match plugin::run_trace(
                Path::new(&binary),
                &[],
                &frames,
                std::time::Duration::from_secs(timeout_secs),
            ) {
                Ok((events, outcome)) => {
                    print!("{}", plugin::render_transcript(&events));
                    match outcome {
                        plugin::TraceOutcome::Clean(0) => std::process::exit(0),
                        plugin::TraceOutcome::Clean(code) => {
                            eprintln!("trace: plugin exited {code}");
                            std::process::exit(1);
                        }
                        plugin::TraceOutcome::Timeout => {
                            eprintln!("trace: timed out after {timeout_secs}s; child killed");
                            std::process::exit(1);
                        }
                    }
                }
                Err(error) => {
                    eprintln!("trace failed: {error}");
                    std::process::exit(1);
                }
            }
        }
        "loadout" => crate::loadout::run_plugin_loadout(args),
        "add" => run_plugin_store(args, StoreAction::Add),
        "package" => run_plugin_package(args),
        "list" => run_plugin_store(args, StoreAction::List),
        "status" => run_plugin_store(args, StoreAction::Status),
        "update" => run_plugin_store(args, StoreAction::Update),
        "remove" => run_plugin_store(args, StoreAction::Remove),
        "enable" => run_plugin_store(args, StoreAction::Enable),
        "disable" => run_plugin_store(args, StoreAction::Disable),
        "approve-build" => run_plugin_store(args, StoreAction::ApproveBuild),
        _ => usage(),
    }
}

/// M0 reference run: the scripted fake provider drives one text turn
/// plus one admitted/settled tool call through a real session
/// directory, then the headless consumer replays it back. Exit 0 on
/// a completed run, 1 on loop failure or a replay mismatch.
///
/// `root` is a session root: segments live at `<root>/segments` and
/// the quota ledger scans the root (hosts place one session per
/// root), so the root itself must contain no foreign files.
///
/// With `require_history` (the `resume` flow) a session with no
/// durable history refuses instead of starting fresh in disguise:
/// resuming nothing is an error, checked read-only before the scripted
/// provider ever opens the writer.
fn run_headless(root: &Path, session: Option<&str>, require_history: bool) {
    use corelib::quota::QuotaConfig;
    use corelib::segments::{AdmissionConfig, SegmentConfig};
    use corelib::{BranchId, SessionId};
    use looplib::{
        AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, RunOutcome, SessionPhase,
        ToolError, ToolExecutor,
    };
    use pluginapi::approval::{
        ApprovalPolicy, ParamField, ParamKind, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor,
    };
    use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
    use std::collections::VecDeque;

    #[derive(Debug)]
    struct NullHandle;
    impl Disposable for NullHandle {
        fn describe(&self) -> String {
            "cli".to_string()
        }
        fn dispose(self: Box<Self>) -> Result<(), String> {
            Ok(())
        }
    }

    #[derive(Debug)]
    struct ScriptedProvider {
        events: VecDeque<ProviderEvent>,
    }
    impl Provider for ScriptedProvider {
        fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
            self.events.pop_front().unwrap_or(ProviderEvent::RunEnd)
        }
        fn cancel(&mut self) {}
    }

    #[derive(Debug)]
    struct ScriptedExecutor;
    impl ToolExecutor for ScriptedExecutor {
        fn execute(
            &mut self,
            _ctx: &ExecutorCtx,
            name: &str,
            _args: &[u8],
        ) -> Result<Vec<u8>, ToolError> {
            if name == "tool/read" {
                Ok(b"m0-demo-bytes".to_vec())
            } else {
                Err(ToolError::Unavailable("not scripted"))
            }
        }
    }

    let session_id = SessionId::new(session.unwrap_or("s-m0")).unwrap_or_else(|_| {
        eprintln!("invalid session id");
        std::process::exit(2);
    });
    if require_history {
        let dir = root.join("segments");
        let runner =
            frontend::headless::HeadlessRunner::open(dir.as_path(), session_id.clone(), "cli")
                .unwrap_or_else(|error| {
                    eprintln!("resume open failed: {error}");
                    std::process::exit(1);
                });
        let info = runner.info().unwrap_or_else(|error| {
            eprintln!("resume info failed: {error}");
            std::process::exit(1);
        });
        if info.high_water.is_none() {
            eprintln!("resume refused: session has no durable history");
            std::process::exit(1);
        }
    }
    std::fs::create_dir_all(root).unwrap_or_else(|error| {
        eprintln!("cannot create session root: {error}");
        std::process::exit(1);
    });
    let dir = root.join("segments");
    let dir = dir.as_path();
    let plugin_id = corelib::ids::PluginId::new("p-tools").expect("static id");
    let mut registry = Registry::new();
    let staged = registry
        .stage(
            plugin_id,
            vec![Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: "tool/read".to_string(),
            }],
        )
        .unwrap_or_else(|error| {
            eprintln!("registry stage failed: {error:?}");
            std::process::exit(1);
        });
    let activators: Vec<Activator> = vec![Box::new(move || {
        Ok(Box::new(NullHandle) as Box<dyn Disposable>)
    })];
    registry
        .activate(staged, activators)
        .unwrap_or_else(|error| {
            eprintln!("registry activate failed: {error:?}");
            std::process::exit(1);
        });
    let catalog = ToolCatalog::build(
        &registry,
        vec![ToolDescriptor {
            name: "tool/read".to_string(),
            description: "m0 demo read".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "path".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![],
            },
        }],
    )
    .unwrap_or_else(|error| {
        eprintln!("catalog build failed: {error:?}");
        std::process::exit(1);
    });
    let provider = ScriptedProvider {
        events: [
            ProviderEvent::TextChunk(b"hello from m0".to_vec()),
            ProviderEvent::ToolCall {
                id: "call-1".to_string(),
                name: "tool/read".to_string(),
                args: br#"{"path": "demo"}"#.to_vec(),
            },
            ProviderEvent::TurnEnd,
            ProviderEvent::RunEnd,
        ]
        .into_iter()
        .collect(),
    };
    let mut agent_loop = AgentLoop::open(
        dir,
        session_id.clone(),
        BranchId::new("b").expect("static branch"),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
        catalog,
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns: 16,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1024,
            },
        },
        ScriptedExecutor,
        provider,
    )
    .unwrap_or_else(|error| {
        eprintln!("loop open failed: {error}");
        std::process::exit(1);
    });
    agent_loop
        .append_session_phase(SessionPhase::Running)
        .unwrap_or_else(|error| {
            eprintln!("could not journal session start: {error}");
            std::process::exit(1);
        });
    let report = match agent_loop.run(0) {
        Ok(report) => report,
        Err(error) => {
            if let Err(phase_error) = agent_loop.append_session_phase(SessionPhase::Failed) {
                eprintln!("could not journal failed session phase: {phase_error}");
            }
            eprintln!("loop run failed: {error}");
            std::process::exit(1);
        }
    };
    let terminal = if report.outcome == Some(RunOutcome::Completed) {
        SessionPhase::Done
    } else {
        SessionPhase::Failed
    };
    agent_loop
        .append_session_phase(terminal)
        .unwrap_or_else(|error| {
            eprintln!("could not journal terminal session phase: {error}");
            std::process::exit(1);
        });
    drop(agent_loop);
    println!(
        "outcome={:?} turns={} settled={} failed={} unknown={} denied={}",
        report.outcome,
        report.turns_completed,
        report.calls_settled,
        report.calls_failed,
        report.calls_unknown,
        report.calls_denied
    );
    if report.outcome != Some(RunOutcome::Completed) {
        eprintln!("run did not complete");
        std::process::exit(1);
    }
    // Single-writer released: the headless reference consumer replays
    // the same directory read-only and must see the journaled facts.
    let runner =
        frontend::headless::HeadlessRunner::open(dir, session_id, "cli").unwrap_or_else(|error| {
            eprintln!("headless open failed: {error}");
            std::process::exit(1);
        });
    let replay = runner.replay(None).unwrap_or_else(|error| {
        eprintln!("session replay failed: {error}");
        std::process::exit(1);
    });
    let kinds: Vec<&str> = replay.events.iter().map(|event| event.kind).collect();
    println!("replayed={} kinds={kinds:?}", replay.events.len());
    // The script and its host phases are fixed: every run appends a
    // RUNNING fact, the five loop facts, and a terminal phase.
    //
    // What this checks is the run's *own* events, not the whole journal:
    // comparing the entire replay to two copies of the script meant
    // `wisp resume` could only ever resume a journal it had written
    // itself, and refused every session a real `wisp chat` had produced —
    // the one thing a resume is for. The tail of the replay is this
    // run's script; anything before it is the history being resumed.
    let script = [
        "custom",
        "message",
        "call-admitted",
        "message",
        "call-settled",
        "custom",
        "custom",
    ];
    let tail: Vec<&str> = if kinds.len() >= script.len() {
        kinds[kinds.len() - script.len()..].to_vec()
    } else {
        kinds.clone()
    };
    let fresh = !require_history && kinds.len() == script.len();
    let resumed = require_history && kinds.len() > script.len();
    if !(fresh || resumed) || tail != script || replay.truncated {
        eprintln!("replay mismatch: {kinds:?}");
        std::process::exit(1);
    }
}
/// `wisp list`: read-only session listing over a segments directory.
/// One session id per line on stdout; the skip count on stderr. Never
/// fatal: a missing directory lists as empty with one skip.
fn list(dir: &Path) {
    let (sessions, skipped) = corelib::segments::sessions_in_dir(dir);
    for session in &sessions {
        println!("{session}");
    }
    eprintln!("sessions={} skipped={skipped}", sessions.len());
}

/// `HeadlessRunner` the contract tests drive, printing one line per
/// durable fact plus the high-water mark. Read-only; takes no lock.
/// `wisp eval run <fixtures-dir>`: replays every `*.eval` image in
/// sorted order through a real loop and reports per-fixture
/// verdicts. Any mismatch, harness failure, unloadable image, or
/// empty directory exits 1 — an eval that cannot run is a failed
/// eval, never a skipped one.
fn run_eval(dir: &Path) {
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|error| {
            eprintln!("eval fixtures unreadable: {error}");
            std::process::exit(1);
        })
        .map(|entry| {
            // An entry that cannot be read is a corpus the gate did not
            // run, not a fixture that does not exist: dropping it silently
            // printed a smaller fixture count and exited 0. The crate-level
            // corpus test fails closed on the same read.
            entry.unwrap_or_else(|error| {
                eprintln!("eval corpus entry unreadable: {error}");
                std::process::exit(1);
            })
        })
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "eval"))
        .collect();
    paths.sort();
    if paths.is_empty() {
        eprintln!("eval found no fixtures in {}", dir.display());
        std::process::exit(1);
    }
    let mut fixtures = Vec::with_capacity(paths.len());
    for path in &paths {
        fixtures.push(eval::Fixture::load(path).unwrap_or_else(|error| {
            eprintln!("eval fixture {} unreadable: {error:?}", path.display());
            std::process::exit(1);
        }));
    }
    let scratch = std::env::temp_dir().join(format!(
        "wisp-eval-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|nanos| nanos.as_nanos())
            .unwrap_or(0)
    ));
    let report = eval::run_suite(&scratch, &fixtures).unwrap_or_else(|error| {
        eprintln!("eval suite failed: {error:?}");
        std::process::exit(1);
    });
    let _ = std::fs::remove_dir_all(&scratch);
    let mut failed = 0;
    for (name, verdict) in &report.results {
        match verdict {
            eval::EvalVerdict::Match => println!("MATCH {name}"),
            eval::EvalVerdict::Mismatch {
                at,
                expected,
                observed,
            } => {
                failed += 1;
                println!("MISMATCH {name} at={at} expected={expected} observed={observed}");
            }
            eval::EvalVerdict::Harness(reason) => {
                failed += 1;
                println!("HARNESS {name}: {reason}");
            }
        }
    }
    println!(
        "eval: {} passed, {failed} failed ({} fixtures)",
        report.results.len() - failed,
        report.results.len()
    );
    if failed > 0 {
        std::process::exit(1);
    }
}

fn replay(dir: &Path, session: &str) {
    let session_id = corelib::SessionId::new(session).unwrap_or_else(|_| {
        eprintln!("invalid session id {session:?}");
        std::process::exit(2);
    });
    let runner =
        frontend::headless::HeadlessRunner::open(dir, session_id, "cli").unwrap_or_else(|error| {
            eprintln!("headless open failed: {error}");
            std::process::exit(1);
        });
    let info = runner.info().unwrap_or_else(|error| {
        eprintln!("session info failed: {error}");
        std::process::exit(1);
    });
    let replay = runner.replay(None).unwrap_or_else(|error| {
        eprintln!("session replay failed: {error}");
        std::process::exit(1);
    });
    for event in &replay.events {
        println!(
            "{} {} call={} {} bytes",
            event.sequence,
            event.kind,
            event.call.as_deref().unwrap_or("-"),
            event.payload.len()
        );
    }
    println!(
        "high-water={} events={} truncated={}",
        info.high_water.map_or("-".to_string(), |h| h.to_string()),
        replay.events.len(),
        replay.truncated
    );
}

/// Selects exactly one ready provider without silently choosing an
/// arbitrary credential. An empty discovery is the intentional local
/// echo mode. The operator's saved choice (`/model save`) always
/// wins — with one ready provider it is the model that gets used,
/// with several it breaks the tie. When it does not match, several
/// ready providers are ambiguous, and any named failure alongside
/// a ready provider is surfaced rather than hidden.
fn select_live_provider(
    mut ready: Vec<session::LiveProvider>,
    failures: &[String],
    preferred: Option<(&str, &str)>,
) -> Result<Option<session::LiveProvider>, String> {
    // The saved default applies at any provider count: reporting
    // "default saved" while running the first catalog model
    // anyway is the bug this branch order exists to avoid.
    if let Some((index, model)) = preferred.and_then(|(name, model)| {
        ready
            .iter()
            .position(|entry| entry.name == name)
            .map(|index| (index, model))
    }) {
        let mut chosen = ready.remove(index);
        chosen.model = model.to_string();
        if !failures.is_empty() {
            return Err(format!(
                "live provider configuration is partially unavailable; chosen provider: {}; failed provider(s): {}; fix or remove the failed configuration before starting",
                chosen.name,
                failures.join("; ")
            ));
        }
        return Ok(Some(chosen));
    }
    if ready.len() > 1 {
        ready.sort_by(|left, right| left.name.cmp(&right.name));
        let names = ready
            .iter()
            .map(|provider| provider.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "live provider selection is ambiguous: {names}; configure exactly one provider as the session default (`wisp default <provider> <model>`, or `wisp logout <provider>` to remove one)"
        ));
    }
    if let Some(provider) = ready.pop() {
        if !failures.is_empty() {
            return Err(format!(
                "live provider configuration is partially unavailable; ready provider: {}; failed provider(s): {}; fix or remove the failed configuration before starting",
                provider.name,
                failures.join("; ")
            ));
        }
        return Ok(Some(provider));
    }
    if !failures.is_empty() {
        return Err(format!(
            "live provider selected but unavailable: {}",
            failures.join("; ")
        ));
    }
    Ok(None)
}

fn discover_explicit_live(
    provider: &str,
    model: Option<&str>,
    remember_root: Option<&Path>,
) -> Result<session::LiveProvider, String> {
    let path = config::credentials::default_path()
        .map_err(|error| format!("live provider configuration unavailable: {error}"))?;
    let entries = config::credentials::load_file(&path)
        .map_err(|error| format!("live provider configuration unavailable: {error}"))?;
    let creds = resolve_live(&path, &entries, provider)
        .map_err(|error| format!("provider {provider} unavailable: {error}"))?;
    let url = if creds.base_url.trim().is_empty() {
        provider::default_base_url(provider)
            .ok_or_else(|| format!("{provider}: no base URL configured"))?
    } else {
        creds.base_url.trim()
    };
    let adapter = provider::OpenAiAdapter::with_shape(
        &provider::ProviderConfig::new(url, &creds.api_key, provider::UNSET_MODEL),
        provider::shape_for_provider(provider),
    )
    .map_err(|error| format!("{provider}: {error}"))?
    .with_credential(spend::credential_kind(creds.auth));
    let chosen_model = match model {
        Some(explicit) => explicit.to_string(),
        None => session::read_catalog(provider)
            .into_iter()
            .next()
            .or_else(|| {
                external_auth::pi_catalog_models(provider)
                    .into_iter()
                    .next()
                    .map(|m| m.id)
            })
            .or_else(|| (provider == "subq").then(|| "subq-savant-latest".to_string()))
            .or_else(|| {
                remember_root
                    .and_then(session::recall_model)
                    .filter(|(saved_provider, _)| saved_provider == provider)
                    .map(|(_, saved_model)| saved_model)
            })
            .ok_or_else(|| {
                format!(
                    "{provider}: credentials selected but no cached model; pass `--model <id>` or run `wisp models {provider}`"
                )
            })?,
    };
    Ok(session::LiveProvider {
        name: creds.provider,
        model: chosen_model,
        source: session::LiveSource::Http(adapter),
    })
}

/// Discover the single configured live provider for one-shot CLI execution
/// (and, before `docs/design/web-retirement.md`, the web workbench).
/// The session runtime remains owned by `ChatSession`.
/// `remember_root` (the interactive session root, if any) lets a
/// remembered project model rescue a provider whose catalog cache is
/// missing — applied unverified, like `/model` without a cache.
fn discover_live(remember_root: Option<&Path>) -> Result<Option<session::LiveProvider>, String> {
    let path = config::credentials::default_path()
        .map_err(|error| format!("live provider configuration unavailable: {error}"))?;
    let entries = config::credentials::load_file(&path)
        .map_err(|error| format!("live provider configuration unavailable: {error}"))?;
    let mut names = config::credentials::list_providers(&entries);
    names.extend(config::credentials::env_providers());
    // A bridged provider is only a candidate once its catalog is
    // cached (either in Wisp's catalog file or Pi's models files, or
    // SubQ Savant's built-in presets). Ambient credential discovery must
    // not break a session on a machine that merely has another harness
    // installed without usable models.
    names.extend(external_auth::providers().into_iter().filter(|name| {
        !session::read_catalog(name).is_empty()
            || !external_auth::pi_catalog_models(name).is_empty()
            || name == "subq"
    }));
    // Keyless endpoints are discoverable too, but only for the
    // providers that connect without a key: a bare base URL for a
    // keyed provider authenticates nothing and stays invisible.
    names.extend(
        config::credentials::keyless_providers(&entries)
            .into_iter()
            .filter(|name| provider::key_optional(name)),
    );
    names.sort();
    names.dedup();
    let mut ready = Vec::new();
    let mut failures = Vec::new();
    for name in names {
        // Expired OAuth grants refresh here (one attempt, written
        // back), so a rebooted session resumes live instead of silently
        // dropping to echo.
        let creds = match resolve_live(&path, &entries, &name) {
            Ok(creds) => creds,
            Err(error) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
        };
        let url = if creds.base_url.trim().is_empty() {
            match provider::default_base_url(&name) {
                Some(url) => url,
                None => {
                    failures.push(format!("{name}: no base URL configured"));
                    continue;
                }
            }
        } else {
            creds.base_url.trim()
        };
        // The config's model slot is the FALLBACK for a request that
        // names no model; the discovery below resolves the model from
        // the catalogue and names it on the request. "chat" was a
        // placeholder that looked like a real model id — a provider
        // that ever received it answered for a model called "chat".
        let adapter = match provider::OpenAiAdapter::with_shape(
            &provider::ProviderConfig::new(url, &creds.api_key, provider::UNSET_MODEL),
            provider::shape_for_provider(&name),
        ) {
            Ok(adapter) => adapter.with_credential(spend::credential_kind(creds.auth)),
            Err(error) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
        };
        let Some(model) = session::read_catalog(&name)
            .into_iter()
            .next()
            .or_else(|| {
                external_auth::pi_catalog_models(&name)
                    .into_iter()
                    .next()
                    .map(|m| m.id)
            })
            .or_else(|| (name == "subq").then(|| "subq-savant-latest".to_string()))
        else {
            // No cached catalog: a remembered project model still
            // applies (unverified) when this discovery runs for an
            // interactive session root; otherwise today's error stands.
            let rescued = remember_root
                .and_then(session::recall_model)
                .filter(|(provider, _)| provider == &name)
                .map(|(_, model)| model);
            let Some(model) = rescued else {
                failures.push(format!(
                    "{name}: credentials selected but no cached model; run `wisp models {name}`"
                ));
                continue;
            };
            ready.push(session::LiveProvider {
                name,
                model,
                source: session::LiveSource::Http(adapter),
            });
            continue;
        };
        ready.push(session::LiveProvider {
            name,
            model,
            source: session::LiveSource::Http(adapter),
        });
    }
    let remembered = remember_root.and_then(session::recall_model);
    select_live_provider(
        ready,
        &failures,
        remembered
            .as_ref()
            .map(|(name, model)| (name.as_str(), model.as_str())),
    )
}

/// Open the fullscreen terminal surface over `root`.
///
/// The keyboard comes from stdin and the frame goes to stdout, so both
/// have to be terminals. A stdout that is a file or a pipe would
/// receive the frames as escape sequences, and the plain contract is
/// that a redirected stream never sees one. stderr may be redirected
/// freely: the frame never touches it, and the driver's own errors
/// landing in a log is the right place for them.
#[cfg(feature = "tui")]
fn run_tui(root: &Path) {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!(
            "wisp: the terminal surface needs a terminal; use `wisp chat` for the plain \
             prompt loop, or `wisp exec` for a one-shot turn"
        );
        std::process::exit(2);
    }
    std::fs::create_dir_all(root).unwrap_or_else(|error| {
        eprintln!("cannot create session root {}: {error}", root.display());
        std::process::exit(1);
    });
    let (live, discovery_error) = match discover_live(Some(root)) {
        Ok(live) => (live, None),
        Err(error) => (None, Some(error)),
    };
    let mut chat = session::ChatSession::open(root, live).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    chat.configure_fullscreen_provider(discovery_error.as_deref());
    match tui::run(&mut chat) {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(error) => {
            eprintln!("wisp: {}", plain::printable(&error));
            std::process::exit(1);
        }
    }
}

/// A build without the `tui` feature still resolves the name and says
/// where the same work lives, rather than reporting an unknown command.
#[cfg(not(feature = "tui"))]
fn run_tui(_root: &Path) {
    eprintln!(
        "wisp: this build has no fullscreen terminal surface; use `wisp chat` for the \
         plain prompt loop, or `wisp exec` for a one-shot turn"
    );
    std::process::exit(2);
}

/// `wisp chat [session-root]`: the line-oriented prompt loop. No
/// alternate screen or live transcript: settled replies print once
/// on stdout, necessary questions print on stderr, and approval
/// questions are answered explicitly via the same line input.
///
/// The session, its journal and its provider live behind
/// `ChatSession`. When both stdin and stderr are terminals, line
/// input goes through the byte-wise editor in `plain.rs`
/// (completion, history; the terminal mode exists only while a
/// line is read and is restored before a turn runs). Every other
/// arrangement — pipes, redirects, scripts — keeps plain line
/// discipline exactly.
fn run_plain(root: &Path) {
    use std::io::IsTerminal;
    std::fs::create_dir_all(root).unwrap_or_else(|error| {
        eprintln!("cannot create session root {}: {error}", root.display());
        std::process::exit(1);
    });
    let live = discover_live(Some(root)).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    let mut chat = session::ChatSession::open(root, live).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    chat.configure_plain_provider();
    let stdin = std::io::stdin();
    let interactive = stdin.is_terminal();
    let edit = interactive && std::io::stderr().is_terminal();
    let result = if edit {
        plain::run_interactive(
            &mut chat,
            &mut stdin.lock(),
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
            &mut session::NullPump,
        )
    } else {
        plain::run(
            &mut chat,
            &mut stdin.lock(),
            &mut std::io::stdout().lock(),
            &mut std::io::stderr().lock(),
            interactive,
            &mut session::NullPump,
        )
    };
    match result {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(error) => {
            eprintln!("wisp: {}", plain::printable(&error));
            std::process::exit(1);
        }
    }
}
/// What `wisp exec` prints: the settled reply as text, or the
/// run's journaled events as NDJSON through the event grammar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecFormat {
    Text,
    Json,
    FinalJson,
}

/// Parses `--max-budget-usd` to micro-USD, without floating point:
/// dollars and up to six decimals, nothing else. A seventh
/// decimal refuses rather than truncates — silently narrowing
/// the operator's number would spend where they said stop.
/// Negative, empty, and non-numeric amounts refuse the same way.
fn parse_budget_usd(flag: &str, amount: &str) -> Result<u64, String> {
    let refusal = || format!("{flag} takes a non-negative decimal dollar amount, got {amount:?}");
    let (dollars, cents) = match amount.split_once('.') {
        Some((dollars, cents)) if !cents.is_empty() => (dollars, cents),
        Some(_) => return Err(refusal()),
        None => (amount, ""),
    };
    if dollars.is_empty()
        || cents.len() > 6
        || !dollars
            .bytes()
            .chain(cents.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return Err(refusal());
    }
    let dollars: u64 = dollars.parse().map_err(|_| refusal())?;
    let fraction = cents
        .bytes()
        .fold(0u64, |value, byte| value * 10 + u64::from(byte - b'0'))
        * 10u64.pow(6 - cents.len() as u32);
    dollars
        .checked_mul(1_000_000)
        .and_then(|whole| whole.checked_add(fraction))
        .ok_or_else(refusal)
}

#[derive(Debug, Clone)]
struct ExecArgs {
    root: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    demo: bool,
    level: session::SandboxLevel,
    budget: Option<session::SpendLimit>,
    format: ExecFormat,
    output_schema: Option<String>,
    prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExecParseError {
    Help,
    FullUsage,
    DirectExit2(String),
    ExecUsage(String),
}

fn validate_exec_provider(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.starts_with('-') {
        return Err(format!("invalid provider {raw:?}"));
    }
    config::credentials::normalize_provider(raw).ok_or_else(|| format!("unknown provider {raw:?}"))
}

fn validate_exec_model(raw: &str) -> Result<String, String> {
    if raw.is_empty()
        || raw.len() > 256
        || raw.starts_with('-')
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("invalid model id {raw:?}"));
    }
    Ok(raw.to_string())
}

fn parse_exec_args(rest: &[String]) -> Result<ExecArgs, ExecParseError> {
    if matches!(rest, [flag] if flag == "--help" || flag == "-h") {
        return Err(ExecParseError::Help);
    }
    let mut root = None;
    let mut provider: Option<String> = None;
    let mut model: Option<String> = None;
    let mut demo = false;
    let mut level = session::SandboxLevel::Off;
    let mut budget = None;
    let mut format = ExecFormat::Text;
    let mut output_schema: Option<String> = None;
    let mut words: Vec<String> = Vec::new();
    let mut index = 0;
    let mut flags_done = false;
    while index < rest.len() {
        let arg = &rest[index];
        if !flags_done && arg == "--session-root" {
            index += 1;
            let path = rest
                .get(index)
                .filter(|path| !path.is_empty() && !path.starts_with("--"));
            if root.is_some() || path.is_none() {
                return Err(ExecParseError::ExecUsage(
                    "specify one path with --session-root".to_string(),
                ));
            }
            root = path.cloned();
        } else if !flags_done && arg == "--provider" {
            if provider.is_some() {
                return Err(ExecParseError::ExecUsage(
                    "specify at most one --provider".to_string(),
                ));
            }
            index += 1;
            let Some(raw) = rest.get(index) else {
                return Err(ExecParseError::ExecUsage(
                    "--provider requires a value".to_string(),
                ));
            };
            provider = Some(validate_exec_provider(raw).map_err(ExecParseError::ExecUsage)?);
        } else if !flags_done && arg.starts_with("--provider=") {
            if provider.is_some() {
                return Err(ExecParseError::ExecUsage(
                    "specify at most one --provider".to_string(),
                ));
            }
            let raw = arg.strip_prefix("--provider=").unwrap_or("");
            provider = Some(validate_exec_provider(raw).map_err(ExecParseError::ExecUsage)?);
        } else if !flags_done && arg == "--model" {
            if model.is_some() {
                return Err(ExecParseError::ExecUsage(
                    "specify at most one --model".to_string(),
                ));
            }
            index += 1;
            let Some(raw) = rest.get(index) else {
                return Err(ExecParseError::ExecUsage(
                    "--model requires a value".to_string(),
                ));
            };
            model = Some(validate_exec_model(raw).map_err(ExecParseError::ExecUsage)?);
        } else if !flags_done && arg.starts_with("--model=") {
            if model.is_some() {
                return Err(ExecParseError::ExecUsage(
                    "specify at most one --model".to_string(),
                ));
            }
            let raw = arg.strip_prefix("--model=").unwrap_or("");
            model = Some(validate_exec_model(raw).map_err(ExecParseError::ExecUsage)?);
        } else if !flags_done && arg == "--demo" {
            demo = true;
        } else if !flags_done && arg == "--sandbox" {
            index += 1;
            let Some(name) = rest.get(index) else {
                return Err(ExecParseError::FullUsage);
            };
            level = session::Sandbox::parse(name).map_err(ExecParseError::DirectExit2)?;
        } else if !flags_done
            && matches!(arg.as_str(), "--max-budget-usd" | "--stop-after-budget-usd")
        {
            if budget.is_some() {
                return Err(ExecParseError::DirectExit2(
                    "specify only one spend limit".to_string(),
                ));
            }
            index += 1;
            let Some(amount) = rest.get(index) else {
                return Err(ExecParseError::FullUsage);
            };
            let micro = parse_budget_usd(arg, amount).map_err(ExecParseError::DirectExit2)?;
            budget = Some(if arg == "--max-budget-usd" {
                session::SpendLimit::Maximum(micro)
            } else {
                session::SpendLimit::StopAfter(micro)
            });
        } else if !flags_done && arg == "--output-schema" {
            if output_schema.is_some() {
                return Err(ExecParseError::ExecUsage(
                    "specify at most one --output-schema".to_string(),
                ));
            }
            index += 1;
            let Some(path) = rest.get(index) else {
                return Err(ExecParseError::ExecUsage(
                    "--output-schema requires a path".to_string(),
                ));
            };
            if path.is_empty() {
                return Err(ExecParseError::ExecUsage(
                    "--output-schema requires a path".to_string(),
                ));
            }
            output_schema = Some(path.clone());
        } else if !flags_done && arg.starts_with("--output-schema=") {
            if output_schema.is_some() {
                return Err(ExecParseError::ExecUsage(
                    "specify at most one --output-schema".to_string(),
                ));
            }
            let raw = arg.strip_prefix("--output-schema=").unwrap_or("");
            if raw.is_empty() {
                return Err(ExecParseError::ExecUsage(
                    "--output-schema requires a path".to_string(),
                ));
            }
            output_schema = Some(raw.to_string());
        } else if !flags_done && arg == "--format" {
            index += 1;
            let Some(name) = rest.get(index) else {
                return Err(ExecParseError::FullUsage);
            };
            format = match name.as_str() {
                "text" => ExecFormat::Text,
                "json" => ExecFormat::Json,
                "final-json" => ExecFormat::FinalJson,
                _ => {
                    return Err(ExecParseError::DirectExit2(format!(
                        "--format takes text, json, or final-json, not {name:?}"
                    )));
                }
            };
        } else if !flags_done && arg == "--" {
            // Preserve the legacy `exec ROOT -- PROMPT` form.
            if root.is_none() && words.len() == 1 {
                root = words.pop();
            }
            flags_done = true;
        } else if !flags_done && arg.starts_with("--") {
            return Err(ExecParseError::ExecUsage(format!("unknown flag {arg:?}")));
        } else {
            words.push(arg.clone());
        }
        index += 1;
    }
    let prompt = words.join(" ");
    if prompt.trim().is_empty() {
        return Err(ExecParseError::ExecUsage(
            "a prompt is required".to_string(),
        ));
    }
    if demo && (provider.is_some() || model.is_some()) {
        return Err(ExecParseError::ExecUsage(
            "--demo cannot be combined with --provider or --model".to_string(),
        ));
    }
    if demo && prompt.trim_start().starts_with(['/', '!']) {
        return Err(ExecParseError::ExecUsage(
            "--demo accepts a prompt only".to_string(),
        ));
    }
    if output_schema.is_some() && format != ExecFormat::FinalJson {
        return Err(ExecParseError::ExecUsage(
            "--output-schema requires --format final-json".to_string(),
        ));
    }
    Ok(ExecArgs {
        root,
        provider,
        model,
        demo,
        level,
        budget,
        format,
        output_schema,
        prompt,
    })
}

fn exec_usage(reason: &str) -> ! {
    eprintln!("wisp exec: {reason}");
    eprintln!("usage: {}", EXEC_USAGE);
    std::process::exit(2);
}

#[allow(clippy::too_many_arguments)]
fn run_exec(
    root: &Path,
    level: session::SandboxLevel,
    budget: Option<session::SpendLimit>,
    format: ExecFormat,
    demo: bool,
    provider: Option<&str>,
    model: Option<&str>,
    prompt: &str,
    schema: Option<&result_schema::ResultSchema>,
) {
    std::fs::create_dir_all(root).unwrap_or_else(|error| {
        let error = format!("cannot create session root {}: {error}", root.display());
        if format == ExecFormat::FinalJson {
            print_final_result(
                None,
                demo,
                "failed",
                (None, None),
                None,
                None,
                Some(&error),
                &RunUsage::empty(),
                None,
            );
        }
        eprintln!("{error}");
        std::process::exit(1);
    });
    let live = if demo {
        None
    } else if let Some(explicit_provider) = provider {
        match discover_explicit_live(explicit_provider, model, Some(root)) {
            Ok(live) => Some(live),
            Err(error) => {
                if matches!(format, ExecFormat::FinalJson) {
                    print_final_result(
                        None,
                        demo,
                        "failed",
                        (None, None),
                        None,
                        None,
                        Some(&error),
                        &RunUsage::empty(),
                        None,
                    );
                }
                eprintln!("wisp exec: {error}");
                std::process::exit(1);
            }
        }
    } else if let Some(explicit_model) = model {
        match discover_live(Some(root)) {
            Ok(Some(mut live)) => {
                live.model = explicit_model.to_string();
                Some(live)
            }
            Ok(None) => {
                let error = format!(
                    "live provider required for --model {explicit_model}; run `wisp login <provider>` first"
                );
                if matches!(format, ExecFormat::FinalJson) {
                    print_final_result(
                        None,
                        demo,
                        "failed",
                        (None, None),
                        None,
                        None,
                        Some(&error),
                        &RunUsage::empty(),
                        None,
                    );
                }
                eprintln!("wisp exec: {error}");
                std::process::exit(1);
            }
            Err(error) => {
                let error = format!(
                    "{error}; pass `--provider <name>` alongside `--model {explicit_model}`"
                );
                if matches!(format, ExecFormat::FinalJson) {
                    print_final_result(
                        None,
                        demo,
                        "failed",
                        (None, None),
                        None,
                        None,
                        Some(&error),
                        &RunUsage::empty(),
                        None,
                    );
                }
                eprintln!("wisp exec: {error}");
                std::process::exit(1);
            }
        }
    } else {
        match discover_live(Some(root)) {
            Ok(live) => live,
            Err(error) => {
                if matches!(format, ExecFormat::FinalJson) {
                    print_final_result(
                        None,
                        demo,
                        "failed",
                        (None, None),
                        None,
                        None,
                        Some(&error),
                        &RunUsage::empty(),
                        None,
                    );
                }
                eprintln!("wisp exec: {error}");
                std::process::exit(1);
            }
        }
    };
    let mut chat = match session::ChatSession::open(root, live) {
        Ok(chat) => chat,
        Err(error) => {
            if matches!(format, ExecFormat::FinalJson) {
                print_final_result(
                    None,
                    demo,
                    "failed",
                    (None, None),
                    None,
                    None,
                    Some(&error),
                    &RunUsage::empty(),
                    None,
                );
            }
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    if provider.is_some() || model.is_some() {
        if let Err(error) = chat.apply_explicit_model_override(provider, model) {
            if matches!(format, ExecFormat::FinalJson) {
                print_final_result(
                    None,
                    demo,
                    "failed",
                    (None, None),
                    None,
                    None,
                    Some(&error),
                    &RunUsage::empty(),
                    None,
                );
            }
            eprintln!("wisp exec: {error}");
            drop(chat);
            std::process::exit(1);
        }
    }
    chat.configure_exec_provider(demo);
    let stop = stop::StopFlag::new();
    stop::install_sigint(&stop);
    chat.set_exec_stop(&stop);
    chat.set_sandbox(level);
    if let Some(cap) = budget {
        if matches!(cap, session::SpendLimit::StopAfter(_)) {
            eprintln!("wisp exec: estimated spend is checked between requests. One request can exceed the threshold.");
        }
        chat.set_spend_limit(cap);
    }
    // The receipt's resume point: the journal's high-water before
    // this run, so `--format json` emits this run's events and not
    // the session's whole history.
    let start = chat.high_water_mark();
    let final_json = format == ExecFormat::FinalJson;
    let ui_wait_secs = std::env::var_os("WISP_WEB_UI_APPROVAL")
        .is_some_and(|value| value == "1")
        .then(|| {
            std::env::var("WISP_UI_ANSWER_WAIT_SECS")
                .ok()
                .and_then(|raw| raw.parse::<u64>().ok())
                .filter(|secs| *secs > 0)
                .unwrap_or(300)
        });
    let result = chat.exec_turn_with_approvals(prompt, final_json, ui_wait_secs);
    if !matches!(format, ExecFormat::Json | ExecFormat::FinalJson) {
        match result {
            Ok(reply) => println!("{reply}"),
            Err(reason) => {
                eprintln!("wisp exec: {reason}");
                drop(chat);
                std::process::exit(1);
            }
        }
        return;
    }
    // The receipt is the run's own events through the event
    // grammar — the same facts `wisp events` would show, not a
    // second truth. The session drops first so the replay never
    // contends with the open writer.
    let session_id = chat.session_id().as_str().to_string();
    let through = chat.high_water_mark();
    let partial = final_json && result.is_ok() && chat.exec_output_limited();
    let cancelled = chat.exec_was_cancelled();
    let provider_model = chat
        .exec_provider()
        .map(|(provider, model)| (provider.to_string(), model.to_string()));
    let mut failed = result.is_err() || partial;
    let mut outcome = if result.is_err() && cancelled {
        "cancelled"
    } else if partial {
        "partial"
    } else if failed {
        "failed"
    } else {
        "completed"
    }
    .to_string();
    let reply_value = result.as_ref().ok().cloned();
    let mut error_value = result.as_ref().err().cloned();
    if let Err(reason) = &result {
        eprintln!("wisp exec: {reason}");
    }
    if partial {
        eprintln!("wisp exec: provider reached its output limit");
    }
    drop(chat);
    let mut result_json: Option<provider::JVal> = None;
    if outcome == "completed" {
        if let Some(schema) = schema {
            let validation = match reply_value.as_deref() {
                None => Err("completed run has no reply".to_string()),
                Some(reply) => match provider::parse_json_floats(reply.as_bytes()) {
                    Ok(value) => match schema.validate(&value) {
                        Ok(()) => {
                            result_json = Some(value);
                            Ok(())
                        }
                        Err(errors) => Err(errors.join("; ")),
                    },
                    Err(error) => Err(format!("reply is not a JSON value ({error})")),
                },
            };
            if let Err(detail) = validation {
                let message = format!("output schema validation failed: {detail}");
                eprintln!("wisp exec: {message}");
                outcome = "failed".to_string();
                error_value = Some(message);
                failed = true;
            }
        }
    }
    if final_json {
        let usage = summarize_run_usage(root, &session_id, start, through);
        print_final_result(
            Some(&session_id),
            demo,
            &outcome,
            (start, through),
            provider_model
                .as_ref()
                .map(|(provider, model)| (provider.as_str(), model.as_str())),
            reply_value.as_deref(),
            error_value.as_deref(),
            &usage,
            result_json.as_ref(),
        );
    }
    let plan = events::Plan {
        dir: root.to_path_buf(),
        session: session_id.clone(),
        after: start,
        follow: false,
        poll_ms: 0,
    };
    if !final_json {
        if let Err(error) = through.map_or(Ok(()), |end| events::stream_through(&plan, end)) {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
    if failed {
        std::process::exit(1);
    }
}

fn jval_json(value: &provider::JVal) -> String {
    use provider::JVal;
    match value {
        JVal::Null => "null".to_string(),
        JVal::Bool(flag) => flag.to_string(),
        JVal::Int(number) => number.to_string(),
        JVal::Float(number) if number.is_finite() => format!("{number}"),
        JVal::Float(_) => "null".to_string(),
        JVal::Str(text) => provider::esc(text),
        JVal::Arr(items) => {
            let joined: Vec<String> = items.iter().map(jval_json).collect();
            format!("[{}]", joined.join(","))
        }
        JVal::Obj(pairs) => {
            let joined: Vec<String> = pairs
                .iter()
                .map(|(key, item)| format!("{}:{}", provider::esc(key), jval_json(item)))
                .collect();
            format!("{{{}}}", joined.join(","))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn print_final_result(
    session_id: Option<&str>,
    demo: bool,
    outcome: &str,
    (event_start, event_end): (Option<u64>, Option<u64>),
    provider_model: Option<(&str, &str)>,
    reply: Option<&str>,
    error: Option<&str>,
    usage: &RunUsage,
    result_json: Option<&provider::JVal>,
) {
    let value =
        |value: Option<u64>| value.map_or_else(|| "null".to_string(), |value| value.to_string());
    let json_text = |text: Option<&str>| text.map_or_else(|| "null".to_string(), provider::esc);
    let run_id = event_end
        .filter(|end| *end > event_start.unwrap_or(0))
        .zip(session_id)
        .map(|(_, session)| format!("{session}:{}", event_start.unwrap_or(0) + 1));
    let result_json = result_json.map_or_else(|| "null".to_string(), jval_json);
    println!(
        "{{\"schema\":\"eve/final-result-v0\",\"session_id\":{},\"run_id\":{},\"provider\":{},\"model\":{},\"demo\":{},\"outcome\":{},\"event_start\":{},\"event_end\":{},\"reply\":{},\"error\":{},\"result\":{},\"usage\":{}}}",
        json_text(session_id),
        json_text(run_id.as_deref()),
        json_text(provider_model.map(|(provider, _)| provider)),
        json_text(provider_model.map(|(_, model)| model)),
        demo,
        provider::esc(outcome),
        value(event_start),
        value(event_end),
        json_text(reply),
        json_text(error),
        result_json,
        usage.json()
    );
}

/// What `wisp login` does with the pasted line: keyless providers
/// (`provider::key_optional`) connect with nothing stored, so an
/// empty paste is a connect, not a refusal; every other provider
/// needs a stored key, so an empty paste refuses. A pasted key is
/// always stored, even for a keyless provider.
#[derive(Debug, PartialEq, Eq)]
enum LoginKeyAction {
    ConnectKeyless,
    StoreKey,
    RefuseEmpty,
}

fn login_key_action(provider: &str, key: &str) -> LoginKeyAction {
    if !key.is_empty() {
        return LoginKeyAction::StoreKey;
    }
    if provider::key_optional(provider) {
        LoginKeyAction::ConnectKeyless
    } else {
        LoginKeyAction::RefuseEmpty
    }
}

/// What a credential read produced.
#[derive(Debug, PartialEq, Eq)]
enum LoginRead {
    /// One line was read. It may be empty: an empty line is how a
    /// keyless provider is told to connect without a stored key.
    Line(String),
    /// EOF with no line at all — the operator aborted.
    Aborted,
}

/// What the login command does with what it read.
#[derive(Debug, PartialEq, Eq)]
enum LoginOutcome {
    /// A keyless provider: connect, and store nothing.
    ConnectKeyless,
    /// Store this key for the provider.
    StoreKey(String),
    /// The key was empty for a provider that needs one.
    RefuseEmpty,
    /// The operator aborted before sending a line.
    Aborted,
}

/// Turns a read into the outcome, so the policy is testable without a
/// terminal and the terminal path and the pipe path cannot drift apart.
fn login_outcome(provider: &str, read: LoginRead) -> LoginOutcome {
    match read {
        LoginRead::Aborted => LoginOutcome::Aborted,
        LoginRead::Line(text) => {
            let key = text.trim().to_string();
            match login_key_action(provider, &key) {
                LoginKeyAction::ConnectKeyless => LoginOutcome::ConnectKeyless,
                LoginKeyAction::RefuseEmpty => LoginOutcome::RefuseEmpty,
                LoginKeyAction::StoreKey => LoginOutcome::StoreKey(key),
            }
        }
    }
}

/// `wisp login <provider> [base-url]`: reads the key from stdin (one
/// line — pipe or redirect, never argv, which leaks via `ps`) and
/// stores it mode-0600. Prints names only, never the key.
///
/// A terminal reads ONE line with echo off: the key never reaches the
/// screen, and the documented "paste, then Enter" flow completes on
/// Enter instead of waiting for an EOF the prompt does not ask for.
/// Ctrl-D on an empty line is the abort the prompt names. A pipe keeps
/// the historical read-to-EOF contract, which is the form the usage
/// line documents (`wisp login <provider> < key.txt`).
fn run_login(provider: &str, base_url: Option<&str>) {
    use std::io::{IsTerminal, Read};
    let terminal = std::io::stdin().is_terminal();
    // The prompt is printed *after* the terminal stops echoing, not
    // before: a prompt that invites a key while the terminal is still
    // echoing loses that key to the screen and the scrollback.
    let prompt = if terminal {
        Some(if provider::key_optional(provider) {
            format!("{provider} needs no stored key: press Enter to connect directly, or paste a key to store it (Ctrl-D to abort):")
        } else {
            format!("paste the {provider} API key, then Enter (Ctrl-D to abort):")
        })
    } else {
        None
    };
    let read = if terminal {
        match plain::read_secret_line_with_prompt(prompt.as_deref()) {
            Ok(Some(text)) => LoginRead::Line(text),
            Ok(None) => LoginRead::Aborted,
            Err(error) => {
                eprintln!("cannot read key: {error}");
                std::process::exit(1);
            }
        }
    } else {
        let mut input = String::new();
        std::io::stdin()
            .read_to_string(&mut input)
            .unwrap_or_else(|error| {
                eprintln!("cannot read key from stdin: {error}");
                std::process::exit(1);
            });
        // A pipe that carried nothing is an empty key, not an abort:
        // the pipe form has no line to send, and the refusal the
        // operator sees is the one the empty key has always produced.
        match input.lines().next() {
            Some(text) => LoginRead::Line(text.to_string()),
            None => LoginRead::Line(String::new()),
        }
    };
    let key = match login_outcome(provider, read) {
        LoginOutcome::Aborted => {
            eprintln!("login aborted: nothing stored");
            std::process::exit(1);
        }
        LoginOutcome::RefuseEmpty => {
            eprintln!("empty key: nothing stored");
            std::process::exit(1);
        }
        LoginOutcome::ConnectKeyless => {
            // Keyless still persists the endpoint: a connect that
            // stores nothing is undiscoverable, and every later
            // command would fail asking for a login that already
            // happened. Bare login stores the default endpoint, so
            // the entry exists to discover.
            let endpoint = match base_url {
                Some(url) => url.to_string(),
                None => match provider::default_base_url(provider) {
                    Some(default) => default.to_string(),
                    None => {
                        eprintln!(
                            "no default endpoint for {provider} — pass a base URL: `wisp login {provider} <base-url>`"
                        );
                        std::process::exit(1);
                    }
                },
            };
            let path = config::credentials::default_path().unwrap_or_else(|error| {
                eprintln!("credentials path: {error}");
                std::process::exit(1);
            });
            config::credentials::store_keyless(&path, provider, &endpoint).unwrap_or_else(
                |error| {
                    eprintln!("login failed: {error}");
                    std::process::exit(1);
                },
            );
            println!("{provider} connects with no stored key (endpoint {endpoint})");
            return;
        }
        LoginOutcome::StoreKey(key) => key,
    };
    let path = config::credentials::default_path().unwrap_or_else(|error| {
        eprintln!("credentials path: {error}");
        std::process::exit(1);
    });
    config::credentials::store(&path, provider, &key, base_url.unwrap_or_default()).unwrap_or_else(
        |error| {
            eprintln!("login failed: {error}");
            std::process::exit(1);
        },
    );
    drop(key);
    if base_url.is_none() {
        match provider::default_base_url(provider) {
            Some(default) => println!(
                "logged in as {provider} ({}), default endpoint {default}",
                path.display()
            ),
            None => println!(
                "logged in as {provider} ({}), no default endpoint — pass a base URL next time",
                path.display()
            ),
        }
    } else {
        println!("logged in as {provider} ({})", path.display());
    }
}

/// Pure validation for `wisp default <provider> <model>`: the
/// provider normalized, the model id held to the same shape
/// `/model` accepts — non-empty, bounded, no whitespace (model
/// ids never contain spaces, so the argv split is unambiguous).
/// Catalog membership is deliberately not required: a default
/// naming a model ahead of the next TTL refresh is exactly the
/// MiniMax-M3.1-Flash case, and startup applies it unverified
/// just like a remembered pair. A provider that is not logged
/// in is refused by the caller, never written.
fn validate_default(provider: &str, model: &str) -> Result<String, String> {
    let provider = config::credentials::normalize_provider(provider)
        .ok_or_else(|| format!("unknown provider {provider:?}"))?;
    if model.is_empty() || model.len() > 128 || model.chars().any(char::is_whitespace) {
        return Err(format!("invalid model id {model:?}"));
    }
    Ok(provider)
}

/// `wisp default <provider> <model>`: persist the startup
/// default — the same per-project last-model file `/model
/// save` writes — without starting a session, so an ambiguous
/// credential list is broken by the operator's explicit choice
/// instead of forcing a logout. The root is the bare-`wisp`
/// default session root (`.wisp-chat` in the cwd), which is the
/// file startup reads back.
fn run_default(provider: &str, model: &str) {
    let provider = validate_default(provider, model).unwrap_or_else(|error| {
        eprintln!("wisp default: {error}");
        std::process::exit(1);
    });
    if !provider::key_optional(&provider) {
        let path = config::credentials::default_path().unwrap_or_else(|error| {
            eprintln!("credentials path: {error}");
            std::process::exit(1);
        });
        let entries = config::credentials::load_file(&path).unwrap_or_else(|error| {
            eprintln!("credentials: {error}");
            std::process::exit(1);
        });
        if external_auth::resolve(&entries, &provider).is_err() {
            eprintln!(
                "wisp default: {provider} is not logged in — run `wisp login {provider}` first"
            );
            std::process::exit(1);
        }
    }
    let root = Path::new(".wisp-chat");
    session::remember_model(root, &provider, model);
    match session::recall_model(root) {
        Some((saved, saved_model)) if saved == provider && saved_model == model => {
            println!("default model saved: {provider}/{model}");
        }
        _ => {
            eprintln!("wisp default: could not persist the default (no catalog dir)");
            std::process::exit(1);
        }
    }
}

/// `wisp logout <provider>`: removes the file-backed entry. A key
/// injected via process env stays in effect until unset (said so).
fn run_logout(provider: &str) {
    let path = config::credentials::default_path().unwrap_or_else(|error| {
        eprintln!("credentials path: {error}");
        std::process::exit(1);
    });
    let bridged = external_auth::external_credentials(provider).is_some();
    match config::credentials::remove(&path, provider) {
        Ok(()) => println!("logged out {provider}"),
        Err(config::credentials::CredentialsError::UnknownProvider { .. }) if bridged => {}
        Err(error) => {
            eprintln!("logout failed: {error}");
            std::process::exit(1);
        }
    }
    if bridged {
        println!(
            "external credentials remain enabled through {}; unset it to disconnect",
            external_auth::bridge_source_hint(provider)
        );
    }
}

/// `wisp login --oauth <provider> --device-url <url> --token-url
/// <url> --client-id <id> [--scope <scopes>]`: RFC 8628 device
/// flow (the Codex-style sign-in shape). Missing flags fall back
/// to `WISP_OAUTH_DEVICE_URL` / `WISP_OAUTH_TOKEN_URL` /
/// `WISP_OAUTH_CLIENT_ID` / `WISP_OAUTH_SCOPE`. Wisp ships no
/// built-in client id: the operator names the authorizer, so no
/// grant ever flows to an implicit third party.
fn run_oauth_login(rest: &[String]) {
    let mut provider: Option<&str> = None;
    let mut device_url: Option<String> = None;
    let mut token_url: Option<String> = None;
    let mut client_id: Option<String> = None;
    let mut scope: Option<String> = None;
    let mut index = 0;
    while index < rest.len() {
        let arg = rest[index].as_str();
        if arg == "--oauth" {
            index += 1;
        } else if arg == "--device-url"
            || arg == "--token-url"
            || arg == "--client-id"
            || arg == "--scope"
        {
            index += 1;
            if index >= rest.len() {
                usage();
            }
            let value = rest[index].clone();
            match arg {
                "--device-url" => device_url = Some(value),
                "--token-url" => token_url = Some(value),
                "--client-id" => client_id = Some(value),
                _ => scope = Some(value),
            }
            index += 1;
        } else if let Some(value) = arg.strip_prefix("--device-url=") {
            device_url = Some(value.to_string());
            index += 1;
        } else if let Some(value) = arg.strip_prefix("--token-url=") {
            token_url = Some(value.to_string());
            index += 1;
        } else if let Some(value) = arg.strip_prefix("--client-id=") {
            client_id = Some(value.to_string());
            index += 1;
        } else if let Some(value) = arg.strip_prefix("--scope=") {
            scope = Some(value.to_string());
            index += 1;
        } else if arg.starts_with("--") {
            usage();
        } else if provider.is_none() {
            provider = Some(arg);
            index += 1;
        } else {
            usage();
        }
    }
    let Some(provider) = provider else {
        usage();
    };
    let provider = config::credentials::normalize_provider(provider).unwrap_or_else(|| usage());
    let flag_or_env = |flag: Option<String>, env: &str| {
        flag.or_else(|| std::env::var(env).ok())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    // Endpoint presets fill what is public and stable (today:
    // Google); flags and env win over presets, and client id and
    // scope always stay operator-supplied.
    let preset = oauth::preset_for_provider(&provider);
    let (Some(device_url), Some(token_url), Some(client_id)) = (
        flag_or_env(device_url, "WISP_OAUTH_DEVICE_URL")
            .or_else(|| preset.map(|preset| preset.device_url.to_string())),
        flag_or_env(token_url, "WISP_OAUTH_TOKEN_URL")
            .or_else(|| preset.map(|preset| preset.token_url.to_string())),
        flag_or_env(client_id, "WISP_OAUTH_CLIENT_ID"),
    ) else {
        eprintln!(
            "oauth login needs --device-url, --token-url, and --client-id (or WISP_OAUTH_* env); preset providers like gemini still need --client-id"
        );
        std::process::exit(2);
    };
    let scope = flag_or_env(scope, "WISP_OAUTH_SCOPE").unwrap_or_default();
    let path = config::credentials::default_path().unwrap_or_else(|error| {
        eprintln!("credentials path: {error}");
        std::process::exit(1);
    });
    let request = oauth::DeviceRequest {
        provider: provider.clone(),
        device_url,
        token_url,
        client_id,
        scope,
    };
    match oauth::device_login(&request, &path) {
        Ok(summary) => {
            println!("logged in as {provider} via oauth ({})", path.display());
            if summary.expires_at == 0 && !summary.has_refresh {
                println!("note: no expiry and no refresh token — this grant cannot auto-renew");
            }
        }
        Err(error) => {
            eprintln!("oauth login failed: {error}");
            std::process::exit(1);
        }
    }
}

/// Resolves one provider for a live call: normal resolution,
/// plus one OAuth refresh attempt when the access token expired
/// and a refresh grant is stored. The refreshed grant is written
/// back before retrying, so the next command finds it fresh.
fn resolve_live(
    path: &Path,
    entries: &config::credentials::CredentialEntries,
    name: &str,
) -> Result<config::credentials::ProviderCredentials, String> {
    match external_auth::resolve(entries, name) {
        Err(config::credentials::CredentialsError::TokenExpired { .. }) => {
            let fresh = config::credentials::load_file(path).map_err(|error| error.to_string())?;
            let Some(grant) = config::credentials::oauth_grant(&fresh, name) else {
                return Err(format!(
                    "oauth token expired and no refresh grant stored — `wisp login --oauth {name} ...` again"
                ));
            };
            oauth::refresh_grant(&grant, path)?;
            let fresh = config::credentials::load_file(path).map_err(|error| error.to_string())?;
            config::credentials::resolve(&fresh, name).map_err(|error| error.to_string())
        }
        // No key and no grant, but a keyless endpoint: local
        // servers connect with nothing but the URL. Keyed
        // providers never land here — `key_optional` gates the
        // fallback, so a base URL alone cannot authenticate them.
        Err(error @ config::credentials::CredentialsError::UnknownProvider { .. })
            if provider::key_optional(name) =>
        {
            match (
                config::credentials::normalize_provider(name),
                config::credentials::keyless_base_url(entries, name),
            ) {
                (Some(provider), Some(base_url)) => Ok(config::credentials::ProviderCredentials {
                    provider,
                    api_key: String::new(),
                    base_url,
                    from_env: false,
                    auth: config::credentials::AuthSource::Keyless,
                }),
                _ => Err(error.to_string()),
            }
        }
        other => other.map_err(|error| error.to_string()),
    }
}

/// `wisp auth check [provider]`: readiness probe (the pi-style
/// auth check). Resolves each provider (refreshing an expired
/// OAuth grant once), then lists models with tight timeouts —
/// the cheapest request that proves the credential works.
/// Prints one `ok`/`FAIL` line per provider; exit 0 only when
/// every checked provider answers. Keys never print.
fn run_auth_check(only: Option<&str>) {
    let path = config::credentials::default_path().unwrap_or_else(|error| {
        eprintln!("credentials path: {error}");
        std::process::exit(1);
    });
    let entries = config::credentials::load_file(&path).unwrap_or_else(|error| {
        eprintln!("credentials: {error}");
        std::process::exit(1);
    });
    let names: Vec<String> = match only {
        Some(name) => vec![name.to_string()],
        None => {
            let mut names = config::credentials::list_providers(&entries);
            names.extend(config::credentials::env_providers());
            names.extend(external_auth::providers());
            names.sort();
            names.dedup();
            names
        }
    };
    if names.is_empty() {
        eprintln!("no providers configured — `wisp login <provider>` first");
        std::process::exit(1);
    }
    let mut failed = 0u32;
    for name in &names {
        match check_one(&path, &entries, name) {
            Ok(line) => println!("{line}"),
            Err(line) => {
                println!("{line}");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        std::process::exit(1);
    }
}

fn check_one(
    path: &Path,
    entries: &config::credentials::CredentialEntries,
    name: &str,
) -> Result<String, String> {
    let creds =
        resolve_live(path, entries, name).map_err(|error| format!("{name}: FAIL {error}"))?;
    let url = if creds.base_url.trim().is_empty() {
        provider::default_base_url(name)
            .ok_or_else(|| {
                format!("{name}: FAIL no base URL stored — `wisp login {name} <base-url>` first")
            })?
            .to_string()
    } else {
        creds.base_url.trim().to_string()
    };
    let source = match (&creds.auth, creds.from_env) {
        (config::credentials::AuthSource::ApiKey, true) => "api key from env",
        (config::credentials::AuthSource::ApiKey, false) => "api key from file",
        (config::credentials::AuthSource::OAuth, true) => "oauth token from env",
        (config::credentials::AuthSource::OAuth, false) => "oauth token from file",
        (config::credentials::AuthSource::Keyless, _) => "no key (local endpoint)",
        (config::credentials::AuthSource::External, _) => "api key from harness auth (read-only)",
    };
    let mut config = provider::ProviderConfig::new(&url, &creds.api_key, "auth-check");
    config.connect_timeout = std::time::Duration::from_secs(5);
    config.idle_timeout = std::time::Duration::from_secs(10);
    let adapter = provider::OpenAiAdapter::with_shape(&config, provider::shape_for_provider(name))
        .map_err(|error| format!("{name}: FAIL {error}"))?;
    drop(creds);
    match adapter.list_models() {
        Ok(models) => Ok(format!("{name}: ok ({} model(s), {source})", models.len())),
        Err(error) => Err(format!("{name}: FAIL {error}")),
    }
}

/// Registry URL presets: the bare word `models.dev` (any case)
/// expands to the community catalog — the public registry
/// opencode and friends pull instead of running a gateway;
/// anything else passes through as a full URL (validated at
/// fetch time).
fn registry_url(raw: &str) -> String {
    if raw.trim().eq_ignore_ascii_case("models.dev") {
        "https://models.dev/api.json".to_string()
    } else {
        raw.trim().to_string()
    }
}

/// Parses a registry catalog document tolerantly: Wisp's own
/// `{"ids": [...]}` cache shape, the OpenAI/Anthropic
/// `{"data": [{"id": …}]}` envelope, a Gemini-style
/// `{"models": [{"name": "models/…"}]}` list (or a
/// `{"models": {"<id>": …}}` map, same ids), or the models.dev
/// envelope (`{"<provider>": {"models": {"<id>": …}}}`, filtered
/// to `provider`). Caps at 1024 ids; empty or over-long ids are
/// skipped, never fatal.
fn parse_registry_ids(provider: &str, body: &[u8]) -> Result<Vec<String>, String> {
    /// One id into the capped list: empty and over-long ids are
    /// skipped, `strip` removes envelope prefixes (`models/`).
    fn push_id(ids: &mut Vec<String>, id: &str, strip: &str) {
        if ids.len() >= 1024 {
            return;
        }
        let id = id.strip_prefix(strip).unwrap_or(id);
        if !id.is_empty() && id.len() <= 256 {
            ids.push(id.to_string());
        }
    }
    // Float-tolerant parse: registry metadata carries decimal
    // costs (models.dev `1.25`), which the strict protocol entry
    // point rejects. Integers decode identically on both paths.
    let doc = provider::parse_json_floats(body).map_err(|error| error.to_string())?;
    // Wisp's own cache shape: bare string ids.
    if let Some(items) = doc.get("ids") {
        let mut ids = Vec::new();
        let mut index = 0;
        while let Some(entry) = items.nth(index) {
            index += 1;
            if let Some(id) = entry.as_str() {
                push_id(&mut ids, id, "");
            }
            if ids.len() >= 1024 {
                break;
            }
        }
        return Ok(ids);
    }
    // Vendor envelope: objects under `data` carrying `id`.
    if let Some(items) = doc.get("data") {
        let mut ids = Vec::new();
        let mut index = 0;
        while let Some(entry) = items.nth(index) {
            index += 1;
            if let Some(id) = entry.get("id").and_then(|id| id.as_str()) {
                push_id(&mut ids, id, "");
            }
            if ids.len() >= 1024 {
                break;
            }
        }
        return Ok(ids);
    }
    // Gemini envelope: `name` where OpenAI uses `id`. A map
    // instead of a list carries the same ids as keys.
    if let Some(items) = doc.get("models") {
        if let provider::JVal::Obj(entries) = items {
            let mut ids = Vec::new();
            for (id, _) in entries {
                push_id(&mut ids, id, "models/");
                if ids.len() >= 1024 {
                    break;
                }
            }
            return Ok(ids);
        }
        let mut ids = Vec::new();
        let mut index = 0;
        while let Some(entry) = items.nth(index) {
            index += 1;
            let id = entry
                .get("name")
                .and_then(|name| name.as_str())
                .or_else(|| entry.get("id").and_then(|id| id.as_str()));
            if let Some(id) = id {
                push_id(&mut ids, id, "models/");
            }
            if ids.len() >= 1024 {
                break;
            }
        }
        return Ok(ids);
    }
    // models.dev envelope: top-level provider keys, each with a
    // `models` map keyed by model id. Filtered to `provider`
    // (normalized both sides, so `open-ai` finds `openai`); the
    // one alias with evidence is `grok` → `xai`.
    if let provider::JVal::Obj(top) = &doc {
        let flat: String = provider
            .chars()
            .filter(|c| *c != '-' && *c != '_')
            .flat_map(|c| c.to_lowercase())
            .collect();
        let want = if flat == "grok" {
            "xai".to_string()
        } else {
            flat
        };
        for (key, section) in top {
            let flat_key: String = key
                .chars()
                .filter(|c| *c != '-' && *c != '_')
                .flat_map(|c| c.to_lowercase())
                .collect();
            if flat_key != want {
                continue;
            }
            let Some(models) = section.get("models") else {
                return Err(format!("registry provider {key:?} has no models map"));
            };
            if let provider::JVal::Obj(entries) = models {
                let mut ids = Vec::new();
                for (id, _) in entries {
                    push_id(&mut ids, id, "");
                    if ids.len() >= 1024 {
                        break;
                    }
                }
                return Ok(ids);
            }
            return Err(format!("registry provider {key:?} has no models map"));
        }
        return Err(format!(
            "registry has no provider {provider:?} ({} provider(s) listed)",
            top.len()
        ));
    }
    Err("registry document has no ids, data, models, or provider maps".to_string())
}

/// Converts models.dev dollars-per-million-tokens to micro-USD
/// per million. Only finite, non-negative values convert —
/// anything else skips the model (ids still list; pricing stays
/// static for it).
fn dollars_per_million_to_micro(usd: f64) -> Option<u64> {
    if !usd.is_finite() || usd < 0.0 {
        return None;
    }
    let micro = (usd * 1_000_000.0).round();
    if micro > u64::MAX as f64 {
        return Some(u64::MAX);
    }
    Some(micro as u64)
}

/// Registry cost rows for one provider: walks the models.dev
/// envelope (`{provider: {models: {id: {cost: {input, output}}}}}`)
/// and converts each priced model. Never errors — an empty vec
/// simply skips the overlay write. Other envelopes carry no
/// costs and yield nothing.
fn extract_overlay_rates(provider: &str, body: &[u8]) -> Vec<provider::OverlayRate> {
    let mut rates = Vec::new();
    let Ok(doc) = provider::parse_json_floats(body) else {
        return rates;
    };
    for (id, meta) in registry_models(provider, &doc) {
        if rates.len() >= 1024 {
            break;
        }
        let cost = meta.get("cost").unwrap_or(&provider::JVal::Null);
        let Some(input) = cost.get("input").and_then(|n| n.as_f64()) else {
            continue;
        };
        let Some(output) = cost.get("output").and_then(|n| n.as_f64()) else {
            continue;
        };
        let (Some(prompt), Some(completion)) = (
            dollars_per_million_to_micro(input),
            dollars_per_million_to_micro(output),
        ) else {
            continue;
        };
        rates.push(provider::OverlayRate {
            id,
            prompt_per_million_micro: prompt,
            completion_per_million_micro: completion,
        });
    }
    rates
}

/// The registry's context windows for one provider: an exact model id
/// with the window its context must fit.
///
/// The registry publishes the window beside the price, under the
/// model's `limit`. A model without one yields nothing — an unknown
/// window is a missing fact, never a guess.
fn extract_overlay_windows(provider: &str, body: &[u8]) -> Vec<provider::OverlayWindow> {
    let mut windows = Vec::new();
    let Ok(doc) = provider::parse_json_floats(body) else {
        return windows;
    };
    for (id, meta) in registry_models(provider, &doc) {
        if windows.len() >= 1024 {
            break;
        }
        let Some(context) = meta.get("limit").and_then(|limit| limit.get("context")) else {
            continue;
        };
        let Some(tokens) = context.as_u64() else {
            continue;
        };
        if tokens == 0 {
            continue;
        }
        windows.push(provider::OverlayWindow {
            id,
            context_tokens: tokens,
        });
    }
    windows
}

/// The registry's model rows for one provider, as `(id, meta)` pairs.
///
/// The provider key is matched the way the overlay's rows are keyed:
/// flattened, lowercased, with `grok` folding into `xai`.
fn registry_models<'a>(
    provider: &str,
    doc: &'a provider::JVal,
) -> Vec<(String, &'a provider::JVal)> {
    let provider::JVal::Obj(top) = doc else {
        return Vec::new();
    };
    let flat: String = provider
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(|c| c.to_lowercase())
        .collect();
    let want = if flat == "grok" {
        "xai".to_string()
    } else {
        flat
    };
    let mut rows = Vec::new();
    for (key, section) in top {
        let flat_key: String = key
            .chars()
            .filter(|c| *c != '-' && *c != '_')
            .flat_map(|c| c.to_lowercase())
            .collect();
        if flat_key != want {
            continue;
        }
        let Some(models) = section.get("models") else {
            continue;
        };
        let provider::JVal::Obj(entries) = models else {
            continue;
        };
        for (id, meta) in entries {
            if id.is_empty() || id.len() > 256 {
                continue;
            }
            rows.push((id.clone(), meta));
        }
    }
    rows
}

/// Writes the pricing overlay beside the catalog cache
/// (`pricing-<provider>.json`, integers only). Overwrites on
/// every cost-bearing fetch, so a provider that stops
/// publishing costs keeps its last overlay until a fetch with
/// costs replaces it — rows are keyed by exact id and only
/// ever shadow the static table for those ids. The file also
/// carries the registry's context windows, so the strip can say
/// how full the context is.
fn write_pricing_overlay(
    provider: &str,
    url: &str,
    rates: &[provider::OverlayRate],
    windows: &[provider::OverlayWindow],
) {
    let path = session::pricing_path(provider);
    let mut body = format!(
        "{{\"source\":{},\"fetched_at\":{},\"rates\":{{",
        provider::esc(url),
        now_unix_secs()
    );
    for (index, rate) in rates.iter().enumerate() {
        if index > 0 {
            body.push(',');
        }
        body.push_str(&provider::esc(&rate.id));
        body.push_str(&format!(
            ":{{\"prompt\":{},\"completion\":{}}}",
            rate.prompt_per_million_micro, rate.completion_per_million_micro
        ));
    }
    body.push_str("},\"windows\":{");
    for (index, window) in windows.iter().enumerate() {
        if index > 0 {
            body.push(',');
        }
        body.push_str(&provider::esc(&window.id));
        body.push_str(&format!(":{}", window.context_tokens));
    }
    body.push_str("}}");
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            eprintln!("warning: pricing overlay dir failed for {provider}");
            return;
        }
    }
    if std::fs::write(&path, body).is_err() {
        eprintln!("warning: pricing overlay write failed for {provider}");
    }
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Registry TTL: `WISP_CATALOG_TTL_SECS` overrides the 24h
/// default; unparsable means default, `0` means always fetch.
const DEFAULT_REGISTRY_TTL_SECS: u64 = 24 * 3600;

fn registry_ttl_secs() -> u64 {
    std::env::var("WISP_CATALOG_TTL_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_REGISTRY_TTL_SECS)
}

/// True when a cache fetched at `fetched_at` is still inside its
/// TTL at `now`. A future stamp (clock skew) counts as fresh —
/// skew must cause at most a skipped fetch, never a refetch
/// loop. A zero TTL never counts as fresh.
fn registry_cache_fresh(now: u64, fetched_at: u64, ttl: u64) -> bool {
    ttl > 0 && fetched_at <= now && now - fetched_at < ttl || ttl > 0 && fetched_at > now
}

/// `wisp models` against a registry URL: keyless GET (registries
/// are public catalogs), tolerant parse, same cache file as the
/// vendor path. A fresh cache (inside the TTL) serves without
/// network unless `--refresh` forces the pull. Offline-first: a
/// fetch failure falls back to the stale cache with a warning
/// (exit 0); only a failure with no cache at all exits 1.
/// Cost-bearing fetches also refresh the pricing overlay.
fn run_registry_models(provider: &str, url: &str, force_refresh: bool) {
    // A fresh cache serves without network (the registry pull
    // is megabytes; opencode-style TTL, not a live check).
    // `--refresh` forces the pull; a missing cache always pulls.
    if !force_refresh {
        let ttl = registry_ttl_secs();
        if let Some((fetched_at, source)) = session::read_catalog_meta(provider) {
            if source == url && registry_cache_fresh(now_unix_secs(), fetched_at, ttl) {
                let cached = session::read_catalog(provider);
                if !cached.is_empty() {
                    for id in &cached {
                        println!("{id}");
                    }
                    eprintln!(
                        "{} model(s) from cache (fresh, --refresh to update)",
                        cached.len()
                    );
                    return;
                }
            }
        }
    }
    // Community catalogs are megabytes (models.dev serves ~2 MB
    // and growing); the cap stays well under the transport max.
    let reason = match provider::http_get(
        url,
        &[],
        8 << 20,
        provider::DEFAULT_CONNECT_TIMEOUT,
        provider::DEFAULT_IDLE_TIMEOUT,
    ) {
        Ok(response) if response.status == 200 => {
            match parse_registry_ids(provider, &response.body) {
                Ok(ids) if !ids.is_empty() => {
                    session::write_model_cache(provider, &ids).unwrap_or_else(|error| {
                        eprintln!("catalog cache write: {error}");
                        std::process::exit(1);
                    });
                    session::write_catalog_meta(provider, now_unix_secs(), url);
                    let rates = extract_overlay_rates(provider, &response.body);
                    let windows = extract_overlay_windows(provider, &response.body);
                    if !rates.is_empty() || !windows.is_empty() {
                        write_pricing_overlay(provider, url, &rates, &windows);
                        if !rates.is_empty() {
                            eprintln!("{} price row(s) from registry", rates.len());
                        }
                        if !windows.is_empty() {
                            eprintln!("{} context window(s) from registry", windows.len());
                        }
                    }
                    for id in &ids {
                        println!("{id}");
                    }
                    eprintln!(
                        "{} model(s), cached at {}",
                        ids.len(),
                        session::catalog_path(provider).display()
                    );
                    return;
                }
                Ok(_) => "registry returned no model ids".to_string(),
                Err(error) => error,
            }
        }
        Ok(response) => format!("registry status {}", response.status),
        Err(error) => error.to_string(),
    };
    let cached = session::read_catalog(provider);
    if cached.is_empty() {
        eprintln!("models fetch failed: {reason}");
        std::process::exit(1);
    }
    for id in &cached {
        println!("{id}");
    }
    eprintln!("{} stale model(s) from cache ({reason})", cached.len());
}

/// Accumulated usage ledger for one session root, as data.
/// Reported by `wisp usage` (the retired workbench's `/api/v1/usage`
/// route reported the same sums before `docs/design/web-retirement.md`).
pub(crate) struct UsageLedger {
    pub turns: u64,
    pub prompt: u64,
    pub completion: u64,
    pub total: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    /// The last record's context: fresh prompt plus cache, the size
    /// the model was handed most recently. A reading, not a sum —
    /// the context grows with the conversation rather than
    /// accumulating. Zero when the journal holds no usage.
    pub context_used: u64,
    pub cost_micro: u64,
    pub priced_turns: u64,
    pub unpriced: u64,
    /// Provider rounds whose usage was not reported. They are not
    /// billed turns: unknown is never zero.
    pub incomplete: u64,
    pub latency_ms: u64,
    pub attempts: u64,
    pub pricing_version: u32,
    pub skipped: u64,
    pub by_model: std::collections::BTreeMap<String, (u64, u64)>,
}

/// Sums every journaled [`looplib::CallUsage`] record for the session
/// the root journals under, read-only (no lock, no writes). Corrupt usage
/// lines are skipped and counted, never fatal — the summary must
/// survive one bad frame. An unreadable journal errors instead
/// of reporting zeros-as-success.
pub(crate) fn summarize_usage(root: &Path) -> Result<UsageLedger, String> {
    // Not the opening default: a root reached by `/new` journals as
    // `chat-1`, and reading `chat` there reported zeros-as-success for
    // billed turns the journal plainly held.
    let session = session::live_session_id(root);
    let mut ledger = UsageLedger {
        turns: 0,
        prompt: 0,
        completion: 0,
        total: 0,
        cache_read: 0,
        cache_write: 0,
        context_used: 0,
        cost_micro: 0,
        priced_turns: 0,
        unpriced: 0,
        incomplete: 0,
        latency_ms: 0,
        attempts: 0,
        pricing_version: 0,
        skipped: 0,
        by_model: std::collections::BTreeMap::new(),
    };
    corelib::segments::replay_session_dir(&root.join("segments"), &session, |item| {
        let corelib::journal::ReplayItem::Record(record) = item else {
            return true;
        };
        if record.event().kind != corelib::EventKind::Usage {
            return true;
        }
        let payload = String::from_utf8_lossy(record.event().payload.as_slice());
        match looplib::CallUsage::parse(&payload) {
            Some(billed) => {
                if !billed.reported {
                    ledger.incomplete += 1;
                    return true;
                }
                ledger.turns += 1;
                ledger.prompt = ledger.prompt.saturating_add(billed.prompt_tokens);
                ledger.completion = ledger.completion.saturating_add(billed.completion_tokens);
                ledger.total = ledger.total.saturating_add(billed.total_tokens);
                ledger.cache_read = ledger.cache_read.saturating_add(billed.cache_read_tokens);
                ledger.cache_write = ledger.cache_write.saturating_add(billed.cache_write_tokens);
                // The replay runs oldest-first, so the last record
                // wins: the context is a reading, not a sum.
                ledger.context_used = billed.context_tokens();
                ledger.latency_ms = ledger.latency_ms.saturating_add(billed.latency_ms);
                ledger.attempts = ledger.attempts.saturating_add(u64::from(billed.attempts));
                ledger.pricing_version = ledger.pricing_version.max(billed.pricing_version);
                match billed.cost_usd_micro {
                    Some(micro) => {
                        ledger.cost_micro = ledger.cost_micro.saturating_add(micro);
                        ledger.priced_turns += 1;
                    }
                    None => ledger.unpriced += 1,
                }
                // A routed call groups under its landing with the
                // selection beside it: same physical pair via two
                // virtuals is two rows, because the routes chose
                // them for different reasons.
                let key = match &billed.via {
                    Some(selection) => format!("{} (via {selection})", billed.model),
                    None => billed.model,
                };
                let entry = ledger.by_model.entry(key).or_insert((0, 0));
                entry.0 += 1;
                entry.1 = entry.1.saturating_add(billed.total_tokens);
            }
            None => ledger.skipped += 1,
        }
        true
    })
    .map_err(|error| format!("usage replay failed: {error}"))?;
    Ok(ledger)
}

/// Usage recorded inside one exec run's event range, as data for the
/// typed final result. Complete counters are facts; incomplete or
/// corrupt records make `complete` false and the total cost null.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RunUsage {
    rounds: u64,
    reported_rounds: u64,
    incomplete_rounds: u64,
    skipped_corrupt: u64,
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    unpriced_rounds: u64,
    priced_cost_usd_micro: u64,
}

impl RunUsage {
    fn empty() -> Self {
        Self {
            rounds: 0,
            reported_rounds: 0,
            incomplete_rounds: 0,
            skipped_corrupt: 0,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            unpriced_rounds: 0,
            priced_cost_usd_micro: 0,
        }
    }

    fn complete(&self) -> bool {
        self.incomplete_rounds == 0 && self.skipped_corrupt == 0
    }

    fn cost_usd_micro(&self) -> Option<u64> {
        (self.complete() && self.unpriced_rounds == 0).then_some(self.priced_cost_usd_micro)
    }

    fn json(&self) -> String {
        let cost = match self.cost_usd_micro() {
            Some(micro) => micro.to_string(),
            None => "null".to_string(),
        };
        format!(
            "{{\"complete\":{},\"rounds\":{},\"reported_rounds\":{},\"incomplete_rounds\":{},\"skipped_corrupt\":{},\"prompt_tokens\":{},\"completion_tokens\":{},\"total_tokens\":{},\"cache_read_tokens\":{},\"cache_write_tokens\":{},\"unpriced_rounds\":{},\"cost_usd_micro\":{cost}}}",
            self.complete(),
            self.rounds,
            self.reported_rounds,
            self.incomplete_rounds,
            self.skipped_corrupt,
            self.prompt_tokens,
            self.completion_tokens,
            self.total_tokens,
            self.cache_read_tokens,
            self.cache_write_tokens,
            self.unpriced_rounds,
        )
    }
}

/// Sums usage frames within `(start, end]` of one session's journal,
/// behind the same bounded replay `wisp usage` uses. A corrupt frame
/// counts as incomplete, never as a silent zero.
fn summarize_run_usage(
    root: &Path,
    session: &str,
    start: Option<u64>,
    end: Option<u64>,
) -> RunUsage {
    let mut usage = RunUsage::empty();
    let Some(end) = end else {
        return usage;
    };
    let after = start.unwrap_or(0);
    if end <= after {
        return usage;
    }
    let Ok(session_id) = corelib::SessionId::new(session) else {
        usage.skipped_corrupt += 1;
        return usage;
    };
    let replay =
        corelib::segments::replay_session_dir(&root.join("segments"), &session_id, |item| {
            let corelib::journal::ReplayItem::Record(record) = item else {
                return true;
            };
            let sequence = record.event().sequence.get();
            if sequence <= after || sequence > end {
                return true;
            }
            if record.event().kind != corelib::EventKind::Usage {
                return true;
            }
            usage.rounds += 1;
            let payload = String::from_utf8_lossy(record.event().payload.as_slice());
            let Some(billed) = looplib::CallUsage::parse(&payload) else {
                usage.skipped_corrupt += 1;
                return true;
            };
            if !billed.reported {
                usage.incomplete_rounds += 1;
                return true;
            }
            usage.reported_rounds += 1;
            usage.prompt_tokens = usage.prompt_tokens.saturating_add(billed.prompt_tokens);
            usage.completion_tokens = usage
                .completion_tokens
                .saturating_add(billed.completion_tokens);
            usage.total_tokens = usage.total_tokens.saturating_add(billed.total_tokens);
            usage.cache_read_tokens = usage
                .cache_read_tokens
                .saturating_add(billed.cache_read_tokens);
            usage.cache_write_tokens = usage
                .cache_write_tokens
                .saturating_add(billed.cache_write_tokens);
            match billed.cost_usd_micro {
                Some(micro) => {
                    usage.priced_cost_usd_micro = usage.priced_cost_usd_micro.saturating_add(micro);
                }
                None => usage.unpriced_rounds += 1,
            }
            true
        });
    if replay.is_err() {
        usage.skipped_corrupt += 1;
    }
    usage
}

/// `wisp usage [session-root]`: aggregates the EVE-55 ledger.
fn run_usage(root: &Path) {
    let ledger = summarize_usage(root).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    println!("billed turns: {}", ledger.turns);
    println!("prompt tokens: {}", ledger.prompt);
    println!("cache read tokens: {}", ledger.cache_read);
    println!("cache write tokens: {}", ledger.cache_write);
    println!("completion tokens: {}", ledger.completion);
    println!("total tokens: {}", ledger.total);
    println!(
        "estimated cost: ${:.6}",
        ledger.cost_micro as f64 / 1_000_000.0
    );
    if ledger.unpriced > 0 {
        println!("unpriced turns (no estimate row): {}", ledger.unpriced);
    }
    if ledger.incomplete > 0 {
        println!("incomplete usage turns: {}", ledger.incomplete);
    }
    println!("provider latency ms: {}", ledger.latency_ms);
    for (model, (model_turns, model_tokens)) in &ledger.by_model {
        println!("model {model}: {model_turns} turn(s), {model_tokens} token(s)");
    }
    if ledger.skipped > 0 {
        println!("skipped corrupt usage records: {}", ledger.skipped);
    }
}

/// `wisp state [session-root]`: the supervisor's snapshot — which
/// session, which recalled pair, what spend, how full the context
/// is. Reads settled facts without joining the session, so a
/// supervisor polls it the way it polls `wisp events`. Deliberately
/// silent about the thinking level (session memory, unjournaled)
/// and liveness (no file answers "streaming").
fn run_state(root: &Path) {
    let ledger = summarize_usage(root).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    println!("session: {}", session::live_session_id(root).as_str());
    let pair = session::recall_model(root);
    match &pair {
        Some((provider, model)) => println!("live: {provider}/{model}"),
        None => println!("live: none"),
    }
    println!("billed turns: {}", ledger.turns);
    println!("prompt tokens: {}", ledger.prompt);
    println!("cache read tokens: {}", ledger.cache_read);
    println!("cache write tokens: {}", ledger.cache_write);
    println!("completion tokens: {}", ledger.completion);
    println!("total tokens: {}", ledger.total);
    if ledger.incomplete > 0 {
        println!("incomplete usage turns: {}", ledger.incomplete);
    }
    println!(
        "estimated cost: ${:.6}",
        ledger.cost_micro as f64 / 1_000_000.0
    );
    // The context fill against the recalled pair's window. No pair
    // or no window prints nothing rather than a percentage against
    // nothing — the tenths arithmetic matches `/usage` exactly.
    if let Some((provider, model)) = pair.as_ref() {
        if let Some(window) = session::model_context_window(provider, model).filter(|w| *w > 0) {
            println!(
                "{}",
                session::format_context_fill(ledger.context_used, window)
            );
        }
    }
}

/// `wisp report [session-root] [--out <file>]`: renders the settled
/// state of a finished run as static text: the header, the transcript,
/// the calls with their measured durations, the results, the approvals
/// the gate decided, and the spend. The same document `/report` renders
/// from the live view, read back from the journal instead.
///
/// **Pipes stay plain.** Pretty output goes to a terminal or to the
/// file the operator names, never to a redirected stdout unasked
/// (`docs/design/plain-cli-v0.md`): a redirected stdout without
/// `--out` is refused rather than filled, and `--out` refuses to
/// overwrite.
fn run_report(root: &Path, out: Option<&str>) {
    use std::io::IsTerminal;
    // Name the root when it is not there. The journal error that
    // otherwise surfaces is `writer filesystem: No such file or
    // directory (os error 2)`, which names an internal component and
    // tells the operator nothing: they cannot tell a mistyped path
    // from a broken store, and the likely cause is a typo.
    if !root.exists() {
        eprintln!(
            "report: no session root at {} — check the path, or run `wisp chat` there first",
            root.display()
        );
        std::process::exit(1);
    }
    let facts = session::ChatSession::report_facts_for_journal(root).unwrap_or_else(|error| {
        eprintln!("report: {error}");
        std::process::exit(1);
    });
    let report = crate::report::render_run_report(&facts);
    match deliver_report_text(&report, out, std::io::stdout().is_terminal()) {
        Ok(Some(wrote)) => println!("{wrote}"),
        Ok(None) => print!("{report}"),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

/// Delivers a rendered report: to the file the operator named, or to
/// the terminal. A redirected stdout without `--out` is refused
/// rather than filled — pretty output never goes to a pipe unasked.
/// The `terminal` parameter is the caller's own reading: the caller
/// owns the check, so a test can pin it.
///
/// Returns the confirmation to print when a file was written, or
/// `None` when the caller should print the report itself (terminal).
fn deliver_report_text(
    report: &str,
    out: Option<&str>,
    terminal: bool,
) -> Result<Option<String>, String> {
    if let Some(path) = out {
        let path = Path::new(path);
        if path.exists() {
            return Err(format!(
                "report: {} already exists, refusing to overwrite",
                path.display()
            ));
        }
        std::fs::write(path, report.as_bytes())
            .map_err(|error| format!("report: could not write {}: {error}", path.display()))?;
        return Ok(Some(format!("report: wrote {}", path.display())));
    }
    if !terminal {
        return Err(
            "report: a redirected stdout stays plain, so the report goes to a file: use --out <file>"
                .to_string(),
        );
    }
    Ok(None)
}

/// `wisp models <provider>`: fetches the live catalog, prints ids,
/// and caches them for the web and headless projections. The wire shape follows the provider
/// name; an empty stored URL falls back to the documented `https://`
/// default served by the vendored TLS stack.
/// `wisp models <provider> [--refresh]`: refreshes the model
/// catalog. Registry URLs serve from a fresh cache without
/// network (TTL, `WISP_CATALOG_TTL_SECS`); `--refresh` forces the
/// pull. Vendor endpoints always call live.
///
/// A contributed provider's declared catalog: the plugin name and
/// its manifest-ordered model ids, or `None` when no enabled plugin
/// contributes `provider`. Pure over runtime manifests: the
/// unit-testable seam under `wisp models`.
fn contributed_models_from_runtimes(
    runtimes: &[install::RuntimePlugin],
    provider: &str,
) -> Option<(String, Vec<String>)> {
    let wanted = config::credentials::normalize_provider(provider);
    runtimes.iter().find_map(|runtime| {
        runtime.abi.contributions.iter().find_map(|contribution| {
            if contribution.kind != pluginapi::registry::ContributionKind::Provider {
                return None;
            }
            let declared = config::credentials::normalize_provider(&contribution.name);
            if declared.as_deref() == wanted.as_deref() {
                Some((runtime.name.clone(), contribution.models.clone()))
            } else {
                None
            }
        })
    })
}

/// The enabled local plugins' answer for `provider`, read through
/// an inspector that never creates, locks, or writes — inert
/// discovery even against a missing store.
fn contributed_models(provider: &str) -> Option<(String, Vec<String>)> {
    let config =
        crate::loadout::load_local_plugin_config(&config::default_config_path()).ok()??;
    let inspector = install::PluginInspector::new(&config.dir);
    let runtimes = inspector.enabled_runtime(&config.allow).ok()?;
    contributed_models_from_runtimes(&runtimes, provider)
}

fn run_models(provider: &str, force_refresh: bool) {
    // A contributed provider's models come from its manifest, not a
    // fetch: no credential, no endpoint, no cache write. A refresh
    // flag is meaningless against a static manifest and reads the
    // same rows.
    if let Some((plugin, models)) = contributed_models(provider) {
        if models.is_empty() {
            eprintln!(
                "{provider} is contributed by plugin {plugin} and declares no models \
                 (the model id stays operator-typed)"
            );
        } else {
            for id in &models {
                println!("{id}");
            }
            eprintln!(
                "{} model(s) contributed by plugin {plugin} (static manifest; no fetch, no cache)",
                models.len()
            );
        }
        std::process::exit(0);
    }
    let path = config::credentials::default_path().unwrap_or_else(|error| {
        eprintln!("credentials path: {error}");
        std::process::exit(1);
    });
    let entries = config::credentials::load_file(&path).unwrap_or_else(|error| {
        eprintln!("credentials: {error}");
        std::process::exit(1);
    });
    // A registry URL opts the provider out of the vendor call:
    // public catalog, no key needed, stale cache on failure.
    // The bare word `models.dev` names the community registry.
    let registry = registry_url(&config::credentials::catalog_url(&entries, provider));
    if !registry.is_empty() {
        run_registry_models(provider, &registry, force_refresh);
        return;
    }
    let creds = resolve_live(&path, &entries, provider).unwrap_or_else(|error| {
        eprintln!("{error} — run `wisp login {provider}` first (`--oauth` for token grants)");
        std::process::exit(1);
    });
    // Empty stored URL means the provider default (documented
    // `https://` endpoints, served by the vendored TLS stack).
    let url = if creds.base_url.trim().is_empty() {
        match provider::default_base_url(provider) {
            Some(default) => default.to_string(),
            None => {
                eprintln!(
                    "no base URL stored for {provider} — `wisp login {provider} <base-url>` first"
                );
                std::process::exit(1);
            }
        }
    } else {
        creds.base_url.trim().to_string()
    };
    let shape = provider::shape_for_provider(provider);
    let adapter = provider::OpenAiAdapter::with_shape(
        &provider::ProviderConfig::new(&url, &creds.api_key, "models"),
        shape,
    )
    .unwrap_or_else(|error| {
        eprintln!("provider config: {error}");
        std::process::exit(1);
    });
    drop(creds);
    let models = adapter.list_models().unwrap_or_else(|error| {
        eprintln!("models fetch failed: {error}");
        std::process::exit(1);
    });
    let ids: Vec<String> = models.iter().map(|model| model.id.clone()).collect();
    session::write_model_cache(provider, &ids).unwrap_or_else(|error| {
        eprintln!("catalog cache write: {error}");
        std::process::exit(1);
    });
    for id in &ids {
        println!("{id}");
    }
    eprintln!(
        "{} model(s), cached at {}",
        ids.len(),
        session::catalog_path(provider).display()
    );
}

#[cfg(test)]
mod login_tests {
    use super::login_key_action;
    use super::login_outcome;
    use super::LoginKeyAction;
    use super::LoginOutcome;
    use super::LoginRead;

    #[test]
    fn empty_paste_connects_keyless_and_refuses_keyed() {
        for provider in ["ollama", "lmstudio", "loopback", "llamacpp"] {
            assert_eq!(
                login_key_action(provider, ""),
                LoginKeyAction::ConnectKeyless,
                "{provider} connects with no stored key"
            );
        }
        for provider in ["openai", "anthropic", "my-proxy"] {
            assert_eq!(
                login_key_action(provider, ""),
                LoginKeyAction::RefuseEmpty,
                "{provider} still demands a paste"
            );
        }
    }

    #[test]
    fn pasted_key_always_stores() {
        for provider in ["ollama", "openai"] {
            assert_eq!(
                login_key_action(provider, "sk-test"),
                LoginKeyAction::StoreKey,
                "{provider} stores a pasted key"
            );
        }
    }

    /// The terminal path reads one line and treats EOF as the abort the
    /// prompt names. Before the fix the read ran to EOF, so the key was
    /// submitted only by the very keystroke the prompt labelled "abort",
    /// and an empty line was indistinguishable from an abort.
    #[test]
    fn a_terminal_eof_aborts_instead_of_submitting_a_key() {
        assert_eq!(
            login_outcome("openai", LoginRead::Aborted),
            LoginOutcome::Aborted,
            "Ctrl-D with no line is the abort, not an empty key"
        );
        assert_eq!(
            login_outcome("openai", LoginRead::Line(String::new())),
            LoginOutcome::RefuseEmpty,
            "an empty line is an empty key, which a keyed provider refuses"
        );
        assert_eq!(
            login_outcome("ollama", LoginRead::Line(String::new())),
            LoginOutcome::ConnectKeyless,
            "an empty line is how a keyless provider is told to connect"
        );
        assert_eq!(
            login_outcome("ollama", LoginRead::Aborted),
            LoginOutcome::Aborted,
            "a keyless provider still aborts on Ctrl-D"
        );
    }

    /// A pasted key is stored with its surrounding whitespace gone and
    /// nothing else changed.
    #[test]
    fn a_pasted_key_is_stored_trimmed() {
        assert_eq!(
            login_outcome("openai", LoginRead::Line("  sk-test  ".to_string())),
            LoginOutcome::StoreKey("sk-test".to_string()),
            "the stored key is the trimmed line"
        );
    }
}

#[cfg(test)]
mod registry_tests {
    use super::{
        deliver_report_text, dollars_per_million_to_micro, extract_overlay_rates,
        extract_overlay_windows, parse_registry_ids, registry_cache_fresh, registry_url,
        select_live_provider, session, validate_default,
    };

    #[test]
    fn registry_url_expands_the_community_alias() {
        assert_eq!(registry_url("models.dev"), "https://models.dev/api.json");
        assert_eq!(registry_url("  MODELS.DEV "), "https://models.dev/api.json");
        assert_eq!(
            registry_url("http://127.0.0.1:9/c.json"),
            "http://127.0.0.1:9/c.json"
        );
    }

    #[test]
    fn models_dev_envelope_filters_to_provider() {
        let doc = r#"{
            "zai": {"models": {"glm-5": {"cost": {"input": 1}}, "glm-4.6": {}}},
            "openai": {"models": {"gpt-5": {}}}
        }"#;
        assert_eq!(
            parse_registry_ids("zai", doc.as_bytes()).expect("parses"),
            vec!["glm-5".to_string(), "glm-4.6".to_string()]
        );
        assert_eq!(
            parse_registry_ids("OpenAI", doc.as_bytes()).expect("case-insensitive"),
            vec!["gpt-5".to_string()]
        );
        let error = parse_registry_ids("ghost", doc.as_bytes()).unwrap_err();
        assert!(error.contains("no provider"), "{error}");
        assert!(error.contains("2 provider(s)"), "{error}");
    }

    #[test]
    fn grok_alias_finds_xai_models() {
        let doc = r#"{"xai": {"models": {"grok-4": {}}}}"#;
        assert_eq!(
            parse_registry_ids("grok", doc.as_bytes()).expect("parses"),
            vec!["grok-4".to_string()]
        );
    }

    #[test]
    fn decimal_costs_convert_to_micro() {
        assert_eq!(dollars_per_million_to_micro(1.25), Some(1_250_000));
        assert_eq!(dollars_per_million_to_micro(0.0), Some(0));
        assert_eq!(dollars_per_million_to_micro(2.0), Some(2_000_000));
        assert_eq!(dollars_per_million_to_micro(-1.0), None);
        assert_eq!(dollars_per_million_to_micro(f64::INFINITY), None);
        assert_eq!(dollars_per_million_to_micro(f64::NAN), None);
    }

    #[test]
    fn overlay_rates_come_from_priced_models_only() {
        let doc = br#"{"zai":{"models":{
            "glm-5":{"cost":{"input":1.0,"output":2.0}},
            "glm-free":{"cost":{"input":0,"output":0}},
            "glm-nocost":{},
            "glm-half":{"cost":{"input":1.0}}
        }}}"#;
        let rates = extract_overlay_rates("zai", doc);
        assert_eq!(rates.len(), 2, "{rates:?}");
        assert_eq!(rates[0].id, "glm-5");
        assert_eq!(rates[0].prompt_per_million_micro, 1_000_000);
        assert_eq!(rates[0].completion_per_million_micro, 2_000_000);
        assert_eq!(rates[1].id, "glm-free");
        assert_eq!(rates[1].prompt_per_million_micro, 0);
        // Other envelopes and providers yield nothing, never an
        // error (the overlay write is simply skipped).
        assert!(extract_overlay_rates("zai", br#"{"ids":["a"]}"#).is_empty());
        assert!(extract_overlay_rates("ghost", doc).is_empty());
        assert!(extract_overlay_rates("zai", b"nope").is_empty());
    }

    #[test]
    fn the_context_windows_come_from_the_registry_limits() {
        let doc = br#"{"zai":{"models":{
            "glm-5":{"cost":{"input":1.0,"output":2.0},"limit":{"context":200000,"output":8192}},
            "glm-nolimit":{"cost":{"input":1.0,"output":2.0}},
            "glm-zero":{"limit":{"context":0}},
            "glm-strlimit":{"limit":{"context":"lots"}}
        }}}"#;
        let windows = extract_overlay_windows("zai", doc);
        assert_eq!(windows.len(), 1, "{windows:?}");
        assert_eq!(windows[0].id, "glm-5");
        assert_eq!(windows[0].context_tokens, 200_000);
        // A model with no limit, a zero limit, and a limit that is not
        // a number have no window: an unknown window is a missing
        // fact, never a guess.
        // Other envelopes and providers yield nothing, never an error.
        assert!(extract_overlay_windows("ghost", doc).is_empty());
        assert!(extract_overlay_windows("zai", b"nope").is_empty());
    }

    #[test]
    fn cache_freshness_math() {
        // Inside the TTL: fresh. Boundary and past: stale.
        assert!(registry_cache_fresh(1000, 900, 200));
        assert!(!registry_cache_fresh(1000, 800, 200));
        assert!(!registry_cache_fresh(1000, 900, 0));
        // Future stamps (clock skew) count as fresh: skew skips
        // a fetch, it never forces a refetch loop.
        assert!(registry_cache_fresh(1000, 2000, 200));
    }

    #[test]
    fn older_envelopes_still_parse() {
        assert_eq!(
            parse_registry_ids("any", br#"{"ids":["a","b"]}"#).expect("parses"),
            vec!["a".to_string(), "b".to_string()]
        );
        assert_eq!(
            parse_registry_ids("any", br#"{"data":[{"id":"c"}]}"#).expect("parses"),
            vec!["c".to_string()]
        );
        assert_eq!(
            parse_registry_ids("any", br#"{"models":{"d":{}}}"#).expect("parses"),
            vec!["d".to_string()]
        );
        assert!(parse_registry_ids("any", br#"{"nope":[]}"#).is_err());
    }

    fn fake_live(name: &str) -> session::LiveProvider {
        let adapter = provider::OpenAiAdapter::new(&provider::ProviderConfig::new(
            "http://127.0.0.1:1",
            "test-key",
            "test-model",
        ))
        .expect("test adapter config");
        session::LiveProvider {
            name: name.to_string(),
            model: "test-model".to_string(),
            source: session::LiveSource::Http(adapter),
        }
    }

    #[test]
    fn multiple_ready_live_providers_fail_actionably() {
        let error =
            match select_live_provider(vec![fake_live("zeta"), fake_live("alpha")], &[], None) {
                Ok(_) => panic!("ambiguous selection must not fall back to echo"),
                Err(error) => error,
            };
        assert!(error.contains("ambiguous"), "{error}");
        assert!(error.contains("alpha, zeta"), "{error}");
        assert!(error.contains("wisp default"), "{error}");
    }

    /// The tiebreak every other CLI offers the operator: a saved
    /// selection wins over an ambiguous ready set, and the
    /// remembered model comes with it. A default naming a
    /// provider that is not ready keeps the ambiguity error —
    /// the startup gate must not resurrect a logged-out key.
    #[test]
    fn a_saved_default_breaks_ambiguity() {
        let selected = select_live_provider(
            vec![fake_live("zeta"), fake_live("alpha")],
            &[],
            Some(("zeta", "mz")),
        )
        .expect("a resolvable default selects");
        let selected = selected.expect("a selection is made");
        assert_eq!(selected.name, "zeta", "the saved provider wins");
        assert_eq!(selected.model, "mz", "and so does the saved model");
    }

    #[test]
    fn a_saved_default_naming_absent_provider_keeps_ambiguity() {
        let error = match select_live_provider(
            vec![fake_live("zeta"), fake_live("alpha")],
            &[],
            Some(("ghost", "mg")),
        ) {
            Ok(_) => panic!("a dead default must not look like a solution"),
            Err(error) => error,
        };
        assert!(error.contains("ambiguous"), "{error}");
        assert!(error.contains("alpha, zeta"), "{error}");
    }

    #[test]
    fn default_validation_normalizes_and_bounds_the_pair() {
        assert_eq!(
            validate_default("MiniMax", "MiniMax-M3.1-Flash"),
            Ok("minimax".to_string())
        );
        assert!(validate_default("!", "m").is_err(), "bad provider refused");
        assert!(
            validate_default("minimax", "").is_err(),
            "empty model refused"
        );
        assert!(
            validate_default("minimax", "has space").is_err(),
            "model ids never contain spaces"
        );
        assert!(
            validate_default("minimax", &"x".repeat(129)).is_err(),
            "overlong model refused"
        );
    }

    #[test]
    fn no_ready_live_provider_keeps_local_echo() {
        assert!(select_live_provider(Vec::new(), &[], None)
            .expect("empty discovery is intentional echo")
            .is_none());
    }

    #[test]
    fn a_pipe_without_out_is_refused_not_filled() {
        let error = deliver_report_text("run report\n", None, false)
            .expect_err("a redirected stdout gets no report");
        assert!(
            error.contains("--out"),
            "the refusal names the way out: {error}"
        );
    }

    #[test]
    fn a_terminal_without_out_gets_the_report() {
        assert_eq!(
            deliver_report_text("run report\n", None, true),
            Ok(None),
            "the caller prints the report itself"
        );
    }

    #[test]
    fn out_writes_the_file_and_refuses_to_overwrite() {
        let dir = std::env::temp_dir().join(format!(
            "wisp-report-delivery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duty| duty.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let path = dir.join("run-report.txt");
        let confirmation =
            deliver_report_text("run report\n", Some(path.to_str().expect("path")), true)
                .expect("file delivery works on a pipe too")
                .expect("a file write confirms");
        assert!(
            std::fs::read_to_string(&path).expect("report written") == "run report\n",
            "the file carries the report"
        );
        assert!(
            confirmation.contains("wrote"),
            "the caller prints a confirmation"
        );
        let error = deliver_report_text("changed\n", Some(path.to_str().expect("path")), true)
            .expect_err("an existing file is never overwritten");
        assert!(error.contains("refusing to overwrite"), "{error}");
        assert!(
            std::fs::read_to_string(&path).expect("report kept") == "run report\n",
            "the first report stands"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_saved_default_applies_with_exactly_one_ready_provider() {
        let selected = select_live_provider(vec![fake_live("zeta")], &[], Some(("zeta", "mz")))
            .expect("a resolvable default selects");
        let selected = selected.expect("a selection is made");
        assert_eq!(selected.name, "zeta", "the single ready provider is used");
        assert_eq!(
            selected.model, "mz",
            "the saved model replaces the first catalog model"
        );
    }

    #[test]
    fn a_saved_default_match_does_not_hide_broken_providers() {
        let error = match select_live_provider(
            vec![fake_live("zeta"), fake_live("alpha")],
            &["broken: bad key".to_string()],
            Some(("zeta", "mz")),
        ) {
            Ok(_) => panic!("a broken credential must not be silently skipped"),
            Err(error) => error,
        };
        assert!(error.contains("partially unavailable"), "{error}");
        assert!(error.contains("broken: bad key"), "{error}");
    }

    #[test]
    fn one_ready_provider_with_named_failures_is_not_silent() {
        let error = match select_live_provider(
            vec![fake_live("ready")],
            &["stale: no cached model".to_string()],
            None,
        ) {
            Ok(_) => panic!("partial configuration must be actionable"),
            Err(error) => error,
        };
        assert!(error.contains("partially unavailable"), "{error}");
        assert!(error.contains("ready provider: ready"), "{error}");
        assert!(error.contains("stale: no cached model"), "{error}");
    }
}

#[cfg(test)]
mod contributed_models_tests {
    use super::contributed_models_from_runtimes;

    fn runtime(
        name: &str,
        contributions: Vec<pluginapi::registry::Contribution>,
    ) -> install::RuntimePlugin {
        install::RuntimePlugin {
            name: name.to_string(),
            version: "0.1.0".to_string(),
            root: std::path::PathBuf::from("/nonexistent"),
            entry: std::path::PathBuf::from("/nonexistent/bin/plugin"),
            args: Vec::new(),
            abi: install::AbiDescriptor {
                protocol: "v0".to_string(),
                contributions,
                tools: Vec::new(),
                args: Vec::new(),
            },
        }
    }

    fn provider(name: &str, models: &[&str]) -> pluginapi::registry::Contribution {
        pluginapi::registry::Contribution {
            kind: pluginapi::registry::ContributionKind::Provider,
            name: name.to_string(),
            models: models.iter().map(|model| model.to_string()).collect(),
        }
    }

    #[test]
    fn contributed_models_resolve_by_normalized_provider_name() {
        let runtimes = vec![
            runtime("other", vec![provider("other-ai", &["om"])]),
            runtime(
                "fixture",
                vec![
                    pluginapi::registry::Contribution {
                        kind: pluginapi::registry::ContributionKind::Tool,
                        name: "fixture/read".to_string(),
                        models: Vec::new(),
                    },
                    provider("fixture-provider", &["fm-a", "fm-b"]),
                ],
            ),
        ];
        // Both spellings reach the dashed provider; tool
        // contributions never answer a provider query.
        for query in ["fixture-provider", "fixture_provider"] {
            assert_eq!(
                contributed_models_from_runtimes(&runtimes, query),
                Some((
                    "fixture".to_string(),
                    vec!["fm-a".to_string(), "fm-b".to_string()]
                )),
                "{query} resolves to the declared catalog"
            );
        }
        assert_eq!(
            contributed_models_from_runtimes(&runtimes, "fixture/read"),
            None,
            "a tool contribution is not a provider"
        );
        assert_eq!(
            contributed_models_from_runtimes(&runtimes, "nope"),
            None,
            "an unknown provider is not contributed"
        );
    }

    #[test]
    fn an_undeclared_catalog_is_some_with_no_models() {
        let runtimes = vec![runtime("bare", vec![provider("bare-ai", &[])])];
        assert_eq!(
            contributed_models_from_runtimes(&runtimes, "bare-ai"),
            Some(("bare".to_string(), Vec::new())),
            "contributed-but-undeclared still answers, with no models"
        );
    }
}
