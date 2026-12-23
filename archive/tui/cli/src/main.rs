//! Wisp CLI: binary wiring for the core, terminal/driver, and headless hosts.
//!
//! The local web workbench was retired on 2026-Q? per
//! `docs/design/web-retirement.md`: `mod web`, `parse_web_port`, the
//! `CommandId::Web` arm, the `wisp-web` dependency, and the workbench-only
//! methods on `ChatSession` were all removed with the `wisp-web` crate.

//!
//! The `session/` subdirectory is intentionally absent: a 2026-10-14 audit
//! found its files undeclared by any mod statement and therefore not
//! compiled. Do not recreate it without first declaring the modules here
//! and resolving the missing `SessionView::set_mask_input` API the picker
//! depends on. See `docs/design/pi-terminal-parity.md`.

mod command_contrib;
mod fanout;
mod fleet;
mod goals;
mod loadout;
mod mcp;
mod oauth;
mod plugin;
mod queue;
mod session;
mod share;
mod turn;

use cli::command_registry::{CommandError, CommandId, CommandRegistry, InvocationSource};
use cli::themes;
use tuilib::styles::Roles;
use std::path::Path;

fn usage() -> ! {
    eprintln!("usage: wisp [tui [session-root]]");
    eprintln!(
        "       wisp exec [session-root] [--sandbox off|workspace|read-only] [--] <prompt...>"
    );
    eprintln!("       wisp usage [session-root]");
    eprintln!("       wisp fanout <session-root> <workers> <task words...>");
    eprintln!("       wisp fleet run --dir <dir> [--sessions N] [--turns M] [--tools a,b]");
    eprintln!("       wisp fleet status --dir <dir>");
    eprintln!("       wisp worker --session-root <dir> --session <id>");
    eprintln!("       wisp login <provider> [base-url] < key.txt");
    eprintln!("       wisp login --oauth <provider> --device-url <u> --token-url <u> --client-id <id> [--scope <s>]");
    eprintln!("       wisp auth check [provider]");
    eprintln!("       wisp models <provider> [--refresh]");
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
    eprintln!("       wisp share keygen|export|verify|import|trust-add|trust-list|trust-remove ...");
    eprintln!("       wisp goals status [session-root] [--json]");
    eprintln!("       wisp goals progress [session-root] [--json]");
    eprintln!("       wisp goals cursor [session-root] [--json]");
    eprintln!("       wisp goals quarantine [session-root]");
    eprintln!("       wisp queue run <queue-file> [--session-root <dir>] [--name <queue>]");
    eprintln!("       wisp queue status [session-root] [--name <queue>] [--json]");
    eprintln!("With no subcommand, wisp opens the terminal surface; `wisp exec` runs one-shot");
    eprintln!("turns in a pipe. `wisp web` is retired; the browser workbench is gone, so the");
    eprintln!("command prints that notice and exits 2. `wisp chat` is retired the same way.");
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
    let mut args = invocation.args.into_iter();
    match invocation.id {
        CommandId::Version => println!("wisp {}", env!("CARGO_PKG_VERSION")),
        CommandId::Help => print!("{}", registry.help()),
        CommandId::Web => {
            // `wisp web` is retired and the workbench crate is gone
            // (`docs/design/web-retirement.md` step 7). The registry
            // still resolves the name so the operator who types it
            // gets guidance, not an "unknown command" wall — then
            // exits non-zero without ever starting a listener.
            eprintln!(
                "wisp web is retired; the browser workbench is gone. \
                 Use `wisp tui` for the terminal surface, or `wisp exec` for \
                 one-shot turns. See docs/design/web-retirement.md."
            );
            std::process::exit(2);
        }
        CommandId::Chat => {
            let _ = args.next();
            if args.next().is_some() {
                usage();
            }
            eprintln!("wisp chat is retired; use `wisp tui` for the terminal surface, or `wisp exec` for one-shot CLI turns");
            std::process::exit(2);
        }
        CommandId::Tui => {
            let (dir, extra) = (args.next(), args.next());
            if extra.is_some() {
                usage();
            }
            run_tui(Path::new(&dir.unwrap_or_else(|| ".wisp-chat".to_string())));
        }
        CommandId::Exec => {
            // `wisp exec [root] [--sandbox LEVEL] [--] prompt words...`:
            // crossing `--` keeps prompts starting with `--` intact.
            let rest: Vec<String> = args.collect();
            let mut root = ".wisp-chat".to_string();
            let mut level = session::SandboxLevel::Off;
            let mut words: Vec<String> = Vec::new();
            let mut index = 0;
            let mut flags_done = false;
            while index < rest.len() {
                let arg = &rest[index];
                if !flags_done && arg == "--sandbox" {
                    index += 1;
                    let Some(name) = rest.get(index) else {
                        usage();
                    };
                    level = session::Sandbox::parse(name).unwrap_or_else(|error| {
                        eprintln!("{error}");
                        std::process::exit(2);
                    });
                } else if !flags_done && arg == "--" {
                    flags_done = true;
                } else if !flags_done && arg.starts_with("--") {
                    usage();
                } else if words.is_empty() && index == 0 && !arg.starts_with('-') {
                    if rest.len() > 1 {
                        root = arg.clone();
                    } else {
                        words.push(arg.clone());
                    }
                } else {
                    words.push(arg.clone());
                }
                index += 1;
            }
            if words.is_empty() {
                usage();
            }
            run_exec(Path::new(&root), level, &words.join(" "));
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
            run_usage(Path::new(&dir.unwrap_or_else(|| ".wisp-chat".to_string())));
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
            replay(Path::new(&dir), &session);
        }
        CommandId::Run => {
            let (flag, dir, session, extra) = (args.next(), args.next(), args.next(), args.next());
            let (Some("--headless"), Some(dir), session, None) =
                (flag.as_deref(), dir, session, extra)
            else {
                usage();
            };
            run_headless(Path::new(&dir), session.as_deref(), false);
        }
        CommandId::List => {
            let (dir, extra) = (args.next(), args.next());
            let (Some(dir), None) = (dir, extra) else {
                usage();
            };
            list(Path::new(&dir));
        }
        CommandId::Resume => {
            let (flag, dir, session, extra) = (args.next(), args.next(), args.next(), args.next());
            let (Some("--headless"), Some(dir), Some(session), None) =
                (flag.as_deref(), dir, session, extra)
            else {
                usage();
            };
            run_headless(Path::new(&dir), Some(&session), true);
        }
        CommandId::Eval => {
            let (verb, dir, extra) = (args.next(), args.next(), args.next());
            let (Some("run"), Some(dir), None) = (verb.as_deref(), dir, extra) else {
                usage();
            };
            run_eval(Path::new(&dir));
        }
        CommandId::Mcp => mcp::run(args.collect()),
        CommandId::Share => share::run(args.collect()),
        CommandId::Goals => goals::run(args.collect()),
        CommandId::Queue => queue::run(args.collect()),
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
        | CommandId::Docs
        | CommandId::Policy
        | CommandId::Trust
        | CommandId::Edit
        | CommandId::Checkpoint
        | CommandId::Restore
        | CommandId::Compact
        | CommandId::Diff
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
        | CommandId::Reload
        | CommandId::Hotkeys
        | CommandId::Session
        | CommandId::Quit
        | CommandId::Goal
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
    let root = Path::new(&args[0]);
    let count: usize = match args[1].parse() {
        Ok(count) if count >= 1 => count,
        _ => usage(),
    };
    let task = args[2..].join(" ");
    if task.trim().is_empty() {
        usage();
    }
    std::fs::create_dir_all(root).unwrap_or_else(|error| {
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
    let report =
        fanout::run(root, &launch, &fanout::specs(count, &task), &stop).unwrap_or_else(|error| {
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
    let live = discover_live(None).unwrap_or_else(|error| {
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

/// Local, offline skill management. Installation validates a skill, writes
/// it atomically under the explicit root, then rebuilds the approval catalog
/// so the printed names prove the registry/catalog projection.
fn run_skills(mut args: impl Iterator<Item = String>) -> ! {
    let Some(action) = args.next() else {
        usage();
    };
    match action.as_str() {
        "list" => {
            let root = args
                .next()
                .unwrap_or_else(|| ".wisp-chat/skills".to_string());
            if args.next().is_some() {
                usage();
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
            let Some(source) = args.next() else {
                usage();
            };
            let mut root = ".wisp-chat/skills".to_string();
            let mut replace = false;
            for argument in args {
                if argument == "--replace" {
                    replace = true;
                } else if root == ".wisp-chat/skills" {
                    root = argument;
                } else {
                    usage();
                }
            }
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
                    root = argument;
                } else {
                    usage();
                }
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

/// Install-store management over `wisp-install`. Every source is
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
        .load(
            &config::default_config_path(),
            config::LayerKind::User,
        )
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
                        eprintln!("plugin status failed: {error}");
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
                "plugin enable failed: plugin {target:?} is not allowlisted in the user layer"
            );
            std::process::exit(1);
        }
        let inspector = install::PluginInspector::new(Path::new(&store_dir));
        let status = inspector.status(target).unwrap_or_else(|error| {
            eprintln!("plugin enable failed: {error}");
            std::process::exit(1);
        });
        if !status.abi_valid || status.build_pending {
            eprintln!(
                "plugin enable failed: plugin {target:?} has no valid static ABI-v0 descriptor or still needs build approval"
            );
            std::process::exit(1);
        }
    }
    let (mut installer, recovery) = install::Installer::open(Path::new(&store_dir))
        .unwrap_or_else(|error| {
            eprintln!("cannot open plugin store {store_dir}: {error}");
            std::process::exit(1);
        });
    for tag in &recovery.discarded_staging {
        eprintln!("recovered: discarded staging {tag}");
    }
    for tag in &recovery.restored_from_backup {
        eprintln!("recovered: restored {tag} from backup");
    }
    for tag in &recovery.dropped_backup {
        eprintln!("recovered: dropped committed backup {tag}");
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
                    eprintln!("plugin remove failed: {error}");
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
                    eprintln!("plugin enable failed: {error}");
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
                    eprintln!("plugin disable failed: {error}");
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
                    eprintln!("plugin approve-build failed: {error}");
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
                    if !is_update && installer.status(&target).is_ok_and(|s| !s.enabled) {
                        println!("next: wisp plugin enable {target}");
                    }
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!("plugin store failed: {error}");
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
                        "scaffolded plugin {name} in {dir} ({} files)",
                        written.len()
                    );
                    for path in &written {
                        println!("  {}", path.display());
                    }
                    println!("next: wisp plugin dev {dir}");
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
                eprintln!("trace: cannot read {frames_file}: {error}");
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
        "loadout" => {
            if args.next().is_some() {
                usage();
            }
            match plugin::loadout_report() {
                Ok(report) => {
                    print!("{report}");
                    std::process::exit(0);
                }
                Err(report) => {
                    eprint!("{report}");
                    eprintln!("loadout incomplete: ship the member binaries beside wisp");
                    std::process::exit(1);
                }
            }
        }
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
        AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, RunOutcome, ToolError,
        ToolExecutor,
    };
    use pluginapi::approval::{
        ApprovalPolicy, ParamField, ParamKind, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor,
    };
    use pluginapi::registry::{
        Activator, Contribution, ContributionKind, Disposable, Registry,
    };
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
        let runner = frontend::headless::HeadlessRunner::open(
            dir.as_path(),
            session_id.clone(),
            "wisp-cli",
        )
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
    let report = agent_loop.run(0).unwrap_or_else(|error| {
        eprintln!("loop run failed: {error}");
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
    let runner = frontend::headless::HeadlessRunner::open(dir, session_id, "wisp-cli")
        .unwrap_or_else(|error| {
            eprintln!("headless open failed: {error}");
            std::process::exit(1);
        });
    let replay = runner.replay(None).unwrap_or_else(|error| {
        eprintln!("session replay failed: {error}");
        std::process::exit(1);
    });
    let kinds: Vec<&str> = replay.events.iter().map(|event| event.kind).collect();
    println!("replayed={} kinds={kinds:?}", replay.events.len());
    // The script is fixed, so each run appends the same five facts: a
    // fresh `run` replays 5, a `resume` onto one prior run replays 10.
    // The binary fails rather than printing a wrong history as success.
    let script = [
        "message",
        "call-admitted",
        "message",
        "call-settled",
        "custom",
    ];
    let expected: Vec<&str> = if require_history {
        script.iter().chain(script.iter()).copied().collect()
    } else {
        script.to_vec()
    };
    if kinds != expected || replay.truncated {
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
    let runner = frontend::headless::HeadlessRunner::open(dir, session_id, "wisp-cli")
        .unwrap_or_else(|error| {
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
/// echo mode; multiple ready providers are ambiguous, and any named
/// failure alongside a ready provider is surfaced rather than hidden.
fn select_live_provider(
    mut ready: Vec<session::LiveProvider>,
    failures: &[String],
) -> Result<Option<session::LiveProvider>, String> {
    if ready.len() > 1 {
        ready.sort_by(|left, right| left.name.cmp(&right.name));
        let names = ready
            .iter()
            .map(|provider| provider.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "live provider selection is ambiguous: {names}; configure exactly one provider before starting"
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

/// Offers the project's remembered model first (single-key confirm),
/// validated against the cached catalog, fully offline. A remembered
/// id missing from a non-empty catalog falls back to the discovered
/// default with a notice; with no catalog the remembered id applies
/// unverified, also with a notice. A first run with no memory
/// bootstraps from today's default and says so. An already-current
/// memory stays silent — there is nothing to decide.
fn apply_startup_model(root: &Path, live: &mut session::LiveProvider) {
    let cached = session::read_catalog(&live.name);
    let remembered = session::recall_model(root)
        .filter(|(provider, _)| provider == &live.name)
        .map(|(_, model)| model);
    if remembered
        .as_deref()
        .is_some_and(|memory| memory == live.model)
    {
        return;
    }
    let Some(memory) = remembered else {
        // No memory yet: bootstrap from today's default, visibly —
        // a silent bootstrap would leave the operator believing no
        // default exists when one was just written.
        session::remember_model(root, &live.name, &live.model);
        if let Some(line) =
            session::startup_model_notice(None, &live.model, &session::StartupNote::Unverified)
        {
            println!("{line}");
        }
        return;
    };
    print!(
        "project model: {memory} (session default {}) — Enter to use, or type a cached id: ",
        live.model
    );
    use std::io::Write as _;
    if std::io::stdout().flush().is_err() {
        return;
    }
    let mut typed = String::new();
    if std::io::stdin().read_line(&mut typed).is_err() {
        return;
    }
    let Some((id, note)) = session::pick_startup_model(&cached, Some(&memory), typed.trim()) else {
        return;
    };
    if let Some(line) = session::startup_model_notice(Some(&memory), &id, &note) {
        println!("{line}");
    }
    live.model = id;
    session::remember_model(root, &live.name, &live.model);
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
        let adapter = match provider::OpenAiAdapter::with_shape(
            &provider::ProviderConfig::new(url, &creds.api_key, "chat"),
            provider::shape_for_provider(&name),
        ) {
            Ok(adapter) => adapter,
            Err(error) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
        };
        let Some(model) = session::read_catalog(&name).into_iter().next() else {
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
                adapter,
            });
            continue;
        };
        ready.push(session::LiveProvider {
            name,
            model,
            adapter,
        });
    }
    select_live_provider(ready, &failures)
}

/// Non-interactive single turn for CI: opens the session, applies
/// the sandbox level, runs one prompt headless, prints the reply.
/// Exit 0: turn completed. Exit 1: turn refused or failed (reason
/// on stderr). Exit 2: CLI usage (via `usage()`).
/// `wisp tui [session-root]`: the terminal surface.
///
/// Pixels only. The session, its journal and its provider live behind
/// `ChatSession`; this function owns a ratatui `Terminal` and the key
/// loop, and hands every frame to `tuilib::render`. The composer is
/// edited through the shared view model, so what is typed here and what
/// `/resume` rebuilds later are the same lines.
///
/// Terminal restoration is the guard's job, not this function's:
/// `guard_stdout` gives the alternate screen and cooked mode back on a
/// clean return, an early exit and an unwind alike.
/// Strict styles application over the built-in defaults: a clean file
/// merges and returns the roles to install; a file with any bad line
/// applies nothing (`None`) and reports exactly one line naming the
/// first problem and how many there were. `announce_ok` is the
/// reload path's "reloaded from …" line; startup passes false so a
/// clean file stays silent. The caller keeps its current roles when
/// this returns `None` — startup keeps defaults, reload keeps whatever
/// is on screen — so one malformed role can never half-repaint the
/// surface.
/// Count how many fields the overlay actually set. A file that
/// parses with zero errors but has no role entries (all comments,
/// all blank) is a valid empty file and should still announce that
/// the reload happened, so a typo in every role name cannot look
/// like a successful repaint.
fn overlay_override_count(overlay: &tuilib::styles::RolesOverlay) -> usize {
    let fields: [&Option<tuilib::styles::StyleSpec>; 14] = [
        &overlay.assistant,
        &overlay.user,
        &overlay.system,
        &overlay.error,
        &overlay.cancelled,
        &overlay.tool_running,
        &overlay.tool_done,
        &overlay.tool_failed,
        &overlay.approval_prompt,
        &overlay.status_strip,
        &overlay.palette_current,
        &overlay.palette_destructive,
        &overlay.palette_foreign,
        &overlay.banner,
    ];
    fields.iter().filter(|f| f.is_some()).count()
}

fn apply_styles_text(
    path: &std::path::Path,
    text: &str,
    announce_ok: bool,
) -> (Option<Roles>, Option<String>) {
    let (overlay, errors) = tuilib::styles::parse_overlay_with_errors(text);
    if errors.is_empty() {
        let overridden = overlay_override_count(&overlay);
        let roles = Roles::defaults().merged_with_overlay(overlay);
        let message = announce_ok.then(|| {
            if overridden == 0 {
                format!("styles: reloaded from {path:?} (file is empty, defaults kept)")
            } else {
                format!("styles: reloaded {overridden} role(s) from {path:?}")
            }
        });
        return (Some(roles), message);
    }
    let first = &errors[0];
    let message = if errors.len() == 1 {
        format!("styles: 1 problem in {path:?}, keeping current styles: {first}")
    } else {
        format!(
            "styles: {} problems in {path:?}, keeping current styles (first: {first})",
            errors.len()
        )
    };
    (None, Some(message))
}

fn run_tui(root: &Path) {
    use crossterm::event::{self, Event, KeyEventKind};
    use frontend::view::SessionView;
    use ratatui::backend::CrosstermBackend;
    use ratatui::layout::Rect;
    use ratatui::Terminal;

    if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
        // No TTY: refuse rather than write escape sequences into a pipe
        // or a CI log, and name the remaining alternative. The browser
        // workbench was retired (see docs/design/web-retirement.md), so
        // the only fallback left is `wisp exec`.
        eprintln!(
            "the terminal surface needs a terminal; use `wisp exec` for \
             one-shot turns in a pipe"
        );
        std::process::exit(1);
    }

    std::fs::create_dir_all(root).unwrap_or_else(|error| {
        eprintln!("cannot create session root {}: {error}", root.display());
        std::process::exit(1);
    });
    let mut live = discover_live(Some(root)).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    // Startup model selector: the project's remembered model is
    // offered first with single-key confirm, fully offline. Silent
    // unless there is an actual choice to confirm — first runs just
    // bootstrap the memory.
    if let Some(ref mut live) = live {
        apply_startup_model(root, live);
    }
    let mut chat = session::ChatSession::open(root, live).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });

    // Semantic role styles: loaded from `~/.config/wisp/styles.toml` if
    // present and well-formed, otherwise the built-in defaults. The
    // file applies atomically — any bad line discards the whole file
    // and exactly one line is posted — and a reload does the same
    // without leaving the session.
    let styles_path = config::credentials::default_path()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("styles.toml")));
    let themes_dir_path = themes::themes_dir();
    if let Some(dir) = themes_dir_path.as_ref() {
        if let Err(error) = themes::seed_themes_dir(dir) {
            chat.view.push_system(&format!(
                "styles: could not seed themes directory {dir:?}: {error}"
            ));
        }
    }
    let mut roles = tuilib::styles::Roles::defaults();
    if let Some(path) = styles_path.as_ref() {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                // Startup announces only failure: a clean file is the
                // expected case and needs no transcript noise.
                let (applied, message) = apply_styles_text(path, &text, false);
                if let Some(applied) = applied {
                    roles = applied;
                }
                if let Some(message) = message {
                    chat.view.push_system(&message);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // No file: defaults kept silently.
            }
            Err(error) => {
                chat.view.push_system(&format!(
                    "styles: cannot read {path:?}: {error} (keeping defaults)"
                ));
            }
        }
    }

    let mut guard = tuilib::term::guard_stdout().unwrap_or_else(|error| {
        eprintln!("wisp tui: {error}");
        std::process::exit(1);
    });
    let mut terminal =
        Terminal::new(CrosstermBackend::new(std::io::stdout())).unwrap_or_else(|error| {
            guard.restore();
            eprintln!("wisp tui: terminal unavailable: {error}");
            std::process::exit(1);
        });

    let redraw = |terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
                  view: &SessionView,
                  roles: &Roles| {
        let _ = terminal.draw(|frame| {
            tuilib::render::draw_in(frame, view, frame.area(), roles);
        });
    };
    // The first frame is not optional, and every later one waits for the
    // key that asked for it.
    let mut needs_redraw = true;

    loop {
        // The session queues driver-only commands like `styles reload`.
        // Polled before input so a reload's banner is visible without
        // waiting for the next key, and cleared before the loop body
        // redraws so a queued command does not fire twice on a slow
        // redraw path.
        if let Some(command) = chat.take_driver_command() {
            match command.as_str() {
                "styles show" => {
                    let current = styles_path
                        .as_ref()
                        .and_then(|p| std::fs::read_to_string(p).ok())
                        .map(|text| themes::detect_theme_name(&text))
                        .unwrap_or_else(|| "(default)".to_string());
                    chat.view
                        .push_system(&format!("styles: current theme is {current}"));
                    for line in roles.describe() {
                        chat.view.push_system(&format!("styles: {line}"));
                    }
                    needs_redraw = true;
                }
                "styles pick" => {
                    // Open the palette in "theme" mode: the entries
                    // are theme names, the dispatch is `/styles <name>`,
                    // and the currently-active theme carries a marker
                    // so the operator can see what they have.
                    let dir = match themes_dir_path.as_ref() {
                        Some(dir) => dir,
                        None => {
                            chat.view
                                .push_system("styles: no themes directory; cannot open picker");
                            needs_redraw = true;
                            continue;
                        }
                    };
                    let names = match themes::list_themes(dir) {
                        Ok(names) => names,
                        Err(error) => {
                            chat.view
                                .push_system(&format!("styles: cannot list {dir:?}: {error}"));
                            needs_redraw = true;
                            continue;
                        }
                    };
                    if names.is_empty() {
                        chat.view.push_system("styles: no themes to pick from");
                        needs_redraw = true;
                        continue;
                    }
                    let current = styles_path
                        .as_ref()
                        .and_then(|p| std::fs::read_to_string(p).ok())
                        .map(|text| themes::detect_theme_name(&text))
                        .unwrap_or_default();
                    let entries = themes::build_theme_palette(&names, &current);
                    chat.view.palette_mut().open_models(entries);
                    needs_redraw = true;
                }
                "styles list" => {
                    let dir = match themes_dir_path.as_ref() {
                        Some(dir) => dir,
                        None => {
                            chat.view
                                .push_system("styles: no themes directory location; cannot list");
                            needs_redraw = true;
                            continue;
                        }
                    };
                    match themes::list_themes(dir) {
                        Ok(names) if names.is_empty() => {
                            chat.view
                                .push_system("styles: no themes found (directory empty)");
                        }
                        Ok(names) => {
                            chat.view.push_system(&format!(
                                "styles: available themes: {}",
                                names.join(", ")
                            ));
                        }
                        Err(error) => {
                            chat.view
                                .push_system(&format!("styles: cannot list {dir:?}: {error}"));
                        }
                    }
                    needs_redraw = true;
                }
                cmd if cmd.starts_with("styles use ") => {
                    let name = &cmd["styles use ".len()..];
                    let dir = match themes_dir_path.as_ref() {
                        Some(dir) => dir,
                        None => {
                            chat.view
                                .push_system("styles: no themes directory; cannot switch");
                            needs_redraw = true;
                            continue;
                        }
                    };
                    let theme = match themes::theme_path(dir, name) {
                        Some(path) => path,
                        None => {
                            let available = themes::list_themes(dir).unwrap_or_default().join(", ");
                            chat.view.push_system(&format!(
                                "styles: no theme named {name:?}; available: {available}"
                            ));
                            needs_redraw = true;
                            continue;
                        }
                    };
                    let styles_path = match styles_path.as_ref() {
                        Some(path) => path,
                        None => {
                            chat.view
                                .push_system("styles: no styles file location; cannot switch");
                            needs_redraw = true;
                            continue;
                        }
                    };
                    match themes::write_active_theme(styles_path, &theme, name) {
                        Ok(text) => {
                            let (applied, message) = apply_styles_text(styles_path, &text, true);
                            if let Some(applied) = applied {
                                roles = applied;
                            }
                            if let Some(message) = message {
                                chat.view.push_system(&message);
                            }
                        }
                        Err(error) => {
                            chat.view.push_system(&format!(
                                "styles: cannot switch to {name:?}: {error}"
                            ));
                        }
                    }
                    needs_redraw = true;
                }
                "styles reload" => {
                    match styles_path.as_ref() {
                        None => {
                            chat.view
                                .push_system("styles: no styles file location; defaults kept");
                        }
                        Some(path) => match std::fs::read_to_string(path) {
                            Ok(text) => {
                                let (applied, message) = apply_styles_text(path, &text, true);
                                if let Some(applied) = applied {
                                    roles = applied;
                                }
                                if let Some(message) = message {
                                    chat.view.push_system(&message);
                                }
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                chat.view.push_system(&format!(
                                    "styles: no file at {path:?}; defaults kept"
                                ));
                            }
                            Err(error) => {
                                chat.view.push_system(&format!(
                                    "styles: cannot read {path:?}: {error} (keeping current styles)"
                                ));
                            }
                        },
                    }
                    needs_redraw = true;
                }
                "styles reset" => {
                    roles = Roles::defaults();
                    chat.view.push_system("styles: reset to defaults");
                    needs_redraw = true;
                }
                "reload" => {
                    // Two re-reads, one reporting line. Styles
                    // re-parse is the driver's because the live
                    // `Roles` lives here; project docs re-read
                    // is the session's because the doc cache
                    // lives there. Each side reports its part,
                    // and the composed line tells the operator
                    // what changed without a per-side noise
                    // line.
                    let (styles_line, styles_applied) = match styles_path.as_ref() {
                        None => (
                            Some("styles: no styles file location; defaults kept".to_string()),
                            None,
                        ),
                        Some(path) => match std::fs::read_to_string(path) {
                            Ok(text) => {
                                let (applied, message) = apply_styles_text(path, &text, true);
                                (message, applied)
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (
                                Some(format!("styles: no file at {path:?}; defaults kept")),
                                None,
                            ),
                            Err(error) => (
                                Some(format!(
                                    "styles: cannot read {path:?}: {error} \
                                     (keeping current styles)"
                                )),
                                None,
                            ),
                        },
                    };
                    if let Some(applied) = styles_applied {
                        roles = applied;
                    }
                    let docs_report = chat.reload_project_docs();
                    let mut parts: Vec<String> = Vec::new();
                    if let Some(line) = styles_line {
                        parts.push(line);
                    }
                    if !docs_report.changed.is_empty() || !docs_report.vanished.is_empty() {
                        let mut names = docs_report.changed;
                        names.extend(docs_report.vanished);
                        parts.push(format!("project docs: {}", names.join(", ")));
                    } else {
                        parts.push("project docs: no changes".to_string());
                    }
                    // The session re-projected its palette rows when
                    // `/reload` ran; the counts join this same line so
                    // one command still reports one line.
                    if let Some(commands) = chat.take_palette_refresh() {
                        parts.push(commands);
                    }
                    chat.view
                        .push_system(&format!("reload: {}", parts.join("; ")));
                    needs_redraw = true;
                }
                other => {
                    chat.view
                        .push_system(&format!("driver: unhandled command {other:?}"));
                    needs_redraw = true;
                }
            }
        }
        // Fan-out worker thread settlement: `/fanout` runs the
        // supervision layer on a worker thread so the main loop
        // stays responsive, and the report lands via this poll
        // rather than via the blocking call returning. The poll
        // returns `true` only when a settled fan-out's report was
        // posted; every other iteration it is a single
        // `is_finished()` atomic read, so the cost on the idle path
        // is one cache line per frame.
        if chat.poll_fanout() {
            needs_redraw = true;
        }
        // The transcript's height is what a page is, and the rows above
        // it are how far the transcript reaches back, so the view is told
        // both before any key is read. It is pure geometry, not a second
        // layout: the regions come from one call the draw below also uses,
        // and the row count comes from the same wrap engine the draw
        // uses. Without the second number `Home` has no position to go
        // to — a request no view can answer means `Down` from the top
        // moves nothing while claiming it did.
        if let Ok(size) = terminal.size() {
            tuilib::layout::fit_scroll(&mut chat.view, Rect::new(0, 0, size.width, size.height));
        }
        if std::mem::take(&mut needs_redraw) {
            redraw(&mut terminal, &chat.view, &roles);
        }
        let event = match event::read() {
            Ok(event) => event,
            Err(error) => {
                guard.restore();
                eprintln!("wisp tui: input failed: {error}");
                std::process::exit(1);
            }
        };
        let key = match event {
            Event::Key(key) => key,
            Event::Mouse(mouse) => {
                // A mouse event the surface does not name is dropped, and
                // dropping it changes nothing to draw — a click over the
                // transcript costs no redraw rather than one that
                // repaints an identical frame.
                let Some(input) = tui_mouse_input(mouse) else {
                    continue;
                };
                // Straight to the session, not through `tui_step`: that
                // function's one extra decision is whether `Esc` leaves
                // the surface, and a mouse event is never `Esc`. Routing
                // it through anyway would put a key path in front of a
                // gesture that has no key.
                let mut draw = |view: &SessionView| redraw(&mut terminal, view, &roles);
                needs_redraw = chat.handle_key(input, &mut draw).redraw;
                continue;
            }
            // A resize is not a key: the next loop draws at the new size.
            _ => {
                needs_redraw = true;
                continue;
            }
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let mut draw = |view: &SessionView| redraw(&mut terminal, view, &roles);
        let mut pump = CrosstermPump;
        let step = tui_step(&mut chat, key, &mut draw, &mut pump);
        if step.quit {
            break;
        }
        needs_redraw = step.redraw;
    }
    guard.restore();
}

/// One keystroke from the terminal into the session, redrawing through
/// `draw` as the view changes.
///
/// The driver translates and hands over; the one decision it keeps is
/// whether `Esc` means "leave this surface", because that is a fact
/// about the surface and not about the session, and only the driver
/// knows what is on screen. Everything else — approvals included — goes
/// through the session's key path. A driver that decided `y` and `n`
/// for itself, or skipped that path, would strand the operator on a
/// paused chain with the prompt still drawn and no way out, and nothing
/// else in the binary would notice.
/// The terminal input source for a streaming turn: non-blocking drain
/// of the driver's own event queue.
///
/// The driver owns the terminal handle, so the poll lives here, not in
/// the session. `None` covers an empty queue, a poll failure, and any
/// event the surface does not name (releases, function keys, mouse and
/// resize reports are consumed and ignored — a release is not a press,
/// and a scroll report is not a turn key). Press keys translate through
/// the same `tui_input_key` the outer loop uses, so the pump and the
/// loop never disagree about what a keystroke means.
struct CrosstermPump;

impl session::TurnPump for CrosstermPump {
    fn poll_turn_key(&mut self) -> Option<frontend::view::InputKey> {
        use crossterm::event::{self, Event, KeyEventKind};
        if !event::poll(std::time::Duration::ZERO).unwrap_or(false) {
            return None;
        }
        let Event::Key(key) = event::read().unwrap_or(Event::Resize(0, 0)) else {
            return None;
        };
        if key.kind != KeyEventKind::Press {
            return None;
        }
        tui_input_key(key)
    }
}

pub(crate) fn tui_step(
    chat: &mut session::ChatSession,
    key: crossterm::event::KeyEvent,
    draw: &mut dyn FnMut(&frontend::view::SessionView),
    pump: &mut dyn session::TurnPump,
) -> session::KeyResult {
    use frontend::view::InputKey;
    let Some(input) = tui_input_key(key) else {
        // A key the surface does not name is dropped, and dropping it
        // changes nothing to draw.
        return session::KeyResult::NOTHING;
    };
    // `Esc` no longer decides "leave" in the driver. The T04 contract
    // makes the session the single source of truth: `Esc` closes the
    // topmost modal (palette, help, diff, pending import, pending
    // tool approval), cancels an in-flight turn via the pump, and
    // otherwise is a no-op — never a quit. Idle exit uses an
    // explicit separate action (`/quit`, or the always-quit chord
    // `Ctrl-C` / `Ctrl-D` which the session routes above). The
    // driver just hands the key over.
    //
    // `Ctrl-C` and `Ctrl-D` still always quit, no matter what the
    // session is in the middle of: they are the operator's
    // emergency stop, and the surface must never trap them.
    if matches!(input, InputKey::ControlC | InputKey::ControlD) {
        return session::KeyResult::QUIT;
    }
    chat.handle_key_with_pump(input, draw, pump)
}

/// One crossterm mouse event as the view model's `InputKey`.
///
/// **Only the wheel maps.** A click, a drag, a release and a motion are
/// all `None` — the surface has nothing for them, and inventing a meaning
/// would be the same mistake as inventing one for an unnamed function
/// key. The wheel is the one mouse gesture a transcript genuinely wants,
/// and the three rows it moves are the view's decision, not the driver's:
/// this function says *which way*, and `SessionView` says *how far*.
///
/// The buttons a terminal reports when capture is on are not noise — a
/// `Down` is a real click — but they are a selection an operator did not
/// ask for, because capture is what took the terminal's own selection
/// away. Making a click mean something here would give back less than
/// capture took.
pub(crate) fn tui_mouse_input(
    mouse: crossterm::event::MouseEvent,
) -> Option<frontend::view::InputKey> {
    use crossterm::event::MouseEventKind;
    use frontend::view::InputKey;
    match mouse.kind {
        MouseEventKind::ScrollUp => Some(InputKey::WheelUp),
        MouseEventKind::ScrollDown => Some(InputKey::WheelDown),
        MouseEventKind::Down(_)
        | MouseEventKind::Up(_)
        | MouseEventKind::Drag(_)
        | MouseEventKind::Moved
        // Horizontal notches exist and mean nothing here. A transcript
        // has no horizontal extent to scroll, and mapping one to a
        // vertical move would turn a stray trackpad swipe into a jump
        // through history.
        | MouseEventKind::ScrollLeft
        | MouseEventKind::ScrollRight => None,
    }
}

/// One crossterm keystroke as the view model's `InputKey`.
///
/// `None` means "no key" — a function key, a release, or a modifier
/// combination the surface does not name — and the driver drops it
/// rather than inventing a meaning. Ctrl-C and Ctrl-D map to their own
/// keys, which the session answers with "quit", so either chord leaves
/// the surface from anywhere, modal or not: an operator reaching for the
/// EOF they have typed into a shell for twenty years must not have to
/// learn that this surface is the exception. Ctrl+L maps to the
/// model picker's chord (T06), which the session routes to the same
/// picker the bare `/model` opens.
pub(crate) fn tui_input_key(
    key: crossterm::event::KeyEvent,
) -> Option<frontend::view::InputKey> {
    use crossterm::event::{KeyCode, KeyModifiers};
    use frontend::view::InputKey;
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return match key.code {
            KeyCode::Char('c') => Some(InputKey::ControlC),
            KeyCode::Char('d') => Some(InputKey::ControlD),
            // Ctrl+L is the model picker's chord (T06): the same picker
            // the bare `/model` opens, reached from the keyboard. The
            // session owns the answer; the driver only refuses to let
            // the chord fall through as an ordinary `l` with the
            // CONTROL bit dropped, which is how a picker key would
            // otherwise become a letter in the draft.
            KeyCode::Char('l') => Some(InputKey::ControlL),
            // Ctrl+O is the help overlay's chord: the same overlay
            // `/help` opens, reached from the keyboard. The first
            // paint advertises it, so the driver must not let the
            // chord fall through as an ordinary `o` in the draft.
            KeyCode::Char('o') => Some(InputKey::ControlO),
            _ => None,
        };
    }
    // Shift+Enter is a composer newline, not a submit. The T05
    // contract says so: a multi-line draft is impossible to type if
    // the first Shift+Enter hands a half-written prompt to the
    // provider. The shift branch is checked *before* the plain
    // Enter branch, and a Ctrl+Shift+Enter would have already hit
    // the CONTROL branch above and returned None.
    if key.modifiers.contains(KeyModifiers::SHIFT) {
        if let KeyCode::Enter = key.code {
            return Some(InputKey::ShiftEnter);
        }
    }
    match key.code {
        KeyCode::Char(character) => Some(InputKey::Char(character)),
        KeyCode::Enter => Some(InputKey::Enter),
        KeyCode::Backspace => Some(InputKey::Backspace),
        KeyCode::Esc => Some(InputKey::Esc),
        KeyCode::Left => Some(InputKey::Left),
        KeyCode::Right => Some(InputKey::Right),
        KeyCode::Up => Some(InputKey::Up),
        KeyCode::Down => Some(InputKey::Down),
        KeyCode::PageUp => Some(InputKey::PageUp),
        KeyCode::PageDown => Some(InputKey::PageDown),
        KeyCode::Home => Some(InputKey::Home),
        KeyCode::End => Some(InputKey::End),
        _ => None,
    }
}

fn run_exec(root: &Path, level: session::SandboxLevel, prompt: &str) {
    std::fs::create_dir_all(root).unwrap_or_else(|error| {
        eprintln!("cannot create session root {}: {error}", root.display());
        std::process::exit(1);
    });
    let live = discover_live(None).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    let mut chat = session::ChatSession::open(root, live).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    chat.set_sandbox(level);
    chat.authorize_shell_for_exec();
    match chat.exec_turn(prompt) {
        Ok(reply) => println!("{reply}"),
        Err(reason) => {
            eprintln!("wisp exec: {reason}");
            std::process::exit(1);
        }
    }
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

/// `wisp login <provider> [base-url]`: reads the key from stdin (one
/// line — pipe or redirect, never argv, which leaks via `ps`) and
/// stores it mode-0600. Prints names only, never the key.
fn run_login(provider: &str, base_url: Option<&str>) {
    use std::io::{IsTerminal, Read};
    if std::io::stdin().is_terminal() {
        if provider::key_optional(provider) {
            eprintln!("{provider} needs no stored key: press Enter to connect directly, or paste a key to store it (Ctrl-D to abort):");
        } else {
            eprintln!("paste the {provider} API key, then Enter (Ctrl-D to abort):");
        }
    }
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .unwrap_or_else(|error| {
            eprintln!("cannot read key from stdin: {error}");
            std::process::exit(1);
        });
    let key = input.lines().next().unwrap_or_default().trim().to_string();
    drop(input);
    match login_key_action(provider, &key) {
        LoginKeyAction::ConnectKeyless => {
            println!("{provider} connects with no stored key");
            return;
        }
        LoginKeyAction::RefuseEmpty => {
            eprintln!("empty key: nothing stored");
            std::process::exit(1);
        }
        LoginKeyAction::StoreKey => {}
    }
    let path = config::credentials::default_path().unwrap_or_else(|error| {
        eprintln!("credentials path: {error}");
        std::process::exit(1);
    });
    config::credentials::store(&path, provider, &key, base_url.unwrap_or_default())
        .unwrap_or_else(|error| {
            eprintln!("login failed: {error}");
            std::process::exit(1);
        });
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

/// `wisp logout <provider>`: removes the file-backed entry. A key
/// injected via process env stays in effect until unset (said so).
fn run_logout(provider: &str) {
    let path = config::credentials::default_path().unwrap_or_else(|error| {
        eprintln!("credentials path: {error}");
        std::process::exit(1);
    });
    config::credentials::remove(&path, provider).unwrap_or_else(|error| {
        eprintln!("logout failed: {error}");
        std::process::exit(1);
    });
    println!("logged out {provider}");
}

/// `wisp login --oauth <provider> --device-url <url> --token-url
/// <url> --client-id <id> [--scope <scopes>]`: RFC 8628 device
/// flow (the Codex-style sign-in shape). Missing flags fall back
/// to `EVE_OAUTH_DEVICE_URL` / `EVE_OAUTH_TOKEN_URL` /
/// `EVE_OAUTH_CLIENT_ID` / `EVE_OAUTH_SCOPE`. Wisp ships no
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
        flag_or_env(device_url, "EVE_OAUTH_DEVICE_URL")
            .or_else(|| preset.map(|preset| preset.device_url.to_string())),
        flag_or_env(token_url, "EVE_OAUTH_TOKEN_URL")
            .or_else(|| preset.map(|preset| preset.token_url.to_string())),
        flag_or_env(client_id, "EVE_OAUTH_CLIENT_ID"),
    ) else {
        eprintln!(
            "oauth login needs --device-url, --token-url, and --client-id (or EVE_OAUTH_* env); preset providers like gemini still need --client-id"
        );
        std::process::exit(2);
    };
    let scope = flag_or_env(scope, "EVE_OAUTH_SCOPE").unwrap_or_default();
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
    match config::credentials::resolve(entries, name) {
        Err(config::credentials::CredentialsError::TokenExpired { .. }) => {
            let fresh =
                config::credentials::load_file(path).map_err(|error| error.to_string())?;
            let Some(grant) = config::credentials::oauth_grant(&fresh, name) else {
                return Err(format!(
                    "oauth token expired and no refresh grant stored — `wisp login --oauth {name} ...` again"
                ));
            };
            oauth::refresh_grant(&grant, path)?;
            let fresh =
                config::credentials::load_file(path).map_err(|error| error.to_string())?;
            config::credentials::resolve(&fresh, name).map_err(|error| error.to_string())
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
    let source = match (
        creds.auth == config::credentials::AuthSource::OAuth,
        creds.from_env,
    ) {
        (false, true) => "api key from env",
        (false, false) => "api key from file",
        (true, true) => "oauth token from env",
        (true, false) => "oauth token from file",
    };
    let mut config = provider::ProviderConfig::new(&url, &creds.api_key, "auth-check");
    config.connect_timeout = std::time::Duration::from_secs(5);
    config.idle_timeout = std::time::Duration::from_secs(10);
    let adapter =
        provider::OpenAiAdapter::with_shape(&config, provider::shape_for_provider(name))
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
    let provider::JVal::Obj(top) = &doc else {
        return rates;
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
            if rates.len() >= 1024 {
                break;
            }
            if id.is_empty() || id.len() > 256 {
                continue;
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
                id: id.clone(),
                prompt_per_million_micro: prompt,
                completion_per_million_micro: completion,
            });
        }
    }
    rates
}

/// Writes the pricing overlay beside the catalog cache
/// (`pricing-<provider>.json`, integers only). Overwrites on
/// every cost-bearing fetch, so a provider that stops
/// publishing costs keeps its last overlay until a fetch with
/// costs replaces it — rows are keyed by exact id and only
/// ever shadow the static table for those ids.
fn write_pricing_overlay(provider: &str, url: &str, rates: &[provider::OverlayRate]) {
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

/// Registry TTL: `EVE_CATALOG_TTL_SECS` overrides the 24h
/// default; unparsable means default, `0` means always fetch.
const DEFAULT_REGISTRY_TTL_SECS: u64 = 24 * 3600;

fn registry_ttl_secs() -> u64 {
    std::env::var("EVE_CATALOG_TTL_SECS")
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
                    if !rates.is_empty() {
                        write_pricing_overlay(provider, url, &rates);
                        eprintln!("{} price row(s) from registry", rates.len());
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
    pub cost_micro: u64,
    pub priced_turns: u64,
    pub unpriced: u64,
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
        cost_micro: 0,
        priced_turns: 0,
        unpriced: 0,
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
                ledger.turns += 1;
                ledger.prompt = ledger.prompt.saturating_add(billed.prompt_tokens);
                ledger.completion = ledger.completion.saturating_add(billed.completion_tokens);
                ledger.total = ledger.total.saturating_add(billed.total_tokens);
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
                let entry = ledger.by_model.entry(billed.model).or_insert((0, 0));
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

/// `wisp usage [session-root]`: aggregates the EVE-55 ledger.
fn run_usage(root: &Path) {
    let ledger = summarize_usage(root).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(1);
    });
    println!("billed turns: {}", ledger.turns);
    println!("prompt tokens: {}", ledger.prompt);
    println!("completion tokens: {}", ledger.completion);
    println!("total tokens: {}", ledger.total);
    println!(
        "estimated cost: ${:.6}",
        ledger.cost_micro as f64 / 1_000_000.0
    );
    if ledger.unpriced > 0 {
        println!("unpriced turns (no estimate row): {}", ledger.unpriced);
    }
    println!("provider latency ms: {}", ledger.latency_ms);
    for (model, (model_turns, model_tokens)) in &ledger.by_model {
        println!("model {model}: {model_turns} turn(s), {model_tokens} token(s)");
    }
    if ledger.skipped > 0 {
        println!("skipped corrupt usage records: {}", ledger.skipped);
    }
}

/// `wisp models <provider>`: fetches the live catalog, prints ids,
/// and caches them for the web and headless projections. The wire shape follows the provider
/// name; an empty stored URL falls back to the documented `https://`
/// default served by the vendored TLS stack.
/// `wisp models <provider> [--refresh]`: refreshes the model
/// catalog. Registry URLs serve from a fresh cache without
/// network (TTL, `EVE_CATALOG_TTL_SECS`); `--refresh` forces the
/// pull. Vendor endpoints always call live.
fn run_models(provider: &str, force_refresh: bool) {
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
    use super::LoginKeyAction;

    #[test]
    fn empty_paste_connects_keyless_and_refuses_keyed() {
        for provider in ["ollama", "lmstudio", "loopback"] {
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
}

#[cfg(test)]
mod registry_tests {
    use super::{
        dollars_per_million_to_micro, extract_overlay_rates, parse_registry_ids,
        registry_cache_fresh, registry_url, select_live_provider, session,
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
            adapter,
        }
    }

    #[test]
    fn multiple_ready_live_providers_fail_actionably() {
        let error = match select_live_provider(vec![fake_live("zeta"), fake_live("alpha")], &[]) {
            Ok(_) => panic!("ambiguous selection must not fall back to echo"),
            Err(error) => error,
        };
        assert!(error.contains("ambiguous"), "{error}");
        assert!(error.contains("alpha, zeta"), "{error}");
        assert!(error.contains("exactly one"), "{error}");
    }

    #[test]
    fn no_ready_live_provider_keeps_local_echo() {
        assert!(select_live_provider(Vec::new(), &[])
            .expect("empty discovery is intentional echo")
            .is_none());
    }

    #[test]
    fn one_ready_provider_with_named_failures_is_not_silent() {
        let error = match select_live_provider(
            vec![fake_live("ready")],
            &["stale: no cached model".to_string()],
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
mod styles_tests {
    use super::apply_styles_text;
    use std::path::Path;

    fn path() -> &'static Path {
        Path::new("/tmp/wisp-styles-test/styles.toml")
    }

    #[test]
    fn clean_file_applies_and_announces_on_reload() {
        let (applied, message) = apply_styles_text(path(), "user = { fg = \"red\" }\n", true);
        let applied = applied.expect("clean file applies");
        assert_eq!(
            applied.user.fg,
            Some(tuilib::styles::NamedColor::Red),
            "the override lands on the role"
        );
        assert_eq!(
            applied.assistant,
            tuilib::styles::Roles::defaults().assistant,
            "unmentioned roles stay default"
        );
        let message = message.expect("reload announces success");
        assert!(message.contains("reloaded"), "{message}");
    }

    #[test]
    fn clean_file_at_startup_applies_silently() {
        let (applied, message) = apply_styles_text(path(), "user = { fg = \"red\" }\n", false);
        assert!(applied.is_some(), "startup applies a clean file");
        assert!(message.is_none(), "startup stays silent on success");
    }

    #[test]
    fn one_bad_line_discards_the_whole_file_in_one_line() {
        let text =
            "user = { fg = \"red\" }\nerror = { fg = \"fuchsia\" }\nbogus = { bold = true }\n";
        let (applied, message) = apply_styles_text(path(), text, true);
        assert!(
            applied.is_none(),
            "a malformed file applies nothing, not the valid lines"
        );
        let message = message.expect("one line is posted");
        assert!(message.contains("2 problems"), "{message}");
        assert!(message.contains("fuchsia"), "first error named: {message}");
        assert!(
            message.contains("keeping current styles"),
            "the surface is untouched: {message}"
        );
        assert_eq!(
            message.lines().count(),
            1,
            "exactly one banner line, not one per offender"
        );
    }
}
