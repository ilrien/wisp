//! Transcript search over the journal (`/find`).
//!
//! The transcript is the journal's own text: user notes, assistant
//! text, and tool outputs, each with its journal sequence. Usage
//! frames, run facts, and loop markers are not conversation and are
//! never searched.
//!
//! Patterns are literal substrings, or `--regex` with a small
//! documented subset — no regex crate is vendored, and the offline
//! lockfile forbids adding one, so the engine below is
//! hand-rolled and deliberately narrow:
//!
//! - `.` any character, `*` `+` `?` greedily on the previous atom
//! - `[...]` classes with ranges (`a-z`), `[^...]` negation
//! - `\d \w \s` (ASCII) and `\D \W \S`, `\\` plus escaped punctuation
//! - `^` anchors at the pattern start, `$` at the pattern end;
//!   elsewhere both are literal characters
//! - No groups, no alternation, no counts: `(`, `)`, `|`, `{`, `}`
//!   are refused with the construct named, never silently literal
//!
//! Matching is case-sensitive and unanchored (a hit anywhere in
//! the line counts). Backtracking is fuel-bounded per line: a line
//! that exhausts the budget is skipped and counted, so one
//! pathological tool output cannot fail the whole search.

use std::path::Path;

/// One searchable transcript row: where it journals, who wrote
/// it, and the text as the transcript shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptLine {
    /// Journal sequence: the position `/find` prints.
    pub seq: u64,
    /// `user`, `assistant`, or `tool/<call id>`.
    pub role: String,
    /// Decoded text, provider envelopes stripped.
    pub text: String,
}

/// Collects the searchable transcript: user notes, assistant
/// text, and tool outputs in journal order. Anything else the
/// journal carries is loop bookkeeping, not conversation.
pub fn collect_transcript(
    root: &Path,
    session: &corelib::SessionId,
) -> Result<Vec<TranscriptLine>, String> {
    let mut lines = Vec::new();
    corelib::segments::replay_session_dir(&root.join("segments"), session, |item| {
        let corelib::journal::ReplayItem::Record(record) = item else {
            return true;
        };
        let event = record.event();
        let seq = event.sequence.get();
        match event.kind {
            corelib::EventKind::Message => {
                let text = String::from_utf8_lossy(&event.payload);
                match &event.call {
                    // A message frame with a call id is that
                    // call's output; one without is the
                    // assistant's text (same rule the replay
                    // projection uses).
                    Some(call) => lines.push(TranscriptLine {
                        seq,
                        role: format!("tool/{}", call.as_str()),
                        text: text.into_owned(),
                    }),
                    None => lines.push(TranscriptLine {
                        seq,
                        role: "assistant".to_string(),
                        text: crate::session::strip_provider_envelope(&text),
                    }),
                }
            }
            corelib::EventKind::Custom => {
                let text = String::from_utf8_lossy(&event.payload);
                if let Some(body) = text
                    .strip_prefix(looplib::USER_NOTE_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    lines.push(TranscriptLine {
                        seq,
                        role: "user".to_string(),
                        text: body.to_string(),
                    });
                }
            }
            _ => {}
        }
        true
    })
    .map_err(|error| format!("find replay failed: {error}"))?;
    Ok(lines)
}

