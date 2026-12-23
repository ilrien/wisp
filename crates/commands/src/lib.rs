//! Declarative slash-commands and prompt assets (EVE-35).
//!
//! See `docs/design/commands-nav-v0.md`. Assets are data: discovery
//! reads explicitly named directories, resolution substitutes text,
//! and nothing here executes plugins, shells, or models.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

/// Largest single asset accepted (refused before parsing).
pub const MAX_ASSET_BYTES: u64 = 64 * 1024;
/// Longest description line accepted.
pub const MAX_DESC_CHARS: usize = 256;
/// Command names: lowercase ASCII alnum + `-`, 1..=64 chars.
pub const MAX_NAME_LEN: usize = 64;

/// One malformed asset or unreadable file. Names the file and the
/// decisive fact; discovery collects these per file rather than
/// letting one bad asset blind every command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetError {
    Io { file: PathBuf, detail: String },
    TooLarge { file: PathBuf },
    BadName { file: PathBuf, reason: String },
    StemMismatch { file: PathBuf, header: String },
    MissingSeparator { file: PathBuf },
    EmptyBody { file: PathBuf },
    BadDescription { file: PathBuf },
}

impl fmt::Display for AssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AssetError::Io { file, detail } => {
                write!(f, "command asset {}: I/O: {detail}", file.display())
            }
            AssetError::TooLarge { file } => write!(
                f,
                "command asset {}: past {MAX_ASSET_BYTES} bytes",
                file.display()
            ),
            AssetError::BadName { file, reason } => {
                write!(f, "command asset {}: bad name: {reason}", file.display())
            }
            AssetError::StemMismatch { file, header } => write!(
                f,
                "command asset {}: header names {header:?}, file stem differs",
                file.display()
            ),
            AssetError::MissingSeparator { file } => write!(
                f,
                "command asset {}: missing `---` header separator",
                file.display()
            ),
            AssetError::EmptyBody { file } => {
                write!(f, "command asset {}: empty prompt body", file.display())
            }
            AssetError::BadDescription { file } => write!(
                f,
                "command asset {}: description past {MAX_DESC_CHARS} chars",
                file.display()
            ),
        }
    }
}

impl std::error::Error for AssetError {}

/// Same command name, different body, in two files. The index keeps
/// the first directory's asset and reports every collision: no merge,
/// no precedence magic beyond first-dir-wins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
    pub name: String,
    pub kept: PathBuf,
    pub dropped: PathBuf,
}

/// Resolution failure. Unknown names are never prefix-guessed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    MissingSlash { input: String },
    Unknown { name: String },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::MissingSlash { input } => {
                write!(f, "not a command (missing `/` prefix): {input:?}")
            }
            ResolveError::Unknown { name } => write!(f, "unknown command {name:?}"),
        }
    }
}

impl std::error::Error for ResolveError {}

/// One parsed prompt asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandAsset {
    pub name: String,
    pub description: String,
    pub body: String,
    pub source: PathBuf,
}

/// A resolved invocation: the asset plus verbatim argument text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCommand<'a> {
    pub asset: &'a CommandAsset,
    pub args: String,
}

