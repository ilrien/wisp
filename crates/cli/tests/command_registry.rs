//! Public command-registry contract tests.

use cli::command_registry::{
    CommandCategory, CommandError, CommandId, CommandRegistry, InvocationSource,
};

#[test]
fn registry_covers_declared_taxonomy_and_compatibility_names() {
    let registry = CommandRegistry::builtins().expect("built-in registry");
    for category in [
        CommandCategory::Session,
        CommandCategory::Provider,
        CommandCategory::Loadout,
        CommandCategory::Tools,
        CommandCategory::TrustPolicy,
        CommandCategory::Navigation,
        CommandCategory::Coding,
    ] {
        assert!(
            registry.specs().any(|spec| spec.category == category),
            "missing category {category:?}"
        );
    }
    let invocation = registry
        .resolve_argv(&["auth".into(), "check".into(), "openai".into()])
        .expect("legacy auth syntax resolves");
    assert_eq!(invocation.id, CommandId::Auth);
    assert_eq!(invocation.args, vec!["check", "openai"]);
    let alias = registry.resolve_session("/h").expect("help alias resolves");
    assert_eq!(alias.id, CommandId::Help);
}

#[test]
fn help_exposes_argument_surface_trust_and_destructive_markers() {
    let registry = CommandRegistry::builtins().expect("built-in registry");
    let help = registry.help();
    assert!(help.contains("/policy [allow|ask|deny]"), "{help}");
    assert!(
        help.contains("surface=session; trust=approval; destructive"),
        "{help}"
    );
    assert!(help.contains("/trust [always|never|forget]"), "{help}");
    assert!(
        help.contains("surface=session; trust=project; destructive"),
        "{help}"
    );
    assert!(help.contains("/loadout [default|coding]"), "{help}");
    assert!(help.contains("surface=session; trust=builtin"), "{help}");
}

/// The matrix says a wrong-surface command "produces a stable
/// `unavailable on argv|session` error and names the other surface" —
/// symmetric wording, and neither side had a fixture. The existing ones
/// cover a session typo and an argv wrong-surface command; nothing ran
/// an argv-only command through a *session*, which is the one case that
/// shows the session side produces its own half of the wording rather
/// than reusing argv's.
///
/// Both halves are checked here, each naming the surface to use
/// instead. The session half names it in the operator's words: the
/// command's recorded decision, so the refusal says *where* the same
/// thing lives. The wording is checked exactly because it is built
/// from the decision table at runtime — the literal appears nowhere in
/// the source, so nothing else pins it.
#[test]
fn a_wrong_surface_command_names_the_other_surface_on_both_sides() {
    let registry = CommandRegistry::builtins().expect("built-in registry");

    // argv given a session-only command.
    let on_argv = registry
        .resolve_argv(&["policy".into()])
        .expect_err("policy is session-only");
    assert_eq!(
        on_argv.to_string(),
        "command /policy is unavailable on argv: use it from an interactive session",
        "argv names the other surface and how to get there"
    );

    // The same mismatch seen from the other side, which the argv
    // fixture cannot reach: a session given an argv-only command.
    // The session side carries that command's **recorded decision** —
    // why it cannot be typed here and where the same thing lives — so
    // an operator is not told only that the command is unavailable.
    let on_session = registry
        .resolve_session("/version")
        .expect_err("version is argv-only");
    assert_eq!(
        on_session.to_string(),
        "command /version is unavailable on session: the start card already names the \
         version: run `wisp version` at a shell",
        "the session side names argv in its own words, and says where the command lives"
    );

    // Neither message suggests close names: a wrong surface is not a
    // typo, and offering `/model` for `/version` would be noise.
    for error in [&on_argv, &on_session] {
        assert!(
            !error.to_string().contains("did you mean"),
            "a wrong-surface command is not a near miss: {error}"
        );
    }

    // And a genuine typo on the session side still suggests, so the
    // unavailable wording has not swallowed that path.
    let typo = registry
        .resolve_session("/modle")
        .expect_err("a typo is unknown");
    assert!(
        typo.to_string().contains("did you mean model"),
        "a typo still suggests: {typo}"
    );
}

