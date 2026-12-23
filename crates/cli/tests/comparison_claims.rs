//! The capability comparison's Wisp column is checked against the
//! registry, so a renamed command cannot leave the document asserting
//! a command that no longer runs.
//!
//! The comparison lives at `docs/research/cli-capability-comparison.md`.
//! It is a research document, so its prose is free to change; what is
//! not free is the claim that a command Wisp names exists, or the
//! numbers the document measures the code with. Three checks live
//! here: the Wisp column's command names are resolved against the
//! registry on the surface the document names, the document's command
//! count and group count are read from that registry, and the
//! document's provider list is read from
//! `crates/provider/src/shapes.rs`. The counts are read from the
//! document's own words, so a command added and the document updated
//! passes; a probe beside each count check proves the check still
//! fails when the document's number or name has drifted.

use std::collections::BTreeSet;
use std::path::PathBuf;

use cli::command_registry::CommandRegistry;
use provider::known_providers;

fn comparison() -> String {
    let path: PathBuf = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("docs")
        .join("research")
        .join("cli-capability-comparison.md");
    std::fs::read_to_string(&path).expect("the comparison is readable")
}

/// One command the comparison's Wisp column names, and the surface it
/// claims it runs on.
///
/// A cell names a session command as `/name` and an argv command as
/// `wisp name`, and the two are different surfaces: `/exec` is not a
/// session command, and `wisp exec` is not a session one. The gate
/// checks the surface the document names, so a comparison that puts a
/// command on the wrong surface fails here.
#[derive(Debug, PartialEq, Eq)]
struct Claim {
    name: String,
    surface: Surface,
}

#[derive(Debug, PartialEq, Eq)]
enum Surface {
    Session,
    Argv,
}

fn eve_column_commands(document: &str) -> Vec<Claim> {
    let mut commands = Vec::new();
    for line in document.lines() {
        // A capability row: `| what | wisp | pi | ... |`.
        if !line.starts_with("| ") {
            continue;
        }
        let cells: Vec<&str> = line.split('|').collect();
        // cells[0] is empty (the line starts with the bar), cells[1]
        // is the capability, cells[2] is Wisp's answer.
        let Some(wisp) = cells.get(2) else {
            continue;
        };
        if wisp.contains("---") {
            continue;
        }
        let mut token = String::new();
        let mut in_code = false;
        for character in wisp.chars() {
            match character {
                '`' => {
                    if in_code {
                        commands.push(std::mem::take(&mut token));
                    }
                    in_code = !in_code;
                }
                _ if in_code => token.push(character),
                _ => {}
            }
        }
    }
    commands
        .into_iter()
        .filter_map(|token| {
            if let Some(name) = token.strip_prefix('/') {
                let name = name.split_whitespace().next()?;
                return plain_name(name).then(|| Claim {
                    name: name.to_string(),
                    surface: Surface::Session,
                });
            }
            if let Some(rest) = token.strip_prefix("wisp ") {
                let name = rest.split_whitespace().next()?;
                return plain_name(name).then(|| Claim {
                    name: name.to_string(),
                    surface: Surface::Argv,
                });
            }
            None
        })
        .collect()
}

/// A command name, if the token is one.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Every command the comparison attributes to Wisp exists.
///
/// The check is the comparison's own words, so a comparison that
/// names a command the registry does not have fails here rather than
/// in an operator's terminal.
#[test]
fn every_command_the_comparison_claims_exists_in_the_registry() {
    let document = comparison();
    let commands = eve_column_commands(&document);
    assert!(
        !commands.is_empty(),
        "the comparison's Wisp column names no commands, so this gate \
         would pass on a document that says nothing: the table's shape \
         has probably changed"
    );
    let registry = CommandRegistry::builtins().expect("the builtin registry builds");
    for claim in commands {
        let resolved = match claim.surface {
            Surface::Session => registry.resolve_session(&format!("/{}", claim.name)),
            Surface::Argv => registry.resolve_argv(std::slice::from_ref(&claim.name)),
        };
        assert!(
            resolved.is_ok(),
            "the comparison names {} on the {} surface and the registry \
             does not have it there",
            claim.name,
            match claim.surface {
                Surface::Session => "session",
                Surface::Argv => "argv",
            }
        );
    }
}

/// The command count and the group count the document states.
#[derive(Debug, PartialEq, Eq)]
struct StatedCounts {
    commands: usize,
    groups: usize,
    /// The word the document wrote the command count in, so a probe
    /// can put a different number in the document's own words.
    commands_word: String,
}

/// The providers the document lists, and the count it gives them.
#[derive(Debug, PartialEq, Eq)]
struct StatedProviders {
    count: usize,
    names: BTreeSet<String>,
}

