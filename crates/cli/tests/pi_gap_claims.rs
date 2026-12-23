//! The Pi-gap tasklist's Wisp-side numbers are checked against the
//! registry, so a command added and the tasklist left alone fails here
//! rather than in an operator's terminal.
//!
//! The tasklist lives at `docs/reviews/pi-gap-tasklist.md`. It is a
//! review document, so its prose is free to change; what is not free is
//! the claim it makes about how large the command surface is and which
//! commands sit on which surface. The numbers are read from the
//! document's own words, so a command added and the document updated
//! passes; a command added and the document left alone fails.
//!
//! The scope is deliberately narrow. The document also names Pi's
//! commands — `/tree`, `/fork`, `/clone`, `/settings` — and those are
//! not Wisp's, so the gate reads the document's *Wisp* claims only: the
//! registry's size, the three surface counts, and the names of the
//! argv-only commands.

use std::collections::BTreeSet;
use std::path::PathBuf;

use cli::command_registry::{CommandRegistry, CommandSurface};

fn tasklist() -> String {
    let path: PathBuf = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("docs")
        .join("reviews")
        .join("pi-gap-tasklist.md");
    std::fs::read_to_string(&path).expect("the tasklist is readable")
}

/// The G4 section of the document — the one that states the registry's
/// size and the surface split.
///
/// Scoping matters here: the document also states Pi's command counts
/// ("33 commands"), and those are not Wisp's numbers. The section is
/// found by its heading and runs to the next one. The byte offset of
/// the section within the document comes back too, so a range this
/// section computes is in the document's own coordinates.
fn g4_section(document: &str) -> Result<(&str, usize), String> {
    let start = document
        .find("### G4.")
        .ok_or_else(|| "the document no longer has a G4 section".to_string())?;
    let after = &document[start..];
    let end = after[1..]
        .find("\n### ")
        .map(|index| index + 1)
        .unwrap_or(after.len());
    Ok((&after[..end], start))
}

/// The number of commands the registry holds, as the document states it.
///
/// The digits' byte range comes back too, so a probe that wants to
/// build a stale copy can change the very digits this reads rather
/// than the first matching text in the document.
fn stated_total(document: &str) -> Result<(usize, std::ops::Range<usize>), String> {
    let (section, offset) = g4_section(document)?;
    for line in section.lines() {
        let Some(index) = line.find(" commands") else {
            continue;
        };
        let before = &line[..index];
        let trimmed = before.trim_end();
        let digits_len = trimmed
            .chars()
            .rev()
            .take_while(|character| character.is_ascii_digit())
            .count();
        let digits: String = trimmed[trimmed.len() - digits_len..].to_string();
        if digits.is_empty() {
            continue;
        }
        let count: usize = digits.parse().map_err(|_| {
            format!("the document's command count {digits:?} is not a number this gate reads")
        })?;
        let line_start = section.find(line).unwrap_or(0);
        let start = offset + line_start + trimmed.len() - digits_len;
        return Ok((count, start..start + digits.len()));
    }
    Err("the G4 section no longer states a command count as '<n> commands'".to_string())
}

/// The count the document states for one surface, in the form
/// `<n> are \`surface=<name>\``.
fn stated_surface_count(document: &str, marker: &str) -> Result<usize, String> {
    let (section, _) = g4_section(document)?;
    let mut rest = section;
    while let Some(index) = rest.find(marker) {
        let before = &rest[..index];
        if let Some(are) = before.rfind(" are") {
            let clause = before[..are].trim_end();
            let digits: String = clause
                .chars()
                .rev()
                .take_while(|character| character.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                let count: usize =
                    digits.chars().rev().collect::<String>().parse().map_err(|_| {
                        format!(
                            "the document's count for {marker} is {digits:?}, not a number this gate reads"
                        )
                    })?;
                return Ok(count);
            }
        }
        rest = &rest[index + marker.len()..];
    }
    Err(format!(
        "the document no longer states a count for {marker}"
    ))
}

/// The argv-only command names the document lists.
///
/// The list is the paragraph that follows the sentence naming it, so a
/// name added to the list is read but a name mentioned elsewhere in the
/// document - Pi's commands, or Wisp's in a different context - is not.
fn stated_argv_names(document: &str) -> Result<Vec<String>, String> {
    let anchor = document
        .find("argv-only commands are")
        .ok_or_else(|| "the document no longer lists the argv-only commands".to_string())?;
    let paragraph = &document[anchor..];
    let end = paragraph.find("\n\n").unwrap_or(paragraph.len());
    let mut names = Vec::new();
    let mut rest = &paragraph[..end];
    while let Some(start) = rest.find('`') {
        let after = &rest[start + 1..];
        let Some(end_tick) = after.find('`') else {
            break;
        };
        let token = &after[..end_tick];
        if let Some(name) = token.strip_prefix('/') {
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                names.push(name.to_string());
            }
        }
        rest = &after[end_tick + 1..];
    }
    if names.is_empty() {
        return Err("the document's argv-only list names no commands".to_string());
    }
    Ok(names)
}