#[test]
fn both_surfaces_report_stable_unknown_and_unavailable_errors() {
    let registry = CommandRegistry::builtins().expect("built-in registry");
    let unknown = registry
        .resolve_session("/modle")
        .expect_err("typo is unknown");
    assert_eq!(
        unknown.to_string(),
        "unknown session command \"modle\" (did you mean model, models, goal)"
    );
    let unavailable = registry
        .resolve_argv(&["policy".into()])
        .expect_err("session-only policy");
    assert_eq!(
        unavailable.to_string(),
        "command /policy is unavailable on argv: use it from an interactive session"
    );
    assert_eq!(
        registry.resolve_id("chat", InvocationSource::Session),
        Err(CommandError::Unavailable {
            id: CommandId::Chat,
            source: InvocationSource::Session,
            // The recorded decision, not the generic wording: an
            // operator who typed `/chat` inside a session is told
            // where a chat is started.
            guidance: "a chat is started at a shell, not from inside one: run `wisp chat` there",
        })
    );
}

/// "The first whitespace-delimited token selects the command. The
/// remaining tail is preserved for legacy leaf parsing, including
/// argument values that happen to resemble another command" — the
/// "including" clause is the whole point and had no fixture. Every
/// existing case passes ordinary arguments like `check openai`, which
/// would resolve identically under either reading.
///
/// The failure it rules out is specific: a resolver that looked for a
/// command name anywhere in the line would treat `/policy /login` as a
/// request to run `/login` with `/policy` as an argument. A user
/// writing a literal command name as an argument — a path, a query, a
/// quoted fragment — would silently have it executed instead.
#[test]
fn the_first_token_selects_the_command_and_command_like_arguments_stay_arguments() {
    let registry = CommandRegistry::builtins().expect("built-in registry");

    // An argument that is itself a real, available command name. It
    // stays an argument.
    let invocation = registry
        .resolve_session("/policy /login")
        .expect("policy takes an argument");
    assert_eq!(invocation.id, CommandId::Policy, "the first token wins");
    assert_eq!(
        invocation.args,
        vec!["/login"],
        "a command name in the tail stays a verbatim argument"
    );

    // Both forms of it, so the rule is not specific to one command.
    let diff = registry
        .resolve_session("/diff /policy")
        .expect("diff takes an argument");
    assert_eq!(diff.id, CommandId::Diff);
    assert_eq!(diff.args, vec!["/policy"]);

    // The slash is part of the argument, not stripped: the leaf parser
    // is handed the tail verbatim, and a path beginning with a slash is
    // exactly the kind of value that must survive untouched.
    let session = registry
        .resolve_session("/policy /tmp/session-root")
        .expect("policy takes an argument");
    assert_eq!(
        session.args,
        vec!["/tmp/session-root"],
        "an absolute path argument is preserved whole"
    );

    // And ordinary arguments still split on whitespace, which is the
    // other half of "the remaining tail is preserved" — preserved, not
    // treated as one blob.
    let many = registry
        .resolve_session("/policy allow deny always")
        .expect("policy takes arguments");
    assert_eq!(many.args, vec!["allow", "deny", "always"]);

    // A bare `/` still resolves to help, which is the degenerate case
    // of "the first token selects the command" with no token at all.
    let bare = registry.resolve_session("/").expect("bare slash is help");
    assert_eq!(bare.id, CommandId::Help);
    assert!(bare.args.is_empty(), "and takes no arguments");
}