/// What one line search came to: a byte span on char boundaries,
/// a miss, or a budget Skip (the line stays unsearched rather
/// than failing the search).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FindResult {
    Hit(usize, usize),
    Miss,
    OverBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quant {
    One,
    Opt,
    Star,
    Plus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Member {
    Char(char),
    Range(char, char),
    Digit,
    Word,
    Space,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Class {
    neg: bool,
    members: Vec<Member>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AtomKind {
    Lit(char),
    Any,
    Class(Class),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Atom {
    kind: AtomKind,
    quant: Quant,
}

/// A compiled subset pattern. See the module docs for the
/// grammar; anything outside it fails closed at compile time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Matcher {
    atoms: Vec<Atom>,
    anchored_start: bool,
    anchored_end: bool,
}

/// Backtracking steps per searched line. Enough for any honest
/// transcript pattern; a line past it is skipped, not failed.
const LINE_FUEL: u64 = 50_000;

/// Excerpt context: characters kept each side of the hit.
const EXCERPT_CONTEXT: usize = 48;

struct OverBudget;

impl Matcher {
    /// Compiles a pattern or names why it cannot. Empty patterns
    /// refuse (there is nothing to find); unsupported constructs
    /// refuse with the construct named.
    pub fn compile(pattern: &str) -> Result<Self, String> {
        if pattern.is_empty() {
            return Err("pattern is empty".to_string());
        }
        let chars: Vec<char> = pattern.chars().collect();
        let mut atoms = Vec::new();
        let mut index = 0;
        let anchored_start = chars.first() == Some(&'^');
        if anchored_start {
            index = 1;
        }
        let mut anchored_end = false;
        while index < chars.len() {
            let char = chars[index];
            // A trailing `$` anchors; anywhere else it is a
            // literal dollar like any other character.
            if char == '$' && index + 1 == chars.len() {
                anchored_end = true;
                break;
            }
            match char {
                '(' | ')' => {
                    return Err(format!(
                        "groups are not supported: remove `{char}` (alternation and grouping are outside the /find subset)"
                    ));
                }
                '|' => {
                    return Err(
                        "alternation is not supported: `|` is outside the /find subset".to_string(),
                    );
                }
                '{' | '}' => {
                    return Err(format!(
                        "repetition counts are not supported: remove `{char}` (use `*`, `+`, `?`)"
                    ));
                }
                _ => {}
            }
            let kind = match char {
                '.' => {
                    index += 1;
                    AtomKind::Any
                }
                '[' => {
                    let (class, next) = parse_class(&chars, index)?;
                    index = next;
                    AtomKind::Class(class)
                }
                '\\' => {
                    let (kind, next) = parse_escape(&chars, index, false)?;
                    index = next;
                    kind
                }
                _ => {
                    index += 1;
                    AtomKind::Lit(char)
                }
            };
            let quant = match chars.get(index) {
                Some('*') => {
                    index += 1;
                    Quant::Star
                }
                Some('+') => {
                    index += 1;
                    Quant::Plus
                }
                Some('?') => {
                    index += 1;
                    Quant::Opt
                }
                _ => Quant::One,
            };
            atoms.push(Atom { kind, quant });
        }
        Ok(Self {
            atoms,
            anchored_start,
            anchored_end,
        })
    }

    /// Searches one line, returning the first hit's byte span.
    pub fn find(&self, line: &str) -> FindResult {
        let chars: Vec<char> = line.chars().collect();
        let mut fuel = LINE_FUEL;
        let starts: Box<dyn Iterator<Item = usize>> = if self.anchored_start {
            Box::new(std::iter::once(0))
        } else {
            Box::new(0..=chars.len())
        };
        for start in starts {
            match self.match_atoms(&chars, start, 0, &mut fuel) {
                Err(OverBudget) => return FindResult::OverBudget,
                Ok(Some(end)) => {
                    if self.anchored_end && end != chars.len() {
                        continue;
                    }
                    return FindResult::Hit(byte_offset(line, start), byte_offset(line, end));
                }
                Ok(None) => {}
            }
        }
        FindResult::Miss
    }

    fn match_atoms(
        &self,
        chars: &[char],
        pos: usize,
        atom: usize,
        fuel: &mut u64,
    ) -> Result<Option<usize>, OverBudget> {
        if *fuel == 0 {
            return Err(OverBudget);
        }
        *fuel -= 1;
        let Some(current) = self.atoms.get(atom) else {
            return Ok(Some(pos));
        };
        match current.quant {
            Quant::One => match match_atom(&current.kind, chars, pos) {
                Some(next) => self.match_atoms(chars, next, atom + 1, fuel),
                None => Ok(None),
            },
            Quant::Opt => {
                // Greedy optional: with first, then without.
                if let Some(next) = match_atom(&current.kind, chars, pos) {
                    if let Some(end) = self.match_atoms(chars, next, atom + 1, fuel)? {
                        return Ok(Some(end));
                    }
                }
                self.match_atoms(chars, pos, atom + 1, fuel)
            }
            Quant::Star | Quant::Plus => {
                // Greedy run, then backtrack from the longest
                // match down. A plus skips the empty run.
                let mut runs = vec![pos];
                let mut at = pos;
                while let Some(next) = match_atom(&current.kind, chars, at) {
                    if next == at {
                        break;
                    }
                    at = next;
                    runs.push(at);
                }
                for run in runs.into_iter().rev() {
                    if current.quant == Quant::Plus && run == pos {
                        continue;
                    }
                    if let Some(end) = self.match_atoms(chars, run, atom + 1, fuel)? {
                        return Ok(Some(end));
                    }
                }
                Ok(None)
            }
        }
    }
}

/// Byte offset of the `char_index`-th char (char boundaries, so
/// slicing the line at a hit span never panics).
fn byte_offset(line: &str, char_index: usize) -> usize {
    line.char_indices()
        .map(|(byte, _)| byte)
        .nth(char_index)
        .unwrap_or(line.len())
}

fn match_atom(kind: &AtomKind, chars: &[char], pos: usize) -> Option<usize> {
    let char = *chars.get(pos)?;
    let hit = match kind {
        AtomKind::Lit(want) => char == *want,
        AtomKind::Any => true,
        AtomKind::Class(class) => {
            let member = class.members.iter().any(|member| match member {
                Member::Char(want) => char == *want,
                Member::Range(low, high) => (*low..=*high).contains(&char),
                Member::Digit => char.is_ascii_digit(),
                Member::Word => char.is_ascii_alphanumeric() || char == '_',
                Member::Space => matches!(char, ' ' | '\t' | '\r'),
            });
            member != class.neg
        }
    };
    hit.then_some(pos + 1)
}

/// Parses `\x` at `index`, returning the atom kind and the next
/// index. Negated classes (`\D`, `\W`, `\S`) are negated
/// one-member classes at the top level; inside `[...]` they
/// refuse, because member-level negation would fight the
/// class-level `^`.
fn parse_escape(chars: &[char], index: usize, in_class: bool) -> Result<(AtomKind, usize), String> {
    let Some(escaped) = chars.get(index + 1) else {
        return Err("pattern ends with a lone backslash".to_string());
    };
    let kind = match escaped {
        'd' => class_of(Member::Digit),
        'w' => class_of(Member::Word),
        's' => class_of(Member::Space),
        'D' | 'W' | 'S' if in_class => {
            return Err(format!(
                "negated escape `\\{escaped}` is not supported inside `[...]`: match the class and negate the bracket instead"
            ));
        }
        'D' => negated_class_of(Member::Digit),
        'W' => negated_class_of(Member::Word),
        'S' => negated_class_of(Member::Space),
        // A plain escaped char is a literal, not a one-member
        // class: the matcher stays flat.
        _ => AtomKind::Lit(*escaped),
    };
    Ok((kind, index + 2))
}

fn class_of(member: Member) -> AtomKind {
    AtomKind::Class(Class {
        neg: false,
        members: vec![member],
    })
}

fn negated_class_of(member: Member) -> AtomKind {
    AtomKind::Class(Class {
        neg: true,
        members: vec![member],
    })
}

fn parse_class(chars: &[char], open: usize) -> Result<(Class, usize), String> {
    let mut index = open + 1;
    let mut neg = false;
    if chars.get(index) == Some(&'^') {
        neg = true;
        index += 1;
    }
    let mut members = Vec::new();
    // A `]` first is a literal, the POSIX rule: `[]a]` holds `]`
    // and `a`.
    if chars.get(index) == Some(&']') {
        members.push(Member::Char(']'));
        index += 1;
    }
    loop {
        let Some(char) = chars.get(index).copied() else {
            return Err("unclosed `[`: add the closing `]`".to_string());
        };
        if char == ']' {
            index += 1;
            break;
        }
        if char == '\\' {
            let (kind, next) = parse_escape(chars, index, true)?;
            match kind {
                // In-class escapes arrive as literals or
                // single-member classes (negated ones refused
                // above); both flatten into the member list.
                // `Any` never escapes (`.` needs no backslash),
                // so the arm below is unreachable belt-and-braces.
                AtomKind::Lit(char) => members.push(Member::Char(char)),
                AtomKind::Class(class) => members.extend(class.members),
                AtomKind::Any => members.push(Member::Char('.')),
            }
            index = next;
            continue;
        }
        // `a-z` is a range; a trailing or doubled `-` is literal.
        if chars.get(index + 1) == Some(&'-') {
            if let Some(high) = chars.get(index + 2).copied() {
                if high != ']' {
                    if char > high {
                        return Err(format!(
                            "reversed range `{char}-{high}`: write the lower bound first"
                        ));
                    }
                    members.push(Member::Range(char, high));
                    index += 3;
                    continue;
                }
            }
        }
        members.push(Member::Char(char));
        index += 1;
    }
    if members.is_empty() {
        return Err("empty `[]`: name a character or range".to_string());
    }
    Ok((Class { neg, members }, index))
}

/// One search hit: journal position, role, the matching line's
/// offset inside its frame, and the match span within the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindHit {
    /// Journal sequence of the frame.
    pub seq: u64,
    /// `user`, `assistant`, or `tool/<call id>`.
    pub role: String,
    /// Zero-based line offset inside the frame's text.
    pub line: usize,
    /// The matching line, whole.
    pub text: String,
    /// Match span as byte offsets into `text`.
    pub start: usize,
    pub end: usize,
}

/// What one search came to: the hits in journal order plus the
/// lines a costly pattern skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchReport {
    pub hits: Vec<FindHit>,
    /// Lines skipped for exhausting the match budget.
    pub skipped: usize,
    /// Transcript lines searched.
    pub searched: usize,
}

/// Searches the transcript: literal substring, or the subset
/// engine when `regex` is set. One hit per matching line (the
/// first span); over-budget lines are skipped and counted, never
/// fatal.
pub fn search(
    transcript: &[TranscriptLine],
    query: &str,
    regex: bool,
) -> Result<SearchReport, String> {
    // An empty literal matches every line at zero width, which is
    // never what the operator asked; the command refuses empties,
    // and the search stays total regardless of caller.
    if query.is_empty() {
        return Ok(SearchReport {
            hits: Vec::new(),
            skipped: 0,
            searched: 0,
        });
    }
    let matcher = if regex {
        Some(Matcher::compile(query)?)
    } else {
        None
    };
    let mut hits = Vec::new();
    let mut skipped = 0usize;
    let mut searched = 0usize;
    for row in transcript {
        for (line_index, line) in row.text.split('\n').enumerate() {
            searched += 1;
            let span = match &matcher {
                None => line.find(query).map(|start| (start, start + query.len())),
                Some(matcher) => match matcher.find(line) {
                    FindResult::Hit(start, end) => Some((start, end)),
                    FindResult::Miss => None,
                    FindResult::OverBudget => {
                        skipped += 1;
                        None
                    }
                },
            };
            if let Some((start, end)) = span {
                hits.push(FindHit {
                    seq: row.seq,
                    role: row.role.clone(),
                    line: line_index,
                    text: line.to_string(),
                    start,
                    end,
                });
            }
        }
    }
    Ok(SearchReport {
        hits,
        skipped,
        searched,
    })
}

/// Strips one leading or trailing `--flag` word from a `/find`
/// tail, returning the rest and whether anything stripped. Word
/// boundaries hold both ends: a mid-phrase `--regex` stays
/// literal, and so does a mid-word one (`foo--regex`). The rest
/// keeps its interior spacing.
pub fn strip_flag<'a>(tail: &'a str, flag: &str) -> (&'a str, bool) {
    if let Some(rest) = tail.strip_prefix(flag) {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            return (rest.trim_start(), true);
        }
    }
    if let Some(rest) = tail.strip_suffix(flag) {
        if rest.is_empty() || rest.ends_with(char::is_whitespace) {
            return (rest.trim_end(), true);
        }
    }
    (tail, false)
}