/// A token with the document's punctuation taken off its ends.
fn bare(token: &str) -> &str {
    token.trim_matches(|character: char| !character.is_alphanumeric() && character != '-')
}

/// The number a word spells, for the numbers the document counts with.
///
/// The document writes its counts as words - "fifty commands in seven
/// groups" - and a hyphenated word adds its parts, so "fifty-one" is
/// fifty and one. A count past ninety-nine is one the document has not
/// needed yet, and a gate that guessed at one would be guessing.
fn number_word(word: &str) -> Option<usize> {
    let mut total = 0usize;
    for part in word.split('-') {
        total += match part {
            "zero" => 0,
            "one" => 1,
            "two" => 2,
            "three" => 3,
            "four" => 4,
            "five" => 5,
            "six" => 6,
            "seven" => 7,
            "eight" => 8,
            "nine" => 9,
            "ten" => 10,
            "eleven" => 11,
            "twelve" => 12,
            "thirteen" => 13,
            "fourteen" => 14,
            "fifteen" => 15,
            "sixteen" => 16,
            "seventeen" => 17,
            "eighteen" => 18,
            "nineteen" => 19,
            "twenty" => 20,
            "thirty" => 30,
            "forty" => 40,
            "fifty" => 50,
            "sixty" => 60,
            "seventy" => 70,
            "eighty" => 80,
            "ninety" => 90,
            _ => return None,
        };
    }
    Some(total)
}

/// The command count and the group count the document states.
///
/// The document says how large the command surface is, in words, and
/// the gate reads those words rather than a number typed into this
/// file: a command added and the document updated passes, and a
/// command added and the document left alone fails here.
fn stated_counts(document: &str) -> Result<StatedCounts, String> {
    let tokens: Vec<String> = document
        .split_whitespace()
        .map(|token| bare(token).to_string())
        .collect();
    for window in tokens.windows(5) {
        if window[1] != "commands" || window[2] != "in" || window[4] != "groups" {
            continue;
        }
        let commands = number_word(&window[0]).ok_or_else(|| {
            format!(
                "the document's command count word {:?} is not one this gate reads",
                window[0]
            )
        })?;
        let groups = number_word(&window[3]).ok_or_else(|| {
            format!(
                "the document's group count word {:?} is not one this gate reads",
                window[3]
            )
        })?;
        return Ok(StatedCounts {
            commands,
            groups,
            commands_word: window[0].clone(),
        });
    }
    Err("the document no longer states a command count in the form \
         '<n> commands in <n> groups'"
        .to_string())
}

/// The byte range of the parenthetical the document lists its
/// providers in.
fn provider_paren(document: &str) -> Option<std::ops::Range<usize>> {
    let anchor = document.find("provider list")?;
    let open = document[anchor..].find('(')? + anchor;
    let close = document[open..].find(')')? + open;
    Some(open + 1..close)
}

/// The providers the document lists, and the count it gives them.
///
/// The document names every provider the picker can offer and says
/// where that list came from, so the gate reads the parenthetical it
/// writes them in: the count, then the names.
fn stated_providers(document: &str) -> Result<StatedProviders, String> {
    let range = provider_paren(document).ok_or_else(|| {
        "the document no longer lists its providers in a parenthetical this gate reads".to_string()
    })?;
    let inside = &document[range];
    let names_at = inside.find("names:").ok_or_else(|| {
        "the document's provider list no longer reads '<n> names: a, b, c'".to_string()
    })?;
    let count_word = inside[..names_at]
        .split_whitespace()
        .last()
        .map(bare)
        .ok_or_else(|| "the document's provider list states no count".to_string())?;
    let count = number_word(count_word).ok_or_else(|| {
        format!(
            "the document's provider count word {:?} is not one this gate reads",
            count_word
        )
    })?;
    let names: BTreeSet<String> = inside[names_at + "names:".len()..]
        .split(',')
        .map(|name| bare(name).to_string())
        .filter(|name| !name.is_empty())
        .collect();
    Ok(StatedProviders { count, names })
}

/// Whether the document's counts are the registry's counts.
///
/// The document tells the reader how large the command surface is, and
/// a number that no longer matches the registry is a number that is
/// wrong.
fn counts_agree(document: &str) -> Result<(), String> {
    let stated = stated_counts(document)?;
    let registry = CommandRegistry::builtins().expect("the builtin registry builds");
    let entries = registry.help_entries();
    let groups: BTreeSet<&str> = entries
        .iter()
        .map(|entry| entry.category.as_str())
        .collect();
    if stated.commands != entries.len() {
        return Err(format!(
            "the document says {} commands and the registry has {}",
            stated.commands,
            entries.len()
        ));
    }
    if stated.groups != groups.len() {
        return Err(format!(
            "the document says {} groups and the registry has {}",
            stated.groups,
            groups.len()
        ));
    }
    Ok(())
}