/// "Unknown names produce a stable `unknown session command ...` error;
/// argv uses its corresponding stable wording" — the session half is
/// pinned, the argv half is not. Nothing asserted that argv says
/// "unknown **argv** command" rather than reusing the session sentence,
/// which is the mistake the word "corresponding" is there to prevent: a
/// user reading an argv error and being told it came from an interactive
/// session has been told the wrong surface.
///
/// The suggestion list is pinned in the same assertion, because the two
/// halves are one message and the argv side of both was unasserted.
/// The ranking itself is covered elsewhere; what matters here is that
/// argv carries it at all, and in the distance order the shared helper
/// produces rather than a fixed list.
/// A leading dash makes the first token a flag, never a command name.
///
/// `resolve_argv` stripped every leading dash and matched by name alone,
/// so `--chat` (and `-chat`, `---chat`) started the prompt loop instead
/// of being refused — while `wisp --frobnicate` echoed the token back
/// WITHOUT its dashes, so the operator could not even see which spelling
/// was refused. The C11 rule the argv layer already states is that a
/// dash token is a flag; this pins it at the resolver.
#[test]
fn a_dash_first_token_is_refused_as_a_flag_not_resolved_as_a_command() {
    let registry = CommandRegistry::builtins().expect("built-in registry");
    for token in ["--chat", "-chat", "---chat", "--exec", "---exec"] {
        let error = registry
            .resolve_argv(&[token.to_string()])
            .expect_err("a dash token never resolves as a command");
        assert_eq!(
            error.to_string(),
            format!("unknown argv command {token:?}"),
            "the refusal echoes the operator's token, dashes and all"
        );
    }
    // The four first-token flags are still answered by their exact
    // spelling, and a bare command word still resolves.
    assert_eq!(
        registry
            .resolve_argv(&["--version".into()])
            .expect("version")
            .id,
        CommandId::Version
    );
    assert_eq!(
        registry.resolve_argv(&["-h".into()]).expect("help").id,
        CommandId::Help
    );
    assert_eq!(
        registry.resolve_argv(&["exec".into()]).expect("exec").id,
        CommandId::Exec
    );
}

#[test]
fn argv_unknown_names_use_the_argv_wording_and_carry_suggestions() {
    let registry = CommandRegistry::builtins().expect("built-in registry");

    // The argv wording, exactly.
    let unknown = registry
        .resolve_argv(&["bogus".to_string()])
        .expect_err("bogus is not a command");
    assert_eq!(
        unknown.to_string(),
        "unknown argv command \"bogus\" (did you mean docs, goals, login)",
        "argv names its own surface rather than reusing the session wording"
    );

    // And the session wording is genuinely different, so the two cannot
    // have converged without one of these assertions failing.
    let session = registry
        .resolve_session("/bogus")
        .expect_err("bogus is not a session command");
    assert_eq!(
        session.to_string(),
        "unknown session command \"bogus\" (did you mean docs, goals, login)",
        "the session surface keeps its own wording"
    );

    // A typo that has a close name is ranked by distance, on both
    // surfaces, so the argv message carries a real suggestion rather
    // than the first three names in the registry.
    let typo = registry
        .resolve_argv(&["modle".to_string()])
        .expect_err("modle is a typo");
    assert_eq!(
        typo.to_string(),
        "unknown argv command \"modle\" (did you mean model, models, goal)",
        "argv carries the same distance-ranked suggestions as the session"
    );

    // The token is quoted verbatim, so a name containing a quote cannot
    // forge the rest of the sentence.
    let quoted = registry
        .resolve_argv(&["a\"b".to_string()])
        .expect_err("a\"b is not a command");
    assert!(
        quoted.to_string().contains("\"a\\\"b\""),
        "the refused token is escaped inside the message: {quoted}"
    );
}

