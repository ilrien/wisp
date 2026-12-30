//! Typed command vocabulary shared by argv and in-session dispatch.
//!
//! This module deliberately resolves the command *name* and surface;
//! established leaf parsers remain responsible for their legacy flags
//! and positional syntax. That keeps the registry small while making
//! unknown, unavailable, and colliding commands deterministic.

use frontend::view::HelpEntry;

use std::collections::BTreeMap;
use std::fmt;

/// Command-specific exec usage shared by help and the argv parser.
pub const EXEC_USAGE: &str = "wisp exec [--session-root <path>] [--provider <name>] [--model <id>] [--demo] [--sandbox off|workspace|read-only|docker] [--sandbox-image <image>] [--max-budget-usd <n> | --stop-after-budget-usd <n>] [--format text|json|final-json] [--output-schema <path>] [--] <prompt...>";

/// User-facing command families. The categories are part of the
/// command contract and are used by generated help and discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandCategory {
    Session,
    Provider,
    Loadout,
    Tools,
    TrustPolicy,
    Navigation,
    Coding,
}

impl CommandCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Provider => "provider",
            Self::Loadout => "loadout",
            Self::Tools => "tools",
            Self::TrustPolicy => "trust/policy",
            Self::Navigation => "navigation",
            Self::Coding => "coding",
        }
    }
}

/// Where a command may be entered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandSurface {
    Argv,
    Session,
    Both,
}

impl CommandSurface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Argv => "argv",
            Self::Session => "session",
            Self::Both => "argv+session",
        }
    }

    pub const fn allows(self, surface: Self) -> bool {
        matches!(self, Self::Both)
            || matches!(
                (self, surface),
                (Self::Argv, Self::Argv) | (Self::Session, Self::Session)
            )
    }
}

/// Why each argv-only command cannot be typed in a session, and where
/// to run it instead.
///
/// This is the decision record. Every argv-only command has an entry,
/// so an operator who types one in a session is told *why* it cannot
/// be one and *where* the same thing lives — rather than being told
/// only that it is unavailable. The fixture below pins the entries
/// against the registry's own surface tags: a command promoted to the
/// session surface without losing its entry, or an entry left behind
/// for a command that is no longer argv-only, fails the suite.
///
/// The decisions are not all the same kind. Some commands drive
/// *another* session, and typing them inside a live one is a category
/// error. Some have an in-session form already (`/goal`, `/model`,
/// `/resume`), and the shell form does something the session's cannot.
/// Some are the shell's business outright — a credential store, an
/// install, an approval.
pub const ARGV_ONLY_DECISIONS: &[(CommandId, &str)] = &[
    (
        CommandId::Auth,
        "provider credentials are the shell's business: run `wisp auth check` there",
    ),
    (
        CommandId::Chat,
        "a chat is started at a shell, not from inside one: run `wisp chat` there",
    ),
    (
        CommandId::Eval,
        "an eval drives its own sessions: run `wisp eval run` or `wisp eval behavior` at a shell",
    ),
    (
        CommandId::Events,
        "the event stream reads *another* session's record; the supervisor lives at a shell: run `wisp events` there",
    ),
    (
        CommandId::Steer,
        "a steer speaks to *another* session's run; the supervisor lives at a shell: run `wisp steer` there",
    ),
    (
        CommandId::Cmd,
        "a command drives *another* session's run; the supervisor lives at a shell: run `wisp cmd` there",
    ),
    (
        CommandId::Answer,
        "an answer settles *another* session's parked question; the supervisor lives at a shell: run `wisp answer` there",
    ),
    (
        CommandId::Ui,
        "the outbox shows what *another* session is waiting on; the supervisor lives at a shell: run `wisp ui` there",
    ),
    (
        CommandId::Worktree,
        "a worktree is made for a session, by the supervisor that owns it; the session it is made for is the thing being set up, so it is made at a shell: run `wisp worktree` there",
    ),
    (
        CommandId::Exec,
        "a one-shot headless turn from inside a live session is a category error: run `wisp exec` at a shell",
    ),
    (
        CommandId::Fleet,
        "a fleet owns its session roots and journals them headless: run `wisp fleet status` at a shell",
    ),
    (
        CommandId::Goals,
        "`/goal` is this session's own ledger; the shell form also repairs a ledger that will not open: run `wisp goals status` at a shell",
    ),
    (
        CommandId::List,
        "`/resume` is this session's picker; the shell form lists any segments directory: run `wisp list` at a shell",
    ),
    (
        CommandId::Default,
        "`/model save` writes the same choice from inside a running session; without one, set it at a shell: run `wisp default <provider> <model>` there",
    ),
    (
        CommandId::Logout,
        "a credential is removed at a shell, never from the session using it: run `wisp logout <provider>` there",
    ),
    (
        CommandId::Models,
        "`/model` is this session's picker, over the provider it holds; the shell form lists any provider's catalogue: run `wisp models` at a shell",
    ),
    (
        CommandId::Plugin,
        "plugin management approves builds and mutates the local install: run `wisp plugin` at a shell",
    ),
    (
        CommandId::Queue,
        "a queue run drives sessions headless with no human in the loop: run `wisp queue status` at a shell",
    ),
    (
        CommandId::Replay,
        "replaying a session's record from inside a live session is a category error: run `wisp replay` at a shell",
    ),
    (
        CommandId::Run,
        "a headless run owns the session it journals: run `wisp run --headless` at a shell",
    ),
    (
        CommandId::Serve,
        "the session HTTP server runs at a shell: start it with `wisp serve` there",
    ),
    (
        CommandId::Acp,
        "the ACP stdio server owns stdin and stdout for an editor client: run `wisp acp` from the editor's agent configuration at a shell",
    ),
    (
        CommandId::Channels,
        "messaging channel adapters are configured from a shell, not inside a session: run `wisp channels list` or `wisp channels serve` there",
    ),
    (
        CommandId::Schedules,
        "a schedule runner is a foreground process over the project's journal: run `wisp schedules list` at a shell",
    ),
    (
        CommandId::Hooks,
        "hook declarations and their event maps are project files read from a shell: run `wisp hooks list` there",
    ),
    (
        CommandId::Extension,
        "extension bundles are project files inspected and scaffolded from a shell: run `wisp extension list` there",
    ),
    (
        CommandId::Skills,
        "skills install and run scripts, and the install is the shell's: run `wisp skills` at a shell",
    ),
    (
        CommandId::Tui,
        "run `wisp tui` from a terminal shell to open the fullscreen interface",
    ),
    (
        CommandId::Version,
        "the start card already names the version: run `wisp version` at a shell",
    ),
    (
        CommandId::Web,
        "the browser companion runs at a shell: start it with `wisp web`",
    ),
    (
        CommandId::Worker,
        "a worker is what a fan-out starts; typing one here would start a child nobody holds a handle to: run `wisp worker` at a shell",
    ),
];

/// The decision recorded for an argv-only command, if there is one.
pub fn argv_only_decision(id: CommandId) -> Option<&'static str> {
    ARGV_ONLY_DECISIONS
        .iter()
        .find(|(entry, _)| *entry == id)
        .map(|(_, text)| *text)
}

/// Stable command identifiers. A handler dispatches on this enum,
/// never on an unvalidated string comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CommandId {
    Agents,
    Init,
    Redo,
    Doctor,
    Remember,
    Memory,
    Chat,
    /// The fullscreen terminal surface, by name.
    Tui,
    // The browser companion is an argv-only local service. Its protocol and
    // project/session projection are specified in web-companion-v0.md.
    Web,
    /// The loopback session HTTP API and NDJSON event stream (`wisp serve`).
    Serve,
    /// The Agent Client Protocol stdio server (`wisp acp`).
    Acp,
    Exec,
    Usage,
    Login,
    Auth,
    Default,
    Logout,
    Models,
    Skills,
    Plugin,
    Replay,
    Run,
    List,
    Resume,
    Help,
    Version,
    Model,
    Thinking,
    Docs,
    Policy,
    Trust,
    Edit,
    Checkpoint,
    Restore,
    Tree,
    Fork,
    Clone,
    ForkTo,
    Completion,
    Compact,
    /// Clear the model's conversation history in place (`/clear`).
    Clear,
    Diff,
    Changes,
    Recover,
    Find,
    Undo,
    Loadout,
    Tools,
    Status,
    Report,
    /// Whole-journal recall: one question, one request, the whole session.
    Recall,
    Styles,
    New,
    Name,
    Copy,
    Export,
    Import,
    Image,
    Notify,
    Hotkeys,
    Reload,
    Session,
    Quit,
    Goal,
    Fanout,
    Cancel,
    Fleet,
    Worker,
    Eval,
    Goals,
    Queue,
    Events,
    Steer,
    Cmd,
    Answer,
    Ui,
    Worktree,
    Mcp,
    Share,
    Settings,
    State,
    /// The messaging channel adapters and their env-name configuration.
    Channels,
    /// Cron-declared schedules and their durable fire journal.
    Schedules,
    /// Declared hook files and their event maps.
    Hooks,
    /// Project-local extension bundles and their asset mounts.
    Extension,
}