/// Whether the providers the document lists are the providers the code
/// has.
///
/// The document says the provider list comes from
/// `crates/provider/src/shapes.rs`, so the two must be the same
/// list: a provider added there and not named here leaves the
/// document claiming a smaller surface than the code has, and a
/// provider named here and not there leaves it claiming one Wisp cannot
/// connect to.
fn providers_agree(document: &str) -> Result<(), String> {
    let stated = stated_providers(document)?;
    let code: BTreeSet<String> = known_providers()
        .into_iter()
        .map(|(name, _endpoint)| name.to_string())
        .collect();
    let missing: Vec<&str> = code
        .difference(&stated.names)
        .map(|name| name.as_str())
        .collect();
    let extra: Vec<&str> = stated
        .names
        .difference(&code)
        .map(|name| name.as_str())
        .collect();
    if !missing.is_empty() || !extra.is_empty() {
        return Err(format!(
            "the document's provider list is not the code's: the document omits {missing:?} and \
             names {extra:?}, which the code does not have"
        ));
    }
    if stated.count != code.len() {
        return Err(format!(
            "the document says {} providers and the code has {}",
            stated.count,
            code.len()
        ));
    }
    Ok(())
}

/// The document's command count is the registry's command count.
#[test]
fn the_comparison_counts_the_commands_the_registry_has() {
    counts_agree(&comparison()).expect("the document's counts are the registry's counts");
}

/// The providers the document lists are the providers the code has.
#[test]
fn the_comparison_lists_the_providers_the_code_has() {
    providers_agree(&comparison()).expect("the document's provider list is the code's");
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
    let document = comparison();
    let stated = stated_counts(&document).expect("the document states its command counts");
    let wrong_word = ["zero", "one", "two", "three", "four", "five"]
        .into_iter()
        .find(|word| number_word(word) != Some(stated.commands))
        .expect("one of these words counts differently");
    let stale = document.replacen(
        &format!("{} commands", stated.commands_word),
        &format!("{wrong_word} commands"),
        1,
    );
    assert_ne!(
        stale, document,
        "the document's command count is not written the way this gate's stale-number probe \
         expects, so the probe cannot build a document with a wrong count"
    );
    assert!(
        counts_agree(&stale).is_err(),
        "a document claiming a command count the registry does not have must fail the gate"
    );
    let error = counts_agree(&stale).expect_err("the stale document must fail the gate");
    assert!(
        error.contains("commands"),
        "the gate must fail on the command count, not on something else: {error}"
    );
    assert!(
        counts_agree(&document).is_ok(),
        "the document as it stands must pass the gate"
    );
    // A count past the one the document carries today is still read,
    // so a command added and the document updated needs no change to
    // this gate.
    assert_eq!(number_word("fifty-one"), Some(51));
}

/// The provider gate has teeth.
///
/// The same proof for the provider list: a copy of the document that
/// drops a provider the code has must fail, and the document as it
/// stands must pass. The copy is in memory, and the provider it drops
/// is whichever the document lists last.
#[test]
fn the_provider_gate_notices_a_provider_the_code_does_not_have() {
    let document = comparison();
    let stated = stated_providers(&document).expect("the document lists its providers");
    let range = provider_paren(&document).expect("the document lists its providers");
    let inside = &document[range.clone()];
    let last = inside
        .rsplit(',')
        .next()
        .map(bare)
        .filter(|name| !name.is_empty())
        .expect("the document lists at least one provider");
    let mut shortened = inside.to_string();
    shortened = shortened.replacen(last, "", 1);
    let mut stale = document.clone();
    stale.replace_range(range, &shortened);
    assert_ne!(
        stale, document,
        "the provider list is not written the way this gate's missing-provider probe expects, \
         so the probe cannot build a document that drops a provider"
    );
    assert!(
        providers_agree(&stale).is_err(),
        "a document listing fewer providers than the code has must fail the gate"
    );
    let error = providers_agree(&stale).expect_err("the stale document must fail the gate");
    assert!(
        error.contains("provider"),
        "the gate must fail on the provider list, not on something else: {error}"
    );
    assert!(
        providers_agree(&document).is_ok(),
        "the document as it stands must pass the gate"
    );
    assert!(
        stated.names.contains(last),
        "the provider this gate's probe drops is one the document lists"
    );
}