/// The `/state` alias resolves, and only where the table says it does.
///
/// The command table's row is `` `status` (`state`) | session |
/// session | `state` `` — four columns whose content is entirely
/// surface-scoping: `state` is an alias, it resolves on the **session**
/// surface, and it does *not* resolve on the argv surface. The only alias
/// any fixture resolved was `/h`, so all three parts of that row were
/// unasserted: an alias removed from the spec, or one that leaked onto
/// argv, would leave the suite green while the table became false.
///
/// The argv half is the one worth pinning. `resolve_argv` is what a shell
/// user types, and a session-only command reached from argv would run
/// without the session it is about — so the refusal is the behaviour,
/// not a limitation.
#[test]
fn state_resolves_on_both_surfaces_as_its_own_command() {
    let registry = CommandRegistry::builtins().expect("built-in registry");

    // `/state` used to alias `/status`; since C9 it is the snapshot
    // command on both surfaces, like usage. The canonical status
    // name still resolves to the strip.
    let canonical = registry
        .resolve_session("/status")
        .expect("the canonical name resolves");
    assert_eq!(canonical.id, CommandId::Status);
    assert_eq!(canonical.source, InvocationSource::Session);

    let slash = registry
        .resolve_session("/state")
        .expect("/state resolves in session");
    assert_eq!(
        slash.id,
        CommandId::State,
        "and names the snapshot, not the strip"
    );
    assert_eq!(
        slash.source, canonical.source,
        "a resolved invocation carries the surface it resolved on, not the \\
         one it was typed on"
    );

    let shell = registry
        .resolve_argv(&["state".into()])
        .expect("wisp state resolves at a shell");
    assert_eq!(shell.id, CommandId::State);
    // `/status` itself stays session-only, which is what makes the
    // snapshot's argv reach a property of the new command rather
    // than of the old alias.
    assert!(
        registry.resolve_argv(&["status".into()]).is_err(),
        "and /status itself is argv-refused"
    );
}

/// Help teaches the browser opener. The terminal surface remains explicit.
#[test]
fn help_teaches_bare_wisp_and_hides_the_legacy_tui_alias() {
    let registry = CommandRegistry::builtins().expect("built-in registry");
    let help = registry.help();
    assert!(help.contains("local browser companion"), "{help}");
    assert!(help.contains("/chat"), "{help}");
    assert!(!help.contains("/tui"), "{help}");
    assert!(
        help.contains("wisp tui"),
        "the explicit terminal opener is documented: {help}"
    );
    assert!(
        registry
            .session_specs()
            .iter()
            .all(|spec| spec.canonical != "tui"),
        "session command completion is projected from the registry and omits /tui"
    );
    let tui = registry
        .resolve_argv(&["tui".into()])
        .expect("wisp tui is an argv command");
    assert_eq!(tui.id, CommandId::Tui);
    assert!(!tui.implicit, "a named command is never implicit");
    let bare = registry.resolve_argv(&[]).expect("bare wisp resolves");
    assert_eq!(
        bare.id,
        CommandId::Chat,
        "bare wisp resolves through the shared opener"
    );
    assert!(bare.implicit, "and is the one implicit invocation");
    assert!(bare.args.is_empty(), "and takes no arguments");
}

#[test]
fn every_registered_spelling_resolves_only_on_its_declared_surfaces() {
    use cli::command_registry::CommandSurface;
    let registry = CommandRegistry::builtins().expect("built-in registry");
    for spec in registry.specs() {
        for name in std::iter::once(spec.canonical).chain(spec.aliases.iter().copied()) {
            let argv = [name.to_owned(), "/other".into(), "two words".into()];
            let on_argv = registry.resolve_argv(&argv);
            let on_session = registry.resolve_session(&format!("/{name} /other  two"));
            for (source, surface, invocation) in [
                (InvocationSource::Argv, CommandSurface::Argv, on_argv),
                (
                    InvocationSource::Session,
                    CommandSurface::Session,
                    on_session,
                ),
            ] {
                if spec.surface.allows(surface) {
                    let invocation = invocation.unwrap_or_else(|error| panic!("{name}: {error}"));
                    assert_eq!(invocation.id, spec.id, "{name} {source:?}");
                    assert_eq!(invocation.source, source, "{name}");
                    assert_eq!(
                        invocation.args.first().map(String::as_str),
                        Some("/other"),
                        "{name}"
                    );
                    if source == InvocationSource::Argv {
                        assert_eq!(invocation.args, argv[1..], "{name}");
                    } else {
                        assert_eq!(
                            invocation.raw_tail.as_deref(),
                            Some("/other  two"),
                            "{name}"
                        );
                    }
                } else {
                    assert!(
                        matches!(invocation, Err(CommandError::Unavailable { id, source: actual, .. })
                            if id == spec.id && actual == source),
                        "{name} {source:?}: {invocation:?}"
                    );
                }
            }
        }
    }
}