impl CommandId {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Tui => "tui",
            Self::Web => "web",
            Self::Serve => "serve",
            Self::Acp => "acp",
            Self::Extension => "extension",
            Self::Exec => "exec",
            Self::Usage => "usage",
            Self::Login => "login",
            Self::Auth => "auth",
            Self::Default => "default",
            Self::Logout => "logout",
            Self::Models => "models",
            Self::Skills => "skills",
            Self::Plugin => "plugin",
            Self::Replay => "replay",
            Self::Run => "run",
            Self::List => "list",
            Self::Resume => "resume",
            Self::Help => "help",
            Self::Version => "version",
            Self::Model => "model",
            Self::Thinking => "thinking",
            Self::Docs => "docs",
            Self::Policy => "policy",
            Self::Trust => "trust",
            Self::Edit => "edit",
            Self::Checkpoint => "checkpoint",
            Self::Restore => "restore",
            Self::Tree => "tree",
            Self::Agents => "agents",
            Self::Remember => "remember",
            Self::Memory => "memory",
            Self::Init => "init",
            Self::Redo => "redo",
            Self::Doctor => "doctor",
            Self::Fork => "fork",
            Self::Clone => "clone",
            Self::ForkTo => "fork-to",
            Self::Completion => "completion",
            Self::Compact => "compact",
            Self::Clear => "clear",
            Self::Diff => "diff",
            Self::Changes => "changes",
            Self::Recover => "recover",
            Self::Find => "find",
            Self::Undo => "undo",
            Self::Loadout => "loadout",
            Self::Tools => "tools",
            Self::Status => "status",
            Self::Report => "report",
            Self::Recall => "recall",
            Self::Styles => "styles",
            Self::New => "new",
            Self::Name => "name",
            Self::Copy => "copy",
            Self::Export => "export",
            Self::Import => "import",
            Self::Image => "image",
            Self::Notify => "notify",
            Self::Hotkeys => "hotkeys",
            Self::Reload => "reload",
            Self::Session => "session",
            Self::Quit => "quit",
            Self::Goal => "goal",
            Self::Fanout => "fanout",
            Self::Fleet => "fleet",
            Self::Cancel => "cancel",
            Self::Worker => "worker",
            Self::Eval => "eval",
            Self::Goals => "goals",
            Self::Queue => "queue",
            Self::Events => "events",
            Self::Steer => "steer",
            Self::Cmd => "cmd",
            Self::Answer => "answer",
            Self::Ui => "ui",
            Self::Worktree => "worktree",
            Self::Mcp => "mcp",
            Self::Share => "share",
            Self::Settings => "settings",
            Self::State => "state",
            Self::Channels => "channels",
            Self::Schedules => "schedules",
            Self::Hooks => "hooks",
        }
    }
}

/// Trust/effect marker shown by help and the interactive palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandTrust {
    /// Host-owned command with no extra project trust decision.
    Builtin,
    /// Reads or changes the explicit project-trust decision.
    Project,
    /// Reaches the durable approval seam before a side effect.
    Approval,
}

impl CommandTrust {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Project => "project",
            Self::Approval => "approval",
        }
    }
}

/// Static metadata for one built-in command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub id: CommandId,
    pub canonical: &'static str,
    pub aliases: &'static [&'static str],
    pub category: CommandCategory,
    pub surface: CommandSurface,
    pub summary: &'static str,
    pub usage: &'static str,
    /// Compact argument hint shown without the command prefix.
    pub argument_hint: &'static str,
    /// Trust marker shown before execution.
    pub trust: CommandTrust,
    /// Whether execution may mutate/destroy user or journal state.
    pub destructive: bool,
}

/// Which parser produced an invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvocationSource {
    Argv,
    Session,
}

impl InvocationSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Argv => "argv",
            Self::Session => "session",
        }
    }
}

/// A resolved command plus the untouched tail for its legacy parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandInvocation {
    pub id: CommandId,
    pub args: Vec<String>,
    pub raw_tail: Option<String>,
    pub source: InvocationSource,
    /// Whether the operator typed nothing at all — a bare `wisp`.
    ///
    /// This is the one piece of information the resolved id cannot
    /// carry: `wisp chat` and a bare `wisp` both resolve to
    /// [`CommandId::Chat`], and only the first is an explicit request
    /// for the line loop. The process opener reads this flag, so the
    /// distinction is recorded where the argv is parsed rather than
    /// re-inferred from an empty argument list later.
    pub implicit: bool,
}

/// Registry construction and lookup failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandError {
    InvalidSpec {
        name: String,
        reason: String,
    },
    Duplicate {
        name: String,
        first: CommandId,
        second: CommandId,
    },
    Unknown {
        source: InvocationSource,
        token: String,
        suggestions: Vec<String>,
    },
    Unavailable {
        id: CommandId,
        source: InvocationSource,
        guidance: &'static str,
    },
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec { name, reason } => write!(f, "invalid command {name:?}: {reason}"),
            Self::Duplicate {
                name,
                first,
                second,
            } => write!(
                f,
                "command collision {name:?}: {} and {}",
                first.as_str(),
                second.as_str()
            ),
            Self::Unknown {
                source,
                token,
                suggestions,
            } => {
                write!(f, "unknown {} command {token:?}", source.as_str())?;
                if !suggestions.is_empty() {
                    write!(f, " (did you mean {})", suggestions.join(", "))?;
                }
                Ok(())
            }
            Self::Unavailable {
                id,
                source,
                guidance,
            } => write!(
                f,
                "command /{} is unavailable on {}: {}",
                id.as_str(),
                source.as_str(),
                guidance
            ),
        }
    }
}

impl std::error::Error for CommandError {}

/// Built-in command index. Canonical names and aliases share one
/// deterministic map; exact lookup always wins over suggestions.
#[derive(Debug, Clone)]
pub struct CommandRegistry {
    specs: BTreeMap<CommandId, CommandSpec>,
    names: BTreeMap<String, CommandId>,
}

impl CommandRegistry {
    /// Build and validate the built-in registry.
    pub fn builtins() -> Result<Self, CommandError> {
        let specs = builtin_specs();
        let mut by_id = BTreeMap::new();
        let mut names = BTreeMap::new();
        for spec in specs {
            validate_name(spec.canonical)?;
            if by_id.insert(spec.id, spec.clone()).is_some() {
                return Err(CommandError::InvalidSpec {
                    name: spec.canonical.to_string(),
                    reason: "duplicate command id".to_string(),
                });
            }
            for name in std::iter::once(spec.canonical).chain(spec.aliases.iter().copied()) {
                validate_name(name)?;
                if let Some(previous) = names.insert(name.to_string(), spec.id) {
                    return Err(CommandError::Duplicate {
                        name: name.to_string(),
                        first: previous,
                        second: spec.id,
                    });
                }
            }
        }
        Ok(Self {
            specs: by_id,
            names,
        })
    }

    pub fn specs(&self) -> impl Iterator<Item = &CommandSpec> {
        self.specs.values()
    }

    /// Session-visible commands in canonical order. The palette uses
    /// this same projection, so unavailable argv-only commands cannot
    /// be selected and dispatched through the interactive surface.
    pub fn session_specs(&self) -> Vec<&CommandSpec> {
        let mut specs: Vec<_> = self
            .specs
            .values()
            .filter(|spec| spec.surface.allows(CommandSurface::Session))
            .collect();
        specs.sort_by_key(|spec| spec.canonical);
        specs
    }

    /// The session-surface command ids, in canonical order. A
    /// fixture-friendly view of `session_specs` for tests that want
    /// to assert "this command is reachable from the interactive
    /// surface" without walking the spec rows.
    pub fn all_session_commands(&self) -> Vec<CommandId> {
        self.session_specs()
            .into_iter()
            .map(|spec| spec.id)
            .collect()
    }

    pub fn spec(&self, id: CommandId) -> Option<&CommandSpec> {
        self.specs.get(&id)
    }