impl<'a> ResolvedCommand<'a> {
    /// Expand `{args}` over the body (verbatim, no quoting or shell
    /// interpretation). Unknown `{...}` tokens stay literal.
    pub fn apply(&self) -> String {
        self.asset.body.replace("{args}", &self.args)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Parse one asset file's text. `stem` is the file stem the header
/// name must match; `source` is recorded for diagnostics.
pub fn parse_asset(stem: &str, text: &str, source: &Path) -> Result<CommandAsset, AssetError> {
    let file = source.to_path_buf();
    let bad_name = |reason: &str| AssetError::BadName {
        file: file.clone(),
        reason: reason.to_string(),
    };
    let mut lines = text.lines();
    let title = lines
        .next()
        .ok_or_else(|| AssetError::MissingSeparator { file: file.clone() })?;
    let name = title
        .strip_prefix("# ")
        .ok_or_else(|| bad_name("first line must be `# <name>`"))?;
    if !valid_name(name) {
        return Err(bad_name("lowercase ASCII alnum + `-`, 1..=64 chars"));
    }
    if name != stem {
        return Err(AssetError::StemMismatch {
            file: file.clone(),
            header: name.to_string(),
        });
    }
    let mut description = String::new();
    let mut separator = false;
    for line in lines.by_ref() {
        if line == "---" {
            separator = true;
            break;
        }
        if let Some(desc) = line.strip_prefix("> ") {
            if desc.chars().count() > MAX_DESC_CHARS {
                return Err(AssetError::BadDescription { file: file.clone() });
            }
            if !description.is_empty() {
                description.push('\n');
            }
            description.push_str(desc);
        } else if line.trim().is_empty() {
            continue;
        } else {
            return Err(AssetError::MissingSeparator { file: file.clone() });
        }
    }
    if !separator {
        return Err(AssetError::MissingSeparator { file: file.clone() });
    }
    let body: String = lines.collect::<Vec<_>>().join("\n");
    if body.trim().is_empty() {
        return Err(AssetError::EmptyBody { file: file.clone() });
    }
    Ok(CommandAsset {
        name: name.to_string(),
        description,
        body,
        source: file,
    })
}

/// What `discover` found: the index plus every per-file report.
/// Malformed assets never fail the whole scan; only an unreadable
/// directory itself is fatal (`Err`).
#[derive(Debug, Default)]
pub struct ScanReport {
    pub index: CommandIndex,
    pub malformed: Vec<AssetError>,
    pub collisions: Vec<Collision>,
    pub identical_shadows: Vec<(String, PathBuf)>,
}

/// Name → asset, first directory wins. Discovery only: resolution
/// never touches the filesystem.
#[derive(Debug, Default)]
pub struct CommandIndex {
    assets: BTreeMap<String, CommandAsset>,
}

impl CommandIndex {
    /// Discover `<dir>/*.md` across explicit operator-named
    /// directories, in order. No recursion, no ambient search, no
    /// subprocesses, no plugin imports — files are read as data.
    /// An unreadable directory entry is an `Err` (like the
    /// directory itself), never a silent skip: dropping entries
    /// would report a smaller command set as the whole set.
    /// Symlinks are not followed: an asset outside the named
    /// directory is not the operator's asset, and `is_file` on
    /// the path would follow it out.
    pub fn discover(dirs: &[&Path]) -> Result<ScanReport, AssetError> {
        let mut report = ScanReport::default();
        for dir in dirs {
            let entries = fs::read_dir(dir).map_err(|e| AssetError::Io {
                file: dir.to_path_buf(),
                detail: e.to_string(),
            })?;
            let mut files: Vec<PathBuf> = Vec::new();
            for entry in entries {
                let entry = entry.map_err(|e| AssetError::Io {
                    file: dir.to_path_buf(),
                    detail: e.to_string(),
                })?;
                if entry.file_type().map(|t| t.is_file()).unwrap_or(false)
                    && entry.path().extension().is_some_and(|ext| ext == "md")
                {
                    files.push(entry.path());
                }
            }
            files.sort();
            for file in files {
                let stem = file
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                // Bounded read: the cap bounds the read itself,
                // not just the kept prefix. A same-name file that
                // grew after a size check would otherwise be
                // fully materialised before the check refused it.
                let bytes = {
                    use std::io::Read as _;
                    let opened = fs::File::open(&file).map_err(|e| AssetError::Io {
                        file: file.clone(),
                        detail: e.to_string(),
                    })?;
                    let mut buffer = Vec::new();
                    opened
                        .take(MAX_ASSET_BYTES + 1)
                        .read_to_end(&mut buffer)
                        .map_err(|e| AssetError::Io {
                            file: file.clone(),
                            detail: e.to_string(),
                        })?;
                    buffer
                };
                if bytes.len() as u64 > MAX_ASSET_BYTES {
                    report.malformed.push(AssetError::TooLarge { file });
                    continue;
                }
                let text = match String::from_utf8(bytes) {
                    Ok(text) => text,
                    Err(_) => {
                        report.malformed.push(AssetError::BadName {
                            file,
                            reason: "not valid UTF-8".to_string(),
                        });
                        continue;
                    }
                };
                match parse_asset(&stem, &text, &file) {
                    Err(error) => report.malformed.push(error),
                    Ok(asset) => {
                        if let Some(kept) = report.index.assets.get(&asset.name) {
                            if kept.body == asset.body {
                                report.identical_shadows.push((asset.name.clone(), file));
                            } else {
                                report.collisions.push(Collision {
                                    name: asset.name.clone(),
                                    kept: kept.source.clone(),
                                    dropped: file,
                                });
                            }
                        } else {
                            report.index.assets.insert(asset.name.clone(), asset);
                        }
                    }
                }
            }
        }
        Ok(report)
    }

    /// Resolve `/name args...`: `/` prefix required, name exact.
    pub fn resolve(&self, input: &str) -> Result<ResolvedCommand<'_>, ResolveError> {
        let rest = input
            .strip_prefix('/')
            .ok_or_else(|| ResolveError::MissingSlash {
                input: input.to_string(),
            })?;
        let (name, args) = match rest.find(char::is_whitespace) {
            Some(at) => (&rest[..at], rest[at..].trim_start().to_string()),
            None => (rest, String::new()),
        };
        match self.assets.get(name) {
            Some(asset) => Ok(ResolvedCommand { asset, args }),
            None => Err(ResolveError::Unknown {
                name: name.to_string(),
            }),
        }
    }

    pub fn get(&self, name: &str) -> Option<&CommandAsset> {
        self.assets.get(name)
    }

    pub fn names(&self) -> Vec<&str> {
        self.assets.keys().map(String::as_str).collect()
    }

    pub fn len(&self) -> usize {
        self.assets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.assets.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(text: &str) -> Result<CommandAsset, AssetError> {
        parse_asset("review", text, Path::new("review.md"))
    }

    #[test]
    fn minimal_asset_parses() {
        let parsed = asset("# review\n---\nLook at {args}.").unwrap();
        assert_eq!(parsed.name, "review");
        assert_eq!(parsed.description, "");
        assert_eq!(parsed.body, "Look at {args}.");
    }

    #[test]
    fn malformed_shapes_rejected() {
        assert!(matches!(
            asset("no title\n---\nbody"),
            Err(AssetError::BadName { .. })
        ));
        assert!(matches!(
            asset("# review\nno separator\nbody"),
            Err(AssetError::MissingSeparator { .. })
        ));
        assert!(matches!(
            asset("# review\n---\n   "),
            Err(AssetError::EmptyBody { .. })
        ));
        assert!(matches!(
            parse_asset("other", "# review\n---\nbody", Path::new("other.md")),
            Err(AssetError::StemMismatch { .. })
        ));
        assert!(matches!(
            asset("# REV\n---\nbody"),
            Err(AssetError::BadName { .. })
        ));
    }

    /// Discovery follows no symlinks: an asset only reachable
    /// through a link to outside the named directory is not the
    /// operator's asset, and a link is not a file entry the scan
    /// can vet.
    #[test]
    fn discovery_does_not_follow_symlinks() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("wisp-cmds-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let outside = dir.join("outside.md");
        std::fs::write(&outside, "# review\n---\nLook at {args}.").expect("outside asset");
        let scope = dir.join("scope");
        std::fs::create_dir_all(&scope).expect("scope dir");
        std::os::unix::fs::symlink(&outside, scope.join("review.md")).expect("a link");
        let report = CommandIndex::discover(&[&scope]).expect("the scan runs");
        assert!(
            report.index.get("review").is_none(),
            "a symlinked asset is not discovered"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}

/// The name rules — lowercase ASCII alphanumerics plus `-`, 1..=64
/// characters, matching the file stem — are a separate gate from the
/// stem cross-check, and no fixture reached them.
/// `malformed_shapes_rejected` covers a missing title, a missing
/// separator, an empty body, and a stem mismatch, but not one name
/// validity case: not the length cap, not a case, not a character the
/// alphabet does not contain.
///
/// That is an operator-facing rule with a boundary in it, and the
/// boundary is where an off-by-one hides. `len() <= MAX_NAME_LEN` is
/// inclusive, so a 64-character name is legal and a 65-character name is
/// not; nothing said so anywhere. The character rule is the other half:
/// an operator who writes `Review.md` or `my_command.md` gets a silently
/// malformed asset rather than a discovered one, and a file the scan
/// skips is a file the operator believes is installed.
///
/// Each rejected character class is pinned separately rather than as
/// one "bad name" case, because a rule written as an allow-list and a
/// rule written as a deny-list fail on different inputs: an allow-list
/// rejects everything unlisted, a deny-list admits anything not
/// forbidden. The positive cases pin the other end, so a mutation that
/// rejects all hyphens or all digits is caught too.
#[test]
fn asset_names_are_lowercase_ascii_alnum_or_dash_within_the_length_cap() {
    let parse = |name: &str| {
        parse_asset(
            name,
            &format!("# {name}\n---\nbody text\n"),
            Path::new("fixture.md"),
        )
    };

    // The cap is inclusive at 64 and exclusive at 65.
    let at_cap = "a".repeat(MAX_NAME_LEN);
    assert!(
        parse(&at_cap).is_ok(),
        "a {MAX_NAME_LEN}-character name is exactly at the cap and is legal"
    );
    let over_cap = "a".repeat(MAX_NAME_LEN + 1);
    assert!(
        matches!(parse(&over_cap), Err(AssetError::BadName { .. })),
        "one character over the cap is refused"
    );

    // The character class: letters, digits, and a single internal dash
    // are what a name may contain.
    for good in [
        "a",
        "review",
        "review-the-diff",
        "a1",
        "1",
        "0",
        "a-b-c-d",
        "----",
    ] {
        assert!(
            parse(good).is_ok(),
            "{good:?} is within the name rules and must be discovered"
        );
    }

    // An empty name cannot reach a header at all, but the rule is
    // stated as 1..=MAX_NAME_LEN, so it is pinned directly.
    assert!(
        !valid_name(""),
        "an empty name is never valid, whatever the parser does with it"
    );

    // Each rejected character class, one at a time. Control characters
    // are checked against the rule alone: a newline never reaches the
    // name check, because the header parser rejects the line first, so
    // asserting a particular error for it would be asserting a detail
    // of header parsing rather than of the name rules.
    for bad in [
        "Review", // uppercase
        "REVIEW",
        "my_command",  // underscore
        "my.command",  // dot
        "my command",  // space
        "my/command",  // slash
        "my\\command", // backslash
        "my:command",  // colon
        "café",        // non-ASCII
        "レビュー",    // non-ASCII script
    ] {
        assert!(
            matches!(parse(bad), Err(AssetError::BadName { .. })),
            "{bad:?} is outside the name rules and must be refused, not \
             silently discovered under a mangled name"
        );
        assert!(!valid_name(bad), "{bad:?} must also fail the rule directly");
    }
    for control in ["tab\there", "new\nline", "bell\u{7}"] {
        assert!(
            !valid_name(control),
            "{control:?} is outside the name rules even though the header \
             parser rejects it before the name check is reached"
        );
    }

    // And the rule itself, independent of any parse, so a parser change
    // cannot quietly redefine what a name is.
    assert!(valid_name("ok-name-1"));
    assert!(!valid_name("Ok-Name-1"));
    assert!(!valid_name("ok_name_1"));
    assert!(!valid_name(&"a".repeat(MAX_NAME_LEN + 1)));
    assert!(valid_name(&"a".repeat(MAX_NAME_LEN)));
}

/// The description cap is counted in **characters**, not bytes, and the
/// cap is inclusive at 256 per line. Neither was asserted anywhere, and
/// the character rule is the one an operator hits first: a description
/// containing an em dash, an accent, or any other multi-byte text is
/// longer in bytes than it is in characters, so a cap measured in bytes
/// would refuse a description the document permits.
///
/// The three claims on this one branch are pinned together because they
/// interact. A `> ` prefix opens each line, blank lines are skipped
/// rather than ending the header, and consecutive description lines join
/// with a newline rather than concatenating — so "each ≤ 256 chars"
/// bounds a line, not the whole description. Two lines of 256 are a
/// 512-character description, and that is legal; the fixture proves the
/// cap is per line by using a line that would only pass if it were.
///
/// A `>` without the trailing space is not a description line, and it is
/// not silently accepted either: it is body text before the separator,
/// which the parser refuses. That is the case most likely to be
/// "fixed" by accepting a bare `>`, so it is pinned.
#[test]
fn description_lines_are_capped_by_character_and_join_with_newlines() {
    let parse = |text: &str| parse_asset("review", text, Path::new("review.md"));

    // The cap is inclusive, and inclusive of the character count.
    let at_cap = "a".repeat(MAX_DESC_CHARS);
    let parsed = parse(&format!("# review\n> {at_cap}\n---\nbody\n")).expect("256 chars is legal");
    assert_eq!(
        parsed.description, at_cap,
        "a description of exactly the cap survives whole"
    );
    let over_cap = "a".repeat(MAX_DESC_CHARS + 1);
    assert!(
        matches!(
            parse(&format!("# review\n> {over_cap}\n---\nbody\n")),
            Err(AssetError::BadDescription { .. })
        ),
        "one character over the cap is refused"
    );

    // Characters, not bytes: 256 multi-byte characters is well over 256
    // bytes and is still legal, so a byte-counted cap would reject it.
    // Three bytes per character, so 256 of them are 768 bytes — well
    // past the cap measured in bytes, which is exactly the mistake a
    // `len()`-based cap would make.
    let multi_byte = "€".repeat(MAX_DESC_CHARS);
    assert!(
        multi_byte.len() > MAX_DESC_CHARS,
        "the fixture is longer in bytes ({}) than the character cap, so a \
         byte-counted rule would refuse it",
        multi_byte.len()
    );
    let parsed = parse(&format!("# review\n> {multi_byte}\n---\nbody\n"))
        .expect("a multi-byte description of 256 characters is legal");
    assert_eq!(
        parsed.description.chars().count(),
        MAX_DESC_CHARS,
        "and it is counted by character"
    );

    // The cap is per line, not per description: two full lines join.
    let two_lines = parse(&format!("# review\n> {at_cap}\n> {at_cap}\n---\nbody\n"))
        .expect("two capped lines are legal");
    assert_eq!(
        two_lines.description,
        format!("{at_cap}\n{at_cap}"),
        "consecutive description lines join with a newline rather than \
         concatenating, and each is bounded independently"
    );

    // A line over the cap refuses even when the other is well under it.
    assert!(
        matches!(
            parse(&format!("# review\n> short\n> {over_cap}\n---\nbody\n")),
            Err(AssetError::BadDescription { .. })
        ),
        "one over-long line refuses the whole asset"
    );

    // The prefix is `>` plus a space, and it consumes exactly that
    // space: `> no space` is a description line whose text is
    // "no space", not a line rejected for its spacing.
    let spaced = parse("# review\n> no space\n---\nbody\n")
        .expect("a > line with its space is a description");
    assert_eq!(
        spaced.description, "no space",
        "the prefix consumes the marker and the space, and nothing more"
    );

    // A bare `>` with no space is not a description line at all, and it
    // is not silently skipped either: before the separator it is
    // unexpected content, so the asset is refused.
    assert!(
        matches!(
            parse("# review\n>\n---\nbody\n"),
            Err(AssetError::MissingSeparator { .. })
        ),
        "a bare > is not a description line and is not accepted as one"
    );

    // And an asset with no description at all is legal, with an empty
    // description rather than an error.
    let none = parse("# review\n---\nbody\n").expect("a description is optional");
    assert_eq!(
        none.description, "",
        "and defaults to empty, not to an error"
    );
}

/// `apply` substitutes `{args}` once. The existing
/// `apply_leaves_unknown_tokens_literal` covers the *body* side —
/// `{unknown}` and `{{args}}` both survive as literals — but nothing
/// checked the side that matters more: the substituted text is not
/// rescanned.
///
/// The doc calls the expansion "verbatim, no quoting or shell
/// interpretation" and the tokens "never executed". A loop-until-stable
/// substitution would still satisfy the body fixture — the body has no
/// second `{args}` to expand — while quietly re-expanding a caller's own
/// text. `/weird {args}` would then expand the argument into the
/// argument, which is a caller-visible surprise and the closest this
/// path comes to interpreting its input.
///
/// The other two halves are the same one-line function and are equally
/// unasserted: an invocation with no arguments at all, and the trimming
/// rule at the argument boundary. `resolve` trims the whitespace that
/// separates the name from the arguments but does not trim the
/// arguments themselves, so trailing whitespace is the caller's to have
/// chosen — and that asymmetry is only visible by testing both sides.
#[test]
fn args_are_substituted_once_and_are_never_rescanned() {
    let dir = std::env::temp_dir().join(format!(
        "wisp-cmd-args-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("fixture directory");
    std::fs::write(dir.join("echo.md"), "# echo\n---\nbody[{args}]\n").expect("asset written");
    let report = CommandIndex::discover(&[&dir]).expect("dirs read");
    assert_eq!(
        report.malformed.len(),
        0,
        "the fixture parses: {:?}",
        report.malformed
    );

    // The load-bearing case: an argument that itself contains the
    // token. It is inserted verbatim and not expanded a second time.
    let resolved = report.index.resolve("/echo {args}").expect("resolves");
    assert_eq!(resolved.args, "{args}", "the argument is taken verbatim");
    assert_eq!(
        resolved.apply(),
        "body[{args}]",
        "and substitution is single-pass: the token inside the argument is \
         never re-expanded"
    );

    // A second round would produce "body[body[{args}]]" or similar, so
    // the string above is itself the proof there was no loop.
    let nested = report.index.resolve("/echo a{args}b").expect("resolves");
    assert_eq!(
        nested.apply(),
        "body[a{args}b]",
        "a token embedded mid-argument is equally untouched"
    );

    // No arguments at all: the token expands to nothing rather than
    // failing or being left in place.
    let bare = report.index.resolve("/echo").expect("resolves");
    assert_eq!(
        bare.args, "",
        "an invocation with no arguments has empty args"
    );
    assert_eq!(
        bare.apply(),
        "body[]",
        "and the token expands to nothing, leaving the surrounding text"
    );

    // The boundary between name and arguments: separating whitespace is
    // consumed, the argument's own trailing whitespace is not.
    let padded = report
        .index
        .resolve("/echo    spaced   ")
        .expect("resolves");
    assert_eq!(
        padded.args, "spaced   ",
        "leading separator whitespace is trimmed and trailing argument \\
         whitespace is the caller's"
    );
    assert_eq!(padded.apply(), "body[spaced   ]");

    // The doc's "never prefix-guessed": a bare word is not a command,
    // and an unknown name after a slash is not a near miss.
    assert!(
        matches!(
            report.index.resolve("echo x"),
            Err(ResolveError::MissingSlash { .. })
        ),
        "a bare word is refused rather than treated as an implied slash"
    );
    assert!(
        matches!(
            report.index.resolve("/echoo x"),
            Err(ResolveError::Unknown { .. })
        ),
        "and a near-miss name is unknown, never resolved to the closest match"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