/// The registry's own counts, by surface.
fn registry_counts() -> (usize, usize, usize, usize) {
    let registry = CommandRegistry::builtins().expect("the builtin registry builds");
    let mut argv = 0usize;
    let mut both = 0usize;
    let mut session = 0usize;
    for spec in registry.specs() {
        match spec.surface {
            CommandSurface::Argv => argv += 1,
            CommandSurface::Both => both += 1,
            CommandSurface::Session => session += 1,
        }
    }
    (registry.specs().count(), argv, both, session)
}

/// The registry's argv-only command names.
fn registry_argv_names() -> BTreeSet<String> {
    let registry = CommandRegistry::builtins().expect("the builtin registry builds");
    registry
        .specs()
        .filter(|spec| spec.surface == CommandSurface::Argv)
        .map(|spec| spec.canonical.to_string())
        .collect()
}

/// Whether the tasklist's counts are the registry's counts.
fn counts_agree(document: &str) -> Result<(), String> {
    let (total, argv, both, session) = registry_counts();

    let (stated_total, _) = stated_total(document)
        .map_err(|error| format!("the tasklist states no command count: {error}"))?;
    if stated_total != total {
        return Err(format!(
            "the tasklist says the registry holds {stated_total} commands and it holds {total}"
        ));
    }

    let stated_argv = stated_surface_count(document, "`surface=argv`")
        .map_err(|error| format!("the tasklist states no argv count: {error}"))?;
    if stated_argv != argv {
        return Err(format!(
            "the tasklist says {stated_argv} commands are argv-only and the registry has {argv}"
        ));
    }

    let stated_both = stated_surface_count(document, "`surface=argv+session`")
        .map_err(|error| format!("the tasklist states no argv+session count: {error}"))?;
    if stated_both != both {
        return Err(format!(
            "the tasklist says {stated_both} commands are argv+session and the registry has {both}"
        ));
    }

    let stated_session = stated_surface_count(document, "`surface=session`")
        .map_err(|error| format!("the tasklist states no session count: {error}"))?;
    if stated_session != session {
        return Err(format!(
            "the tasklist says {stated_session} commands are session-only and the registry has {session}"
        ));
    }

    if stated_argv + stated_both + stated_session != stated_total {
        return Err(format!(
            "the tasklist's three surface counts do not add up to its own total of {stated_total}"
        ));
    }
    Ok(())
}

/// The tasklist's counts are the registry's counts.
#[test]
fn the_tasklist_counts_the_commands_the_registry_has() {
    counts_agree(&tasklist()).expect("the tasklist's counts are the registry's counts");
}

/// The argv-only commands the tasklist names are the registry's.
#[test]
fn the_tasklist_names_the_argv_only_commands_the_registry_has() {
    let document = tasklist();
    let stated: BTreeSet<String> = stated_argv_names(&document)
        .expect("the document lists the argv-only commands")
        .into_iter()
        .collect();
    let code = registry_argv_names();
    let missing: Vec<&String> = code.difference(&stated).collect();
    let extra: Vec<&String> = stated.difference(&code).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the tasklist's argv-only list is not the registry's: it omits {missing:?} and names {extra:?}, \
         which the registry does not have"
    );
}

/// The count gate has teeth.
///
/// A gate that reads nothing is a gate that passes, so the check is
/// made against a copy of the document carrying a number the registry
/// does not have: the copy must fail, and the document as it stands
/// must pass. The copy is made in memory, so the document in the tree
/// is never touched, and the number it carries is derived from the
/// document rather than pinned here, so a command added later does not
/// make this probe stale.
#[test]
fn the_count_gate_notices_a_number_the_registry_does_not_have() {
    let document = tasklist();
    let (stated, range) = stated_total(&document).expect("the document states the registry's size");
    let wrong = if stated == 1 { 2 } else { stated - 1 };
    // Splice the wrong number into the very digits the gate reads, so
    // the probe cannot leave the gate reading an untouched copy.
    let mut stale = document.clone();
    stale.replace_range(range, &wrong.to_string());
    assert_ne!(
        stale, document,
        "the document's command count is not written the way this gate's stale-number probe expects"
    );

    let error = counts_agree(&stale).expect_err(
        "a tasklist claiming a command count the registry \
                                                does not have must fail the gate",
    );
    assert!(
        error.contains("commands"),
        "the gate must fail on the command count, not on something else: {error}"
    );
    assert!(
        counts_agree(&document).is_ok(),
        "the document as it stands must pass the gate"
    );
}