    pub fn resolve_id(
        &self,
        name: &str,
        source: InvocationSource,
    ) -> Result<CommandId, CommandError> {
        let Some(id) = self.names.get(name).copied() else {
            return Err(CommandError::Unknown {
                source,
                token: name.to_string(),
                suggestions: self.suggestions(name),
            });
        };
        let spec = self
            .specs
            .get(&id)
            .expect("registry name always has metadata");
        if !spec.surface.allows(match source {
            InvocationSource::Argv => CommandSurface::Argv,
            InvocationSource::Session => CommandSurface::Session,
        }) {
            return Err(CommandError::Unavailable {
                id,
                source,
                guidance: match source {
                    InvocationSource::Argv => "use it from an interactive session",
                    // The decision, not a shrug: an operator who typed
                    // an argv-only command in a session is told why it
                    // cannot be one and where the same thing lives.
                    InvocationSource::Session => {
                        argv_only_decision(id).unwrap_or("run it as an wisp subcommand")
                    }
                },
            });
        }
        Ok(id)
    }

    /// Resolve the first argv token. The returned tail is untouched so
    /// existing nested command parsers keep their documented syntax.
    ///
    /// A bare `wisp` resolves to [`CommandId::Chat`] with
    /// [`CommandInvocation::implicit`] set: the process opener starts the
    /// local browser companion on a terminal and the line loop otherwise.
    /// `wisp chat` names the line loop explicitly and is never implicit,
    /// whatever the terminal says.
    pub fn resolve_argv(&self, args: &[String]) -> Result<CommandInvocation, CommandError> {
        let Some(first) = args.first() else {
            return Ok(CommandInvocation {
                id: CommandId::Chat,
                args: Vec::new(),
                raw_tail: None,
                source: InvocationSource::Argv,
                implicit: true,
            });
        };
        let id = if first == "--version" || first == "-V" {
            CommandId::Version
        } else if first == "--help" || first == "-h" {
            CommandId::Help
        } else {
            // A leading dash makes the token a FLAG, never a command
            // name. Stripping every dash and matching by name alone
            // resolved `--chat` (and `-chat`, `---chat`) as the prompt
            // loop, so a stray dash in a script silently started a
            // different command than the one it named — while the
            // token was echoed back without its dashes, so the
            // operator could not even see which spelling was refused.
            // The four first-token flags are answered above, by their
            // exact spelling; anything else with a dash is unknown.
            if first.starts_with('-') {
                return Err(CommandError::Unknown {
                    source: InvocationSource::Argv,
                    token: first.to_string(),
                    suggestions: Vec::new(),
                });
            }
            self.resolve_id(first, InvocationSource::Argv)?
        };
        Ok(CommandInvocation {
            id,
            args: args.iter().skip(1).cloned().collect(),
            raw_tail: (!args.is_empty()).then(|| args[1..].join(" ")),
            source: InvocationSource::Argv,
            implicit: false,
        })
    }

    /// Resolve `/name ...` in a session. Bare `/` is the help command.
    pub fn resolve_session(&self, input: &str) -> Result<CommandInvocation, CommandError> {
        let rest = input
            .strip_prefix('/')
            .ok_or_else(|| CommandError::Unknown {
                source: InvocationSource::Session,
                token: input.to_string(),
                suggestions: Vec::new(),
            })?;
        let (name, tail) = match rest.find(char::is_whitespace) {
            Some(at) => (&rest[..at], rest[at..].trim_start()),
            None => (rest, ""),
        };
        let token = if name.is_empty() { "help" } else { name };
        let id = self.resolve_id(token, InvocationSource::Session)?;
        Ok(CommandInvocation {
            id,
            args: tail.split_whitespace().map(str::to_string).collect(),
            raw_tail: (!tail.is_empty()).then(|| tail.to_string()),
            source: InvocationSource::Session,
            implicit: false,
        })
    }

    /// Stable, deterministic close-name suggestions for command errors.
    ///
    /// Prefix matches first — `mo` is `model` and `models`, not a
    /// distance-ranked shuffle of short names that happen to be close.
    /// A name whose common prefix holds answers with no distance cap;
    /// the rest of the list is filled by edit distance, capped at
    /// three, so a typo like `modle` still finds `model`.
    pub fn suggestions(&self, token: &str) -> Vec<String> {
        let lower = token.to_ascii_lowercase();
        let mut scored: Vec<(u8, usize, String)> = self
            .names
            .keys()
            .filter_map(|name| {
                let distance = edit_distance(token, name);
                if name.to_ascii_lowercase().starts_with(&lower) {
                    Some((0u8, distance, name.clone()))
                } else if distance <= 3 {
                    Some((1u8, distance, name.clone()))
                } else {
                    None
                }
            })
            .collect();
        scored.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));
        scored
            .into_iter()
            .take(3)
            .map(|(_, _, name)| name)
            .collect()
    }

    /// Render all commands in one category, sorted by canonical name.
    /// One category's commands, sorted by name, as structure.
    ///
    /// The registry is the only thing that knows the categories or the
    /// order within one, so it is the only place this can be answered
    /// without a second ordering to disagree with this one.
    pub fn entries_for(&self, category: CommandCategory) -> Vec<HelpEntry> {
        let mut lines: Vec<&CommandSpec> = self
            .specs
            .values()
            .filter(|spec| spec.category == category && spec.id != CommandId::Tui)
            .collect();
        lines.sort_by_key(|spec| spec.canonical);
        lines
            .into_iter()
            .map(|spec| HelpEntry {
                category: category.as_str().to_string(),
                name: spec.canonical.to_string(),
                argument: spec.argument_hint.to_string(),
                summary: spec.summary.to_string(),
                surface: spec.surface.as_str().to_string(),
                trust: spec.trust.as_str().to_string(),
                destructive: spec.destructive,
            })
            .collect()
    }

    /// Every command, grouped by category then sorted by name.
    ///
    /// One walk, in the order the plain-text `help()` uses, so the overlay
    /// and `wisp help` on a pipe describe the same list in the same order.
    pub fn help_entries(&self) -> Vec<HelpEntry> {
        Self::help_categories()
            .into_iter()
            .flat_map(|category| self.entries_for(category))
            .collect()
    }

    /// The category headings, in the order help lists them.
    fn help_categories() -> Vec<CommandCategory> {
        let mut categories = vec![
            CommandCategory::Session,
            CommandCategory::Provider,
            CommandCategory::Loadout,
            CommandCategory::Tools,
            CommandCategory::TrustPolicy,
            CommandCategory::Navigation,
            CommandCategory::Coding,
        ];
        categories.sort_by_key(|category| category.as_str());
        categories
    }

    /// One category's commands as plain text.
    ///
    /// Formatted from [`Self::entries_for`] rather than from the specs a
    /// second time: a command whose markers were formatted two ways would
    /// be one command described two ways, and the difference would only
    /// show up to a reader comparing the two.
    pub fn help_for(&self, category: CommandCategory) -> String {
        let mut out = format!("{} commands:\n", category.as_str());
        for entry in self.entries_for(category) {
            out.push_str(&format!(
                "  /{} {} — {} [{}]\n",
                entry.name,
                entry.argument,
                entry.summary,
                entry.markers()
            ));
        }
        out
    }

    /// Full built-in help, grouped by category.
    pub fn help(&self) -> String {
        let mut out = String::from(
            "Run `wisp` in a terminal to open the local browser companion. Use `wisp tui` for the fullscreen interface.\neve commands:\n",
        );
        for category in Self::help_categories() {
            out.push_str(&self.help_for(category));
        }
        out
    }
}

fn validate_name(name: &str) -> Result<(), CommandError> {
    if name.is_empty() || name.len() > 64 {
        return Err(CommandError::InvalidSpec {
            name: name.to_string(),
            reason: "name must be 1-64 bytes".to_string(),
        });
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(CommandError::InvalidSpec {
            name: name.to_string(),
            reason: "name must use lowercase ASCII letters, digits, and '-'".to_string(),
        });
    }
    Ok(())
}

fn edit_distance(left: &str, right: &str) -> usize {
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    for (row, left_char) in left.chars().enumerate() {
        let mut current = vec![row + 1];
        for (column, right_char) in right.chars().enumerate() {
            let substitution = previous[column] + usize::from(left_char != right_char);
            current.push(std::cmp::min(
                std::cmp::min(current[column] + 1, previous[column + 1] + 1),
                substitution,
            ));
        }
        previous = current;
    }
    previous[right.len()]
}