/// Trims a hit line to an excerpt centered on the match span,
/// with `…` marking cut sides.
pub fn excerpt(line: &str, start_byte: usize, end_byte: usize) -> String {
    let chars: Vec<char> = line.chars().collect();
    let start_char = line[..start_byte.min(line.len())].chars().count();
    let end_char = start_char
        + line[start_byte.min(line.len())..end_byte.min(line.len())]
            .chars()
            .count();
    let from = start_char.saturating_sub(EXCERPT_CONTEXT);
    let to = (end_char + EXCERPT_CONTEXT).min(chars.len());
    let mut out = String::new();
    if from > 0 {
        out.push('…');
    }
    out.extend(chars[from..to].iter());
    if to < chars.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(pattern: &str, line: &str) -> Option<(usize, usize)> {
        match Matcher::compile(pattern).expect("compiles").find(line) {
            FindResult::Hit(start, end) => Some((start, end)),
            FindResult::Miss => None,
            FindResult::OverBudget => panic!("{pattern:?} blew the budget on {line:?}"),
        }
    }

    #[test]
    fn literals_and_anchors() {
        assert_eq!(hit("boreal", "the boreal sea"), Some((4, 10)));
        assert_eq!(hit("boreal", "the Boreal sea"), None);
        assert_eq!(hit("^the", "the boreal"), Some((0, 3)));
        assert_eq!(hit("^boreal", "the boreal"), None);
        assert_eq!(hit("sea$", "the boreal sea"), Some((11, 14)));
        assert_eq!(hit("boreal$", "the boreal sea"), None);
        assert_eq!(hit("^the boreal sea$", "the boreal sea"), Some((0, 14)));
        // Mid-pattern anchors are literal dollars and carets.
        assert_eq!(hit("a$b", "a$b"), Some((0, 3)));
        assert_eq!(hit("a^b", "a^b"), Some((0, 3)));
    }

    #[test]
    fn wildcards_and_quantifiers() {
        assert_eq!(hit("b.real", "boreal"), Some((0, 6)));
        assert_eq!(hit("b.*l", "boreal"), Some((0, 6)));
        assert_eq!(hit("bo?real", "breal"), Some((0, 5)));
        assert_eq!(hit("bo?real", "boreall"), Some((0, 6)));
        assert_eq!(hit("l+", "boreal"), Some((5, 6)));
        assert_eq!(hit("z*", "boreal"), Some((0, 0)));
        // Greedy star backtracks to let the tail match.
        assert_eq!(hit("a.*b", "aXbYb"), Some((0, 5)));
    }

    #[test]
    fn classes_ranges_and_escapes() {
        assert_eq!(hit("[aeiou]+", "boreal"), Some((1, 2)));
        assert_eq!(hit("[^aeiou]+", "boreal"), Some((0, 1)));
        assert_eq!(hit("b[aeiou]r", "boreal"), Some((0, 3)));
        assert_eq!(hit("[a-c]+", "abcxyz"), Some((0, 3)));
        assert_eq!(hit("id-\\d+", "id-42!"), Some((0, 5)));
        assert_eq!(hit("\\w+", "hi there"), Some((0, 2)));
        assert_eq!(hit("a\\.b", "a.b"), Some((0, 3)));
        assert_eq!(hit("a\\.b", "axb"), None);
        assert_eq!(hit("\\\\", "a\\b"), Some((1, 2)));
        assert_eq!(hit("\\D+", "ab12"), Some((0, 2)));
        assert_eq!(hit("[\\d:]+", "12:34"), Some((0, 5)));
    }

    #[test]
    fn unsupported_constructs_refuse_by_name() {
        for (pattern, name) in [
            ("(ab)+", "groups"),
            ("a|b", "alternation"),
            ("a{2}", "repetition"),
            ("a[bc", "unclosed"),
            ("ab\\", "backslash"),
            ("[\\D]", "inside"),
            ("[z-a]", "reversed"),
            ("", "empty"),
        ] {
            let error = Matcher::compile(pattern).expect_err(&format!("{pattern:?} refuses"));
            assert!(
                error.contains(name),
                "{pattern:?} names {name:?}: {error:?}"
            );
        }
    }

    #[test]
    fn flag_strips_at_word_edges_only() {
        assert_eq!(strip_flag("--regex boreal", "--regex"), ("boreal", true));
        assert_eq!(strip_flag("boreal --regex", "--regex"), ("boreal", true));
        assert_eq!(strip_flag("--regex", "--regex"), ("", true));
        // Mid-phrase and mid-word stays literal.
        assert_eq!(
            strip_flag("say --regex loud", "--regex"),
            ("say --regex loud", false)
        );
        assert_eq!(strip_flag("foo--regex", "--regex"), ("foo--regex", false));
        // Interior spacing survives.
        assert_eq!(
            strip_flag("boreal  sea --regex", "--regex"),
            ("boreal  sea", true)
        );
    }

    #[test]
    fn excerpt_centers_and_marks_cuts() {
        let line = "x".repeat(100) + "boreal" + &"y".repeat(100);
        let out = excerpt(&line, 100, 106);
        assert!(out.starts_with('…') && out.ends_with('…'), "{out:?}");
        assert!(out.contains("boreal"), "{out:?}");
        assert_eq!(excerpt("short boreal line", 6, 12), "short boreal line");
    }
}