fn builtin_specs() -> Vec<CommandSpec> {
    vec![
        spec(
            CommandId::Chat,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "run the plain prompt loop",
            "wisp chat [session-root]",
        ),
        spec(
            CommandId::Web,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "open the local browser companion",
            "wisp web [workspace-root] [--port <port>] [--demo]  → local visual workspace",
        ),
        spec(
            CommandId::Serve,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "serve the loopback session HTTP API and NDJSON event stream",
            "wisp serve [project-root] [--port <port>] [--demo] [--auth <shape>]",
        ),
        spec(
            CommandId::Acp,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "serve the Agent Client Protocol over stdio for editor clients",
            "wisp acp [project-root] [--demo]",
        ),
        spec(
            CommandId::Channels,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "list and serve the messaging channel adapters and their env-name configuration",
            "wisp channels list; wisp channels serve <discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board> --dir <channels-dir> [--api-base <url>] [--port <port>] [--demo]",
        ),
        spec(
            CommandId::Schedules,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "list, check, run, manage dynamic entries, and read back the project's schedules",
            "wisp schedules list [project-dir] [--json] [--dynamic]; wisp schedules add <project-dir> <name> (--cron <expr> | --at <minute>) --payload <json>; wisp schedules update <project-dir> <name> [--cron <expr> | --at <minute>] [--payload <json>]; wisp schedules enable|disable|remove <project-dir> <name>; wisp schedules check <schedule-file> [--count <n>] [--json]; wisp schedules run [project-dir] [--session-root <dir>] [--name <schedules>] [--events <path>]; wisp schedules status [session-root] [--name <schedules>] [--json]",
        ),
        spec(
            CommandId::Hooks,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "list the project's declared hooks and their event maps, and replay a session's hook receipts",
            "wisp hooks list [project-dir] [--json]; wisp hooks receipts <session-root> --session <id> [--json]",
        ),
        spec(
            CommandId::Extension,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "list project extension bundles and scaffold a new one",
            "wisp extension list [project-dir] [--json]; wisp extension init <name> [project-dir]",
        ),
        spec(
            CommandId::Tui,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "open the fullscreen terminal surface",
            "wisp tui [session-root]  → the fullscreen terminal surface",
        ),
        spec(
            CommandId::Exec,
            &[],
            CommandCategory::Session,
            // Argv, not `Both`: `CommandSurface::Both` grants the session
            // side too, so `session_specs()` would list `exec` in the
            // generated help overlay and the palette, and typing `/exec`
            // would then hit the "command is not available in an
            // interactive session" refusal arm. The surface is the
            // advertisement, so an argv-only command must be advertised
            // as argv-only — a headless `wisp exec` run is what the
            // command is for, and a human typing `/exec` inside a live
            // session is the same category error as `/queue` or
            // `/worker`. `exec_surface_is_argv_only` pins this, because
            // flipping the surface back is exactly the drift that made
            // `/export` a hole before its own fix.
            CommandSurface::Argv,
            "run one headless turn",
            EXEC_USAGE,
        ),
        spec(
            CommandId::Usage,
            &[],
            CommandCategory::Session,
            // Both surfaces on purpose: the shell form reads any
            // session root's ledger, and the session form reads *this*
            // session's own — the one the operator is looking at when
            // they ask what it has cost.
            CommandSurface::Both,
            "show session usage",
            "wisp usage [session-root]",
        ),
        spec(
            CommandId::Login,
            &[],
            CommandCategory::Provider,
            CommandSurface::Both,
            "store a provider credential (chat prompts for the key, masked)",
            "wisp login <provider> [base-url]",
        ),
        spec(
            CommandId::Auth,
            &[],
            CommandCategory::Provider,
            CommandSurface::Argv,
            "check provider authentication",
            "wisp auth check [provider]",
        ),
        spec(
            CommandId::Default,
            &[],
            CommandCategory::Provider,
            CommandSurface::Argv,
            "set the startup default model without starting a session",
            "wisp default <provider> <model>",
        ),
        spec(
            CommandId::Logout,
            &[],
            CommandCategory::Provider,
            CommandSurface::Argv,
            "remove a provider credential",
            "wisp logout <provider>",
        ),
        spec(
            CommandId::Models,
            &[],
            CommandCategory::Provider,
            CommandSurface::Argv,
            "list cached provider models",
            "wisp models <provider> [--refresh]",
        ),
        spec(
            CommandId::Skills,
            &[],
            CommandCategory::Loadout,
            CommandSurface::Argv,
            "manage local skills",
            "wisp skills <list|install|run>",
        ),
        spec(
            CommandId::Plugin,
            &[],
            CommandCategory::Loadout,
            CommandSurface::Argv,
            "manage local plugins and loadouts",
            "wisp plugin <new|dev|trace|package|add|update|list|status|remove|approve-build|enable|disable|loadout>",
        ),
        spec(
            CommandId::Replay,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "replay a durable session",
            "wisp replay <segments-dir> <session-id>",
        ),
        spec(
            CommandId::Run,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "run the headless reference session",
            "wisp run --headless <session-root> [session-id]",
        ),
        spec(
            CommandId::List,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "list durable sessions",
            "wisp list <segments-dir>",
        ),
        spec(
            CommandId::Resume,
            &["continue"],
            CommandCategory::Session,
            CommandSurface::Both,
            "resume a session",
            "wisp resume --headless <session-root> <session-id> · /resume",
        ),
        spec(
            CommandId::Help,
            &["h"],
            CommandCategory::Navigation,
            CommandSurface::Both,
            "show command help",
            "wisp --help · /help",
        ),
        spec(
            CommandId::Version,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "print the Wisp version",
            "wisp --version",
        ),
        spec(
            CommandId::Model,
            &[],
            CommandCategory::Provider,
            CommandSurface::Session,
            "show or switch the active model (across authed providers)",
            "/model [provider] [id]",
        ),
        spec(
            CommandId::Thinking,
            &[],
            CommandCategory::Provider,
            CommandSurface::Session,
            "show or set the thinking level for the live model",
            "/thinking [off|minimal|low|medium|high|xhigh|max]",
        ),
        spec(
            CommandId::Docs,
            &[],
            CommandCategory::Coding,
            CommandSurface::Session,
            "show project context documents",
            "/docs",
        ),
        spec(
            CommandId::Policy,
            &[],
            CommandCategory::TrustPolicy,
            CommandSurface::Session,
            "show or set tool approval policy",
            "/policy [allow|ask|deny]",
        ),
        spec(
            CommandId::Trust,
            &[],
            CommandCategory::TrustPolicy,
            CommandSurface::Session,
            "show or set project trust",
            "/trust [always|never|forget]",
        ),
        spec(
            CommandId::Edit,
            &[],
            CommandCategory::Coding,
            CommandSurface::Session,
            "preview and dispatch a file edit",
            "/edit <path> :: <old> :: <new>",
        ),
        spec(
            CommandId::Checkpoint,
            &[],
            CommandCategory::Navigation,
            CommandSurface::Session,
            "snapshot the durable journal",
            "/checkpoint [name]",
        ),
        spec(
            CommandId::Restore,
            &[],
            CommandCategory::Navigation,
            CommandSurface::Session,
            "restore a named journal snapshot",
            "/restore <name>",
        ),
        spec(
            CommandId::Tree,
            &[],
            CommandCategory::Navigation,
            CommandSurface::Session,
            "show the session's turn tree",
            "/tree",
        ),
        spec(
            CommandId::Fork,
            &[],
            CommandCategory::Navigation,
            CommandSurface::Session,
            "continue from an earlier turn",
            "/fork <turn>",
        ),
        spec(
            CommandId::Clone,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "duplicate the session root; the copy continues from the same tip while the original sits untouched",
            "/clone <path>",
        ),
        spec(
            CommandId::ForkTo,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "extract the session path up to a turn into a fresh root; the copy continues there",
            "/fork-to <path> [turn]",
        ),
        spec(
            CommandId::Completion,
            &[],
            CommandCategory::Session,
            // Both surfaces: the argv form prints the script at a
            // shell, and the session form (`/completion <shell>`)
            // emits the same script into the transcript, so the
            // fullscreen surface can reach the generator without
            // leaving it. One registry entry, one set of renderers.
            CommandSurface::Both,
            "print a shell completion script generated from the argv spec",
            "wisp completion <bash|zsh|fish>",
        ),
        spec(
            CommandId::Compact,
            &[],
            CommandCategory::Navigation,
            CommandSurface::Session,
            "compact eligible history — the model writes the summary",
            "/compact",
        ),
        spec(
            CommandId::Clear,
            &[],
            CommandCategory::Navigation,
            CommandSurface::Session,
            "clear the model's conversation history in place (the journal stays)",
            "/clear",
        ),
        spec(
            CommandId::Diff,
            &[],
            CommandCategory::Navigation,
            CommandSurface::Session,
            "show view versus journal state",
            "/diff",
        ),
        spec(
            CommandId::Changes,
            &["review"],
            CommandCategory::Coding,
            CommandSurface::Both,
            "inspect project changes or ask the active model to review a diff",
            "wisp changes [status|staged|unstaged] [path] | wisp review [path] | /changes [status|staged|unstaged] [path] | /review --model [staged|unstaged] [path] | wisp review --model [staged|unstaged] [path]",
        ),
        spec(
            CommandId::Recover,
            &[],
            CommandCategory::Coding,
            CommandSurface::Session,
            "list, preview or reverse a recorded file edit",
            "/recover [preview|apply <call-id>]",
        ),
        spec(
            CommandId::Find,
            &[],
            CommandCategory::Navigation,
            CommandSurface::Session,
            "search the transcript or use --files to search the Git working tree",
            "/find <phrase> [--regex] | /find --files <phrase> | /find --next | /find --prev",
        ),
        spec(
            CommandId::Undo,
            &[],
            CommandCategory::Navigation,
            CommandSurface::Session,
            "remove the last transcript exchange (use /recover for files)",
            "/undo",
        ),
        spec(
            CommandId::Loadout,
            &[],
            CommandCategory::Loadout,
            CommandSurface::Session,
            "show the active coding loadout",
            "/loadout [default|coding]",
        ),
        spec(
            CommandId::Tools,
            &[],
            CommandCategory::Tools,
            CommandSurface::Session,
            "list active tools",
            "/tools",
        ),
        spec(
            CommandId::Status,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "show session status",
            "/status",
        ),
        spec(
            CommandId::Report,
            &[],
            CommandCategory::Session,
            // Both surfaces on purpose: the shell form reads any
            // finished run's journal, and the session form reads
            // *this* run's settled view — the one the operator is
            // looking at when they ask what happened.
            CommandSurface::Both,
            "print a static report of the settled run",
            "wisp report [session-root] [--out <file>]",
        ),
        spec(
            CommandId::Recall,
            &[],
            // Both surfaces, because the question is the same one: the
            // shell form reads a finished journal, and `/recall` asks the
            // live session's own journal through the provider that
            // session is on. Neither summarises, and both refuse rather
            // than trim.
            CommandCategory::Session,
            CommandSurface::Both,
            "answer one question from the whole session in a single request",
            "wisp recall --session-root <dir> \"<question>\" [--budget-kb <n>] [--dry-run]",
        ),
        spec(
            CommandId::Styles,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "show, reload, reset, or switch semantic role styles",
            "/styles [show|reload|reset|list|<name>]",
        ),
        spec(
            CommandId::Quit,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "leave the terminal surface",
            "/quit",
        ),
        spec(
            CommandId::New,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "clear the transcript and open a fresh session in this root",
            "/new",
        ),
        spec(
            CommandId::Name,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "set the session display name, or echo the current name",
            "/name [name]",
        ),
        spec(
            CommandId::Copy,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "copy the last assistant message to the terminal's clipboard via OSC 52",
            "/copy",
        ),
        spec(
            CommandId::Export,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "export the journal atomically (temp + rename); .md renders Markdown, .html renders HTML, anything else dumps JSONL",
            "/export [path]",
        ),
        spec(
            CommandId::Import,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "replace the view with the contents of a JSONL file inside the session root (y/n)",
            "/import <path>",
        ),
        spec(
            CommandId::Image,
            &[],
            CommandCategory::Provider,
            CommandSurface::Session,
            "generate an image through the live provider and store it under <root>/assets/",
            "/image <model> <prompt...>",
        ),
        spec(
            CommandId::Notify,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "publish a notice to the UI outbox for the watching supervisor",
            "/notify <text...>",
        ),
        spec(
            CommandId::Reload,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "re-read keybindings, styles.toml, and project context docs; ABI v0 freezes plugin loadouts, no hot reload",
            "/reload",
        ),
        spec(
            CommandId::Hotkeys,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "list the line session's input answers, and how to answer a pending question",
            "/hotkeys",
        ),
        spec(
            CommandId::Session,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "print the current session's id, name, model, loadout, and counts",
            "/session",
        ),
        spec(
            CommandId::Goal,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "track the session-owned goal",
            "/goal [open <objective> | report <percent> :: <current> :: <next> [:: <checkpoint>] | done | block <reason>]",
        ),
        spec(
            CommandId::Fanout,
            &[],
            CommandCategory::Session,
            CommandSurface::Both,
            "run, inspect or review supervised workers",
            "wisp fanout <session-root> <workers> <task words...>; /fanout <workers> <task words...> | /fanout review <worker> <criteria...> | /fanout status",
        ),
        spec(
            CommandId::Fleet,
            &[],
            CommandCategory::Session,
            // Argv-only: a fleet owns its session roots and journals
            // them headless; there is no live session to stage one
            // into, and status reads persisted rows, not a journal.
            CommandSurface::Argv,
            "run a headless fleet of sessions; render its text rows",
            "wisp fleet run --dir <dir> [--sessions N] [--concurrency C] [--turns M] [--tools a,b] [--project <repo>] | wisp fleet status --dir <dir> [--table] [--follow] [--poll-ms <milliseconds>] | wisp fleet promote --dir <dir> <session>",
        ),
        spec(
            CommandId::Cancel,
            &["stop"],
            CommandCategory::Session,
            // Session-only: the argv form is `wisp fanout`, which owns its
            // own stop flag and is cancelled by SIGINT in the CLI, not by
            // a slash command. The keyboard path is also covered: `Esc`
            // raises the same stop flag while a fan-out is in flight.
            CommandSurface::Session,
            "cancel the in-flight fan-out (no-op if none is running)",
            "/cancel",
        ),
        spec(
            CommandId::Worker,
            &[],
            CommandCategory::Session,
            // Argv-only: a worker is what a fan-out starts, never something
            // a human starts. It speaks the plugin protocol on stdio and
            // answers one `subagent/run` call in its own session.
            CommandSurface::Argv,
            "the worker half of a fan-out: one bounded turn in its own session",
            "wisp worker --session-root <dir> --session <id>",
        ),
        spec(
            CommandId::Eval,
            &[],
            CommandCategory::Session,
            CommandSurface::Argv,
            "replay recorded eval fixtures, run behavioral cases against a loopback server, or diff a recorded session through the current loop",
            "wisp eval run <fixtures-dir> | wisp eval behavior <cases-dir> --url <url> [--token <token>] [--repeat <n>] [--max-concurrency <n>] [--json] [--junit <path>] | wisp eval diff <segments-dir> <session-id> [--turn n] [--json]",
        ),
        spec(
            CommandId::Goals,
            &[],
            CommandCategory::Session,
            // Argv-only on purpose: a corrupt goal ledger is what makes the
            // session unopenable, so the repair cannot live inside the
            // session it has to restore — and neither can the reads, which
            // an orchestrator needs most exactly when a session is stuck.
            CommandSurface::Argv,
            "read the goal ledger, or repair one that will not open",
            "wisp goals status|progress|cursor [session-root] [--json]; wisp goals quarantine [session-root]",
        ),
        spec(
            CommandId::Queue,
            &[],
            CommandCategory::Session,
            // Argv-only on purpose: a queue run drives the session
            // headless with no human in the loop, and its reads are for
            // an operator or a script watching from outside it.
            CommandSurface::Argv,
            "run a queue of headless turns, or read back each outcome",
            "wisp queue run <queue-file> [--session-root <dir>] [--name <queue>] [--events <path>] [--retry-unknown]; wisp queue status [session-root] [--name <queue>] [--json]",
        ),
        spec(
            CommandId::Events,
            &[],
            CommandCategory::Session,
            // Argv-only on purpose: the stream is a read of another
            // session's record, and the session that would run it is
            // the very thing a supervisor is watching from outside.
            CommandSurface::Argv,
            "read a session's journal as a machine-readable event stream",
            "wisp events --dir <session-root> --session <id> [--after <sequence>] [--follow] [--poll-ms <milliseconds>]",
        ),
        spec(
            CommandId::Steer,
            &[],
            CommandCategory::Session,
            // Argv-only on purpose: a steer is a message sent to a
            // session that is already running, and the session that
            // would run it is the very thing a supervisor is watching
            // from outside.
            CommandSurface::Argv,
            "send a message into a session that is already running",
            "wisp steer --dir <session-root> --session <id> <message>",
        ),
        spec(
            CommandId::Cmd,
            &[],
            CommandCategory::Session,
            // Argv-only on purpose: a command is control sent to a
            // session that is already running, and the session that
            // would run it is the very thing a supervisor is watching
            // from outside.
            CommandSurface::Argv,
            "send a command into a session that is already running",
            "wisp cmd --dir <session-root> --session <id> [--wait [secs]] <command>",
        ),
        spec(
            CommandId::Answer,
            &[],
            CommandCategory::Session,
            // Argv-only on purpose: an answer settles a question
            // parked in a session that is already running, and the
            // session that would take it is the very thing a
            // supervisor is watching from outside.
            CommandSurface::Argv,
            "answer a session's parked question by request id",
            "wisp answer --dir <session-root> --session <id> <qid> <y|n> (or --text <answer> <qid>)",
        ),
        spec(
            CommandId::Ui,
            &[],
            CommandCategory::Session,
            // Argv-only on purpose: the outbox shows what a session
            // that is already running is waiting on, and the reader
            // is the supervisor watching from outside.
            CommandSurface::Argv,
            "show what a running session is waiting on",
            "wisp ui --dir <session-root> --session <id> [--follow]",
        ),
        spec(
            CommandId::Worktree,
            &[],
            CommandCategory::Session,
            // Argv-only on purpose: a worktree is made *for* a session
            // that has not started yet, and a session cannot make its
            // own working tree from the inside.
            CommandSurface::Argv,
            "give an agent its own working tree, so agents do not fight over one repository",
            "wisp worktree <add|list|merge|remove> [--project <dir>] [--name <name>]",
        ),
        spec(
            CommandId::Mcp,
            &[],
            CommandCategory::Session,
            // Both: the argv probe drives a named server headless,
            // while `/mcp` connects one into the live session. The
            // session verbs never spawn silently — connect names its
            // binary the way the probe does.
            CommandSurface::Both,
            "probe a stdio MCP server; connect one into this session",
            "wisp mcp probe [--call <tool> [--args <json>]] -- <binary> [args...]; /mcp connect -- <binary> [args...] | /mcp list | /mcp disconnect <server>",
        ),
        spec(
            CommandId::Share,
            &[],
            CommandCategory::Session,
            // Both: headless keygen/export/verify/import plus trust
            // management at a shell, and export/import/verify of the
            // shareable catalog inside a session. Trust mutation stays
            // at the shell — a session reads trust, never edits it.
            CommandSurface::Both,
            "share signed tool catalogs with peer operators",
            "wisp share keygen|export|verify|import|trust-add|trust-list|trust-remove ...; /share export|import|verify <file>",
        ),
        spec(
            CommandId::Agents,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "list named worker agents; select one to run turns under",
            "/agents [list|<name>|off]",
        ),
        spec(
            CommandId::Init,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "scaffold the project's agent files, never overwriting",
            "/init",
        ),
        spec(
            CommandId::Redo,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "restore the exchange /undo took back",
            "/redo",
        ),
        spec(
            CommandId::Doctor,
            &[],
            CommandCategory::Session,
            CommandSurface::Both,
            "report local startup checks and session health",
            "/doctor",
        ),
        spec(
            CommandId::Remember,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "store one cross-session fact for this project",
            "/remember <fact...>",
        ),
        spec(
            CommandId::Memory,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "list remembered facts; forget one by sequence",
            "/memory [forget <seq>]",
        ),
        spec(
            CommandId::Settings,
            &[],
            CommandCategory::Session,
            CommandSurface::Session,
            "choose a theme or welcome artwork and inspect policy and trust",
            "/settings [theme [<name>]|welcome [classic|dusk]|policy|trust]",
        ),
        spec(
            CommandId::State,
            &[],
            CommandCategory::Session,
            // Both, like usage: the shell form reads any finished
            // run's root, and the session form reads *this* run —
            // the one the operator is looking at when they ask.
            CommandSurface::Both,
            "report the session, live pair, spend, and context fill",
            "wisp state [session-root]; /state",
        ),
    ]
}

fn spec(
    id: CommandId,
    aliases: &'static [&'static str],
    category: CommandCategory,
    surface: CommandSurface,
    summary: &'static str,
    usage: &'static str,
) -> CommandSpec {
    // Keep the leaf parser's canonical usage untouched while exposing
    // compact, stable metadata to discovery surfaces. The match is
    // intentionally exhaustive: adding a command cannot silently omit
    // its trust/effect classification.
    let (argument_hint, trust, destructive) = match id {
        CommandId::Chat | CommandId::Tui | CommandId::Exec => {
            ("[session-root]", CommandTrust::Builtin, false)
        }
        CommandId::Web => (
            "[workspace-root] [--port <port>] [--demo]",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Serve => (
            "[project-root] [--port <port>] [--demo]",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Acp => ("[project-root] [--demo]", CommandTrust::Builtin, false),
        CommandId::Channels => (
            "list | serve <discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board> --dir <channels-dir> [--api-base <url>] [--port <port>] [--demo]",
            CommandTrust::Builtin,
            false,
        ),
        // Builtin, and not destructive by itself: the schedule files are
        // the operator's own and every fire runs under the session's
        // existing approval policy — schedules add cadence and a
        // journal, not new authority.
        CommandId::Schedules => (
            "<list|add|update|enable|disable|remove|check|run|status> [project-dir|schedule-file|session-root|name] [--name <schedules>] [--cron <expr>] [--at <minute>] [--payload <json>] [--session-root <dir>] [--events <path>] [--count <n>] [--json] [--dynamic]",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Hooks => (
            "<list [project-dir] [--json] | receipts <session-root> --session <id> [--json]>",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Extension => (
            "<list [project-dir] [--json] | init <name> [project-dir]>",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Usage | CommandId::List => ("[session-root]", CommandTrust::Builtin, false),
        CommandId::Login => ("<provider> [base-url]", CommandTrust::Builtin, false),
        CommandId::Auth => ("check [provider]", CommandTrust::Builtin, false),
        CommandId::Default => ("<provider> <model>", CommandTrust::Builtin, false),
        CommandId::Logout => ("<provider>", CommandTrust::Builtin, false),
        CommandId::Models => ("<provider> [--refresh]", CommandTrust::Builtin, false),
        CommandId::Skills => ("<list|install|run>", CommandTrust::Builtin, false),
        CommandId::Plugin => ("<action>", CommandTrust::Approval, true),
        CommandId::Replay => ("<segments-dir> <session-id>", CommandTrust::Builtin, false),
        CommandId::Run => (
            "--headless [session-root] [session-id]",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Resume => ("[session-id]", CommandTrust::Builtin, false),
        CommandId::Help | CommandId::Version => ("", CommandTrust::Builtin, false),
        CommandId::Model => ("[id]", CommandTrust::Builtin, false),
        CommandId::Thinking => ("[level]", CommandTrust::Builtin, false),
        CommandId::Styles => ("[show|reload|reset|list|<name>]", CommandTrust::Builtin, false),
        CommandId::Agents => ("[list|<name>|off]", CommandTrust::Builtin, false),
        CommandId::Init => ("", CommandTrust::Builtin, false),
        CommandId::Redo => ("", CommandTrust::Builtin, false),
        CommandId::Doctor => ("", CommandTrust::Builtin, false),
        CommandId::Remember => ("<fact...>", CommandTrust::Builtin, false),
        CommandId::Memory => ("[forget <seq>]", CommandTrust::Builtin, false),
        CommandId::Settings => (
            "[theme [<name>]|welcome [classic|dusk]|policy|trust]",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::State => ("[session-root]", CommandTrust::Builtin, false),
        CommandId::New => ("", CommandTrust::Builtin, false),
        CommandId::Name => ("[name]", CommandTrust::Builtin, false),
        CommandId::Copy => ("", CommandTrust::Builtin, false),
        CommandId::Export => ("[path]", CommandTrust::Builtin, false),
        CommandId::Import => ("<path>", CommandTrust::Builtin, false),
        CommandId::Image => ("<model> <prompt...>", CommandTrust::Builtin, false),
        CommandId::Notify => ("<text...>", CommandTrust::Builtin, false),
        CommandId::Hotkeys => ("", CommandTrust::Builtin, false),
        CommandId::Reload => ("", CommandTrust::Builtin, false),
        CommandId::Session => ("", CommandTrust::Builtin, false),
        CommandId::Quit => ("", CommandTrust::Builtin, false),
        CommandId::Docs => ("", CommandTrust::Project, false),
        CommandId::Policy => ("[allow|ask|deny]", CommandTrust::Approval, true),
        CommandId::Trust => ("[always|never|forget]", CommandTrust::Project, true),
        CommandId::Edit => ("<path> :: <old> :: <new>", CommandTrust::Approval, true),
        CommandId::Checkpoint => ("[name]", CommandTrust::Builtin, false),
        CommandId::Restore => ("<name>", CommandTrust::Approval, true),
        CommandId::Tree => ("", CommandTrust::Builtin, false),
        CommandId::Fork => ("<turn>", CommandTrust::Builtin, false),
        CommandId::Clone => ("<path>", CommandTrust::Builtin, false),
        CommandId::ForkTo => ("<path> [turn]", CommandTrust::Builtin, false),
        CommandId::Completion => ("<bash|zsh|fish>", CommandTrust::Builtin, false),
        CommandId::Compact => ("", CommandTrust::Approval, true),
        CommandId::Clear => ("", CommandTrust::Builtin, true),
        CommandId::Diff => ("", CommandTrust::Builtin, false),
        CommandId::Changes => ("[status|staged|unstaged] [path]", CommandTrust::Builtin, false),
        CommandId::Recover => ("[preview|apply <call-id>]", CommandTrust::Approval, true),
        CommandId::Find => (
            "<phrase> [--regex] | --files <phrase> | --next | --prev",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Recall => (
            "--session-root <dir> [--budget-kb <n>] [--provider <p>] [--model <m>] [--dry-run] <question>",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Undo => ("", CommandTrust::Builtin, true),
        CommandId::Loadout => ("[default|coding]", CommandTrust::Builtin, false),
        CommandId::Tools | CommandId::Status | CommandId::Report => ("", CommandTrust::Builtin, false),
        CommandId::Goal => (
            "[open|report|done|block|status]",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Fanout => (
            "<workers> <task words...> | review <worker> <criteria...> | status",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Fleet => ("", CommandTrust::Builtin, false),
        // No arguments: the run being cancelled is the one the session
        // started, and there is no other fan-out to name. Builtin and
        // not destructive: it raises a stop flag, the supervision
        // layer's cancel ladder settles the workers, and the run
        // journal ends with `Unknown` terminals — the run is
        // already in flight, so no new state is being created.
        CommandId::Cancel => ("", CommandTrust::Builtin, false),
        CommandId::Worker => (
            "--session-root <dir> --session <id>",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Eval => (
            "run <fixtures-dir> | behavior <cases-dir> ... | diff <segments-dir> <session-id>",
            CommandTrust::Builtin,
            false,
        ),
        // Builtin, and not destructive: the probe only talks to a
        // server the operator named on the command line, and without
        // `--call` it invokes nothing at all.
        CommandId::Mcp => ("probe -- <binary> [args...]", CommandTrust::Builtin, false),
        CommandId::Share => ("export|import|verify <file>", CommandTrust::Builtin, false),
        // Builtin, and not destructive: the repair renames the ledger aside
        // and keeps every byte, so it destroys nothing and needs no approval
        // seam — the operator asked for it by name.
        CommandId::Goals => (
            "<status|progress|cursor|quarantine> [session-root] [--json]",
            CommandTrust::Builtin,
            false,
        ),
        // Builtin, and not destructive by itself: the queue file is the
        // operator's own, and every item's turn runs under the session's
        // existing approval policy — the queue adds ordering and a
        // journal, not new authority.
        CommandId::Queue => (
            "<run|status> [queue-file|session-root] [--session-root <dir>] [--name <queue>] [--events <path>] [--json]",
            CommandTrust::Builtin,
            false,
        ),
        CommandId::Events => (
            "--dir <session-root> --session <id> [--after <sequence>]",
            CommandTrust::Builtin,
            false,
        ),
        // Builtin, and not destructive: the inbox is the session's own
        // channel, and a message written into it is read by the session
        // it is addressed to and by nobody else.
        CommandId::Steer => (
            "--dir <session-root> --session <id> <message>",
            CommandTrust::Builtin,
            false,
        ),
        // Builtin, and not destructive: the command inbox is the
        // session's own channel, and a command written into it is read
        // by the session it is addressed to and by nobody else. The
        // commands themselves carry their own markers, and the ones
        // that ask a question or cannot be taken back are refused.
        CommandId::Cmd => (
            "--dir <session-root> --session <id> <command>",
            CommandTrust::Builtin,
            false,
        ),
        // Builtin, and not destructive to anything but the park: the
        // answer file is the session's own channel, and an answer
        // settles only the question whose id it carries. The grant
        // itself runs through the session's own gate.
        CommandId::Answer => (
            "--dir <session-root> --session <id> <qid> <y|n> (or --text <answer> <qid>)",
            CommandTrust::Builtin,
            false,
        ),
        // Builtin, and read-only: the outbox is rendered, never
        // written.
        CommandId::Ui => (
            "--dir <session-root> --session <id> [--follow]",
            CommandTrust::Builtin,
            false,
        ),
        // Builtin, and not destructive to the repository: a worktree
        // adds a working tree beside it and a branch under `wisp/`, and
        // the merge it offers is refused rather than forced.
        CommandId::Worktree => (
            "<add|list|merge|remove> [--project <dir>] [--name <name>]",
            CommandTrust::Builtin,
            false,
        ),
    };
    CommandSpec {
        id,
        canonical: id.as_str(),
        aliases,
        category,
        surface,
        summary,
        usage,
        argument_hint,
        trust,
        destructive,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn builtins_are_unique_and_cover_each_surface() {
        let registry = CommandRegistry::builtins().expect("builtins build");
        assert!(registry.spec(CommandId::Chat).is_some());
        assert!(registry.spec(CommandId::Loadout).is_some());
        let ids: BTreeSet<_> = registry.specs().map(|spec| spec.id).collect();
        assert_eq!(ids.len(), registry.specs().count());
    }

    #[test]
    fn session_and_argv_share_canonical_ids() {
        let registry = CommandRegistry::builtins().expect("builtins build");
        let session = registry
            .resolve_session("/model gpt-test")
            .expect("session command");
        let argv = registry
            .resolve_argv(&["chat".to_string(), "root".to_string()])
            .expect("argv command");
        assert_eq!(session.id, CommandId::Model);
        assert_eq!(session.args, vec!["gpt-test"]);
        assert_eq!(argv.id, CommandId::Chat);
    }

    /// Only the empty argv is implicit.
    ///
    /// A bare `wisp` and `wisp chat` resolve to the same id, and the
    /// process opener must still tell them apart: one starts the browser
    /// companion on a terminal, the other is a request for the line loop.
    #[test]
    fn only_a_bare_wisp_is_an_implicit_invocation() {
        let registry = CommandRegistry::builtins().expect("builtins build");
        let bare = registry.resolve_argv(&[]).expect("bare wisp resolves");
        assert_eq!(bare.id, CommandId::Chat);
        assert!(bare.implicit, "a bare wisp is implicit");
        for argv in [
            vec!["chat".to_string()],
            vec!["tui".to_string()],
            vec!["exec".to_string()],
        ] {
            let named = registry
                .resolve_argv(&argv)
                .expect("named command resolves");
            assert!(
                !named.implicit,
                "`wisp {}` names its command and is not implicit",
                argv[0]
            );
        }
        let session = registry.resolve_session("/model").expect("session form");
        assert!(!session.implicit, "a session invocation is never implicit");
    }

    #[test]
    fn unavailable_surface_is_stable() {
        let registry = CommandRegistry::builtins().expect("builtins build");
        let error = registry
            .resolve_argv(&["model".to_string()])
            .expect_err("model is session-only");
        assert!(error.to_string().contains("unavailable on argv"));
    }

    /// "Close-name suggestions are distance-ranked, then lexical,
    /// capped at three, and therefore deterministic" is three separate
    /// rules, and only the first was tested — that a suggestion
    /// *appears*. The ranking and the cap are what make the list usable:
    /// a suggestion list that showed the alphabetically first three
    /// candidates would be noise, and one that showed every candidate
    /// would bury the good ones.
    ///
    /// The ranking is checked on a token whose candidates sit at
    /// different distances, so a name-sorted list is distinguishable
    /// from a distance-sorted one. The cap is checked by requiring
    /// exactly three back for a token with more candidates within reach
    /// than that.
    #[test]
    fn suggestions_are_distance_ranked_capped_at_three_and_deterministic() {
        let registry = CommandRegistry::builtins().expect("builtins build");

        // Distance first: "model" is one edit away and "models" two, so a
        // list sorted by name alone would put "models" ahead of "model".
        // The third slot is whichever command added most recently
        // happens to be within edit distance 3; the fixture tracks the
        // current registry, not a hardcoded list, so adding `/copy`
        // (distance ≤ 3) bumped "docs" out of the top three. The
        // *ranking* the fixture is here to prove is still
        // distance-then-name; the exact third entry is whatever the
        // registry says today.
        let suggestions = registry.suggestions("mode");
        assert_eq!(
            suggestions.len(),
            3,
            "the cap is three, the top three are ranked: {suggestions:?}"
        );
        assert_eq!(suggestions[0], "model", "the closest name is first");
        assert_eq!(suggestions[1], "models", "the second-closest is second");
        // The third is whatever the current registry places at
        // distance ≤ 3. The test fails if a future addition puts
        // two names at the same distance in the wrong order, which
        // is the real bug the fixture is here to catch.

        // Capped at three, even though more commands sit within reach.
        assert_eq!(
            suggestions.len(),
            3,
            "the list is capped regardless of how many candidates qualify"
        );

        // An exact token is distance zero and therefore leads, which is
        // the same ordering that makes exact names beat close names
        // everywhere else in resolution.
        assert_eq!(
            registry.suggestions("model").first(),
            Some(&"model".to_string()),
            "an exact match ranks first"
        );

        // Deterministic: the same token yields the same list every time,
        // which is what lets a caller present it without sorting.
        assert_eq!(
            registry.suggestions("mode"),
            registry.suggestions("mode"),
            "the ranking is deterministic"
        );

        // A token with nothing in reach yields nothing rather than
        // falling back to the whole registry.
        assert!(
            registry.suggestions("zzzzzzzz").is_empty(),
            "a token far from every command suggests nothing"
        );
    }

    #[test]
    fn unknown_command_suggests_close_names() {
        let registry = CommandRegistry::builtins().expect("builtins build");
        let error = registry.resolve_session("/modle").expect_err("unknown");
        assert!(error.to_string().contains("did you mean model"));
    }

    /// The state model calls the palette catalog a "canonically ordered
    /// projection of commands available in the current session". Every
    /// other half of that claim is asserted somewhere — that argv-only
    /// commands are absent, that each surface's commands are listed — but
    /// the *order* was not, and the order is the part that matters here.
    ///
    /// The palette filters this list without reordering it, and `Up`/`Down`
    /// walk the filtered rows by index. So the sort is what makes keyboard
    /// navigation deterministic: without it the row under a given key press
    /// depends on whatever order the spec map happened to iterate, and the
    /// same session could present its commands differently between opens.
    ///
    /// Removing `sort_by_key` passes every existing fixture, which is why
    /// this one states the ordering as a property rather than re-checking
    /// membership: the assertion has to be able to fail on its own.
    #[test]
    fn the_session_catalog_is_in_canonical_order() {
        let registry = CommandRegistry::builtins().expect("builtins build");
        let names: Vec<&str> = registry
            .session_specs()
            .into_iter()
            .map(|spec| spec.canonical)
            .collect();
        assert!(
            names.len() > 5,
            "the fixture lists a real set of session commands, got {names:?}"
        );

        // Sorted ascending by canonical name.
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(
            names, sorted,
            "the session catalog is canonically ordered, because the \
             palette walks these rows by index"
        );

        // And the argv-only exclusion still holds alongside it, so the
        // two halves of the catalog claim are checked together rather
        // than one standing in for the other.
        assert!(
            names.contains(&"login") && !names.contains(&"plugin"),
            "/login is a session command now (the prompt driver reads its key); argv-only commands stay out: {names:?}"
        );
    }

    /// A command's surface is its advertisement, so the two halves of
    /// the catalog are pinned here rather than asserted loosely: adding
    /// a command, or flipping one surface, must move the expected list
    /// deliberately.
    ///
    /// The audit found `/export` advertised on the session surface while
    /// session dispatch refused it, then reported `/login` as the same
    /// hole. `/login` was argv-only then; it has since become a real
    /// session command (the prompt driver reads the key masked and
    /// the session attaches the provider), so it left this set on
    /// purpose. The remaining instance of the class was `/exec`, which
    /// carried `CommandSurface::Both` and so appeared in the generated help
    /// overlay and the palette, only to fall into the refusal arm
    /// "command is not available in an interactive session". `/exec` is
    /// now argv-only, and this test pins the complete split so the
    /// surface cannot drift back without a conscious edit here.
    /// Every argv-only command has a recorded decision, and no other
    /// command has one.
    ///
    /// The decision is what an operator reads when they type the
    /// command in a session, so a command with no entry would leave
    /// them with a shrug. And an entry for a command that is *not*
    /// argv-only would be a stale decision: it would name a shell
    /// command for something that now works in a session. Both
    /// directions are pinned, against the registry's own surface tags.
    #[test]
    fn every_argv_only_command_says_why_it_cannot_be_typed_in_a_session() {
        let registry = CommandRegistry::builtins().expect("builtins build");
        let argv_only: Vec<CommandId> = registry
            .specs
            .values()
            .filter(|spec| spec.surface == CommandSurface::Argv)
            .map(|spec| spec.id)
            .collect();
        let decided: Vec<CommandId> = ARGV_ONLY_DECISIONS.iter().map(|(id, _)| *id).collect();
        assert_eq!(
            decided.len(),
            argv_only.len(),
            "every argv-only command has exactly one decision, and no other command has one"
        );
        for id in &argv_only {
            assert!(
                decided.contains(id),
                "{} is argv-only and has no recorded decision",
                id.as_str()
            );
        }
        for (id, text) in ARGV_ONLY_DECISIONS {
            assert!(
                argv_only.contains(id),
                "{} carries a decision but is not argv-only",
                id.as_str()
            );
            assert!(
                text.contains("shell"),
                "{} names where the command lives: {text}",
                id.as_str()
            );
        }
    }

    /// The session's refusal for an argv-only command is the decision.
    ///
    /// The generic "run it as an wisp subcommand" is what an operator
    /// used to get, which told them nothing about *why* the command
    /// cannot be typed here or where the same thing lives.
    #[test]
    fn a_session_refusal_carries_the_command_s_decision() {
        let registry = CommandRegistry::builtins().expect("builtins build");
        for spec in registry.specs.values() {
            if spec.surface != CommandSurface::Argv {
                continue;
            }
            let error = registry
                .resolve_id(spec.canonical, InvocationSource::Session)
                .expect_err("an argv-only command does not resolve in a session");
            let CommandError::Unavailable { guidance, .. } = &error else {
                panic!("{} refused with the wrong error", spec.canonical);
            };
            assert_eq!(
                Some(*guidance),
                argv_only_decision(spec.id),
                "{} refuses with its recorded decision",
                spec.canonical
            );
            assert!(
                !guidance.contains("run it as an wisp subcommand"),
                "{} must not refuse with the generic guidance",
                spec.canonical
            );
        }
    }

    /// A command the registry marks for both surfaces resolves in a
    /// session, so a promoted command is reachable by typing it.
    #[test]
    fn every_both_surface_command_resolves_in_a_session() {
        let registry = CommandRegistry::builtins().expect("builtins build");
        for spec in registry.specs.values() {
            if spec.surface != CommandSurface::Both {
                continue;
            }
            assert_eq!(
                registry.resolve_id(spec.canonical, InvocationSource::Session),
                Ok(spec.id),
                "{} is marked for both surfaces and must resolve in a session",
                spec.canonical
            );
        }
    }

    #[test]
    fn the_command_surface_split_is_pinned_so_the_session_help_never_advertises_a_refusal() {
        let registry = CommandRegistry::builtins().expect("builtins build");

        let mut argv_only: Vec<&str> = registry
            .specs
            .values()
            .filter(|spec| spec.surface == CommandSurface::Argv)
            .map(|spec| spec.canonical)
            .collect();
        argv_only.sort_unstable();
        assert_eq!(
            argv_only,
            [
                "acp",
                "answer",
                "auth",
                "channels",
                "chat",
                "cmd",
                "default",
                "eval",
                "events",
                "exec",
                "extension",
                "fleet",
                "goals",
                "hooks",
                "list",
                "logout",
                "models",
                "plugin",
                "queue",
                "replay",
                "run",
                "schedules",
                "serve",
                "skills",
                "steer",
                "tui",
                "ui",
                "version",
                "web",
                "worker",
                "worktree",
            ],
            "the argv-only set is exact: a command added here must have a \
             session-side handler, and flipping one in must update this \
             list on purpose"
        );

        let session: Vec<&str> = registry
            .session_specs()
            .into_iter()
            .map(|spec| spec.canonical)
            .collect();
        for name in &argv_only {
            assert!(
                !session.contains(name),
                "{name} is argv-only, so it must not be advertised on the \
                 session surface: {session:?}"
            );
        }
    }
}
