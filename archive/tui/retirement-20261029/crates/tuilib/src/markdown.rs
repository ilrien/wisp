//! The markdown subset `docs/design/tui-read-v0.md` specifies, for
//! assistant lines.
//!
//! Bounded markdown, not a parser: one walk over the characters, no
//! nesting, and every unclosed marker rendered literally rather than
//! swallowing the rest of the line. The subset is a *reader* concern —
//! the point is that an answer's headings and code read as such in a
//! terminal, not that a document round-trips.
//!
//! What it is not: HTML, links, tables, nested lists, block quotes
//! deeper than one level, or anything that would need a stack. `_` is
//! never a marker, so `snake_case` survives intact; only `*` italicizes.
//!
//! Two passes, both O(chars), and the second is why: a fence has to be
//! known to pair *within one `ChatLine`* before the first of the pair can
//! be hidden, and that is lookahead no single forward walk can do. Fence
//! pairing is one scan over the lines; interpretation is one scan over the
//! characters. Everything else happens in that single character pass, so
//! the `O(chars)` bound the contract states holds exactly.
//!
//! The allocations are the contract's two — the cleaned string and its
//! runs — plus one vector of fence boundaries that is **empty, and so
//! never allocated**, for text containing no fences. There is no vector
//! of the line's characters: the inline scan advances by byte offsets,
//! which is what keeps a `Vec<char>` per line off a path that runs for
//! every line of every message on every frame.

/// What a run of characters is drawn as. The contract's table is the
/// whole vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Not marked: drawn with the line's own style.
    Plain,
    /// `# text` / `## text` — bold, markers stripped.
    Heading,
    /// `**bold**` — bold.
    Bold,
    /// `*italic*` — italic.
    Italic,
    /// `` `code` `` — distinct colour, contents literal.
    Code,
    /// `[text](url)` — underlined text, the URL kept for the host so
    /// click handling is a separate concern from rendering.
    Link,
    /// The `> ` prefix of a quoted line — dimmed.
    Quote,
}

/// One marked run, as a half-open **char** range into [`Interpreted::text`].
///
/// Char ranges because that is what the wrap pass reports for its rows:
/// a run measured in bytes would split a multi-byte glyph across two
/// styles, or panic outright on a char boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub start: usize,
    pub end: usize,
    pub mark: Mark,
    /// For `Mark::Link`, the source URL exactly as the assistant
    /// wrote it (`https://...`, no resolving). For every other mark
    /// this is `None`. The host decides whether to render it, dim it,
    /// or hand it to a higher layer. Not `Copy` because the URL is
    /// owned text and links are uncommon; runs are vector-stored anyway.
    pub href: Option<String>,
}

/// A line's cleaned text plus the style runs over it.
///
/// `text` is what the reader sees: markers removed, literals kept. The
/// runs index into it. Those two are the entire output, and the only
/// things `interpret` allocates for text with no fences in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interpreted {
    pub text: String,
    pub runs: Vec<Run>,
}

/// The fence triple this subset recognises, and nothing longer.
const FENCE: &str = "```";

/// Interprets one `ChatLine`'s text.
///
/// Callers decide *whether* to call this: user and system lines are never
/// interpreted, because a message that quotes code is not a document to be
/// marked up.
pub fn interpret(text: &str) -> Interpreted {
    let fences = find_fences(text);
    let mut out = String::with_capacity(text.len());
    let mut runs: Vec<Run> = Vec::new();
    // Char index in `out`, tracked as we append: run offsets are char
    // offsets and recomputing them by walking would be a second pass per
    // run, which is O(chars * runs).
    let mut at = 0usize;
    let mut cursor = 0usize;

    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
            at += 1;
        }
        match fences.state(index, &mut cursor, line) {
            Fence::Delimiter => {
                // The markers are hidden, so the row is blank. A blank
                // row costs no characters, which is why it is not pushed
                // as a newline of its own above.
            }
            Fence::Unpaired => {
                // An unpaired fence is literal text, and literal means
                // verbatim: the whole line is emitted without the inline
                // scan. It has to be, because the inline rules would
                // otherwise eat the very markers the contract says to
                // show — three backticks read as an empty code run plus a
                // stray literal one, which rendered the fence as two
                // backticks and silently lost a character.
                push_text(&mut out, &mut at, line);
            }
            Fence::Inside => {
                // Fenced rows are literal: markers inside a fence are
                // text, so `**not bold**` stays those characters.
                push_text(&mut out, &mut at, line);
            }
            Fence::Literal => interpret_line(line, &mut out, &mut at, &mut runs),
        }
    }

    Interpreted { text: out, runs }
}

/// Pairs fences within this `ChatLine`, once.
///
/// Only the *boundaries* are recorded, not a state per line: an answer
/// with no fences allocates nothing here at all, which is what keeps the
/// contract's "no allocation beyond the cleaned string plus style runs"
/// true for the text that has no fences in it. A state-per-line vector
/// would be allocated once per message on every frame, forever, for the
/// common case that needs none of it.
#[derive(Debug, Default)]
struct Fences {
    /// Inclusive line ranges lying between a paired fence's delimiters.
    inside: Vec<(usize, usize)>,
    /// The line of an opener that never closed. There is at most one:
    /// any later fence line would have closed it.
    unpaired: Option<usize>,
}

impl Fences {
    /// Where `index` sits with respect to a fence.
    ///
    /// `cursor` walks `inside` forward only: the line indices arrive in
    /// order and the ranges do not overlap, so every range is examined
    /// once across the whole message.
    fn state(&self, index: usize, cursor: &mut usize, line: &str) -> Fence {
        while self
            .inside
            .get(*cursor)
            .is_some_and(|&(_, end)| end < index)
        {
            *cursor += 1;
        }
        if let Some(&(start, end)) = self.inside.get(*cursor) {
            if index >= start && index <= end {
                return Fence::Inside;
            }
        }
        if self.unpaired == Some(index) {
            return Fence::Unpaired;
        }
        if is_fence_line(line) {
            Fence::Delimiter
        } else {
            Fence::Literal
        }
    }
}

/// Where a line sits with respect to a fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fence {
    /// Ordinary text: interpreted.
    Literal,
    /// A ``` line whose pair was found: its markers are hidden.
    Delimiter,
    /// A ``` line with no partner: emitted verbatim.
    Unpaired,
    /// Between a paired fence's delimiters: literal rows.
    Inside,
}

/// One walk over the lines, pairing fences.
///
/// The lines are re-visited by the main pass rather than collected here:
/// `str::split` is a single walk each time, and a `Vec<&str>` of the
/// lines would be an allocation the contract does not permit.
fn find_fences(text: &str) -> Fences {
    let mut inside = Vec::new();
    let mut open: Option<usize> = None;
    for (index, line) in text.split('\n').enumerate() {
        if !is_fence_line(line) {
            continue;
        }
        match open {
            None => open = Some(index),
            Some(started) => {
                if index > started + 1 {
                    inside.push((started + 1, index - 1));
                }
                open = None;
            }
        }
    }
    // An unpaired opener is `Unpaired` — verbatim, delimiters and all —
    // because the contract says an unclosed fence is literal text. That
    // is also what keeps fence state out of the windowed renderer:
    // pairing never reaches past one `ChatLine`.
    Fences {
        inside,
        unpaired: open,
    }
}

/// A line whose first non-space characters are the fence triple.
fn is_fence_line(line: &str) -> bool {
    line.trim_start().starts_with(FENCE)
}

/// One ordinary line: its block prefix, then the inline scan.
fn interpret_line(line: &str, out: &mut String, at: &mut usize, runs: &mut Vec<Run>) {
    // `# ` / `## ` heading. Bold for the whole line, markers stripped, and
    // not scanned again for inline markers: the contract says a heading is
    // a bold line, and nesting is not in the subset.
    for hashes in ["## ", "# "] {
        if let Some(rest) = line.strip_prefix(hashes) {
            let start = *at;
            push_text(out, at, rest);
            runs.push(Run {
                href: None,
                start,
                end: *at,
                mark: Mark::Heading,
            });
            return;
        }
    }
    // `> ` quote: the prefix itself is the dimmed run, and the rest is
    // ordinary text that may still carry inline markers.
    if let Some(rest) = line.strip_prefix("> ") {
        let start = *at;
        push_text(out, at, "> ");
        runs.push(Run {
            href: None,
            start,
            end: *at,
            mark: Mark::Quote,
        });
        interpret_inline(rest, out, at, runs);
        return;
    }
    // `- ` bullet: the marker is kept, so only the rest is scanned.
    if let Some(rest) = line.strip_prefix("- ") {
        push_text(out, at, "- ");
        interpret_inline(rest, out, at, runs);
        return;
    }
    interpret_inline(line, out, at, runs);
}

/// The inline scan: one pass over the line's characters.
///
/// Every marker is either closed on this line or emitted literally. A
/// marker that never closes advances by the marker itself, so the rest of
/// the line is still scanned — that is the "never swallows the line" half
/// of the rule, and it is why the failure path does not `return`.
fn interpret_inline(line: &str, out: &mut String, at: &mut usize, runs: &mut Vec<Run>) {
    // The scan walks byte offsets rather than collecting the line's
    // characters: every step below advances by a whole char, and a
    // `Vec<char>` per line would be an allocation the contract does not
    // permit — on every line of every message, on every frame.
    let mut cursor = 0usize;
    while cursor < line.len() {
        // Every closer below is ASCII, so every arm lands on a char
        // boundary and this `None` arm is unreachable today — but a
        // future multi-byte closer must degrade to U+FFFD, not panic
        // on the slice. A cursor that somehow sits mid-char emits
        // one replacement char per byte and steps on.
        let tail = match line.get(cursor..) {
            Some(tail) => tail,
            None => {
                out.push('\u{FFFD}');
                *at += 1;
                cursor += 1;
                continue;
            }
        };
        let Some(character) = tail.chars().next() else {
            break;
        };
        match character {
            // `[text](url)` link. The text is rendered underlined; the
            // url is stored verbatim on the run for the host to decide
            // whether click handling, telemetry, or redacting will land.
            // The opening `[` must not be inside a backtick code run, so
            // the scan runs before the code arm below — which is the same
            // order the inline markers are checked in, and the right one:
            // a code run's contents are literal, so `[` inside `` `…` ``
            // never opens a link. An unclosed `[` or `(` is a literal.
            '[' => match parse_link(line, cursor) {
                Some((text, href, end)) => {
                    let start = *at;
                    push_text(out, at, text);
                    runs.push(Run {
                        href: Some(href),
                        start,
                        end: *at,
                        mark: Mark::Link,
                    });
                    cursor = end;
                }
                None => {
                    push_char(out, at, '[');
                    cursor += 1;
                }
            },
            // A code run's contents are literal: whatever markers are in
            // there are characters, which is the other half of the rule.
            '`' => match find_from(line, cursor + 1, '`') {
                Some(close) => {
                    let start = *at;
                    push_text(out, at, &line[cursor + 1..close]);
                    runs.push(Run {
                        href: None,
                        start,
                        end: *at,
                        mark: Mark::Code,
                    });
                    cursor = close + 1;
                }
                None => {
                    push_char(out, at, '`');
                    cursor += 1;
                }
            },
            // Requiring the pair is what stops `**bold` from matching the
            // `*` of a later `*italic*` and turning half the line bold.
            '*' if line[cursor..].starts_with("**") => {
                let body = cursor + 2;
                match line[body..].find("**") {
                    Some(offset) => {
                        let close = body + offset;
                        let start = *at;
                        push_text(out, at, &line[body..close]);
                        runs.push(Run {
                            href: None,
                            start,
                            end: *at,
                            mark: Mark::Bold,
                        });
                        cursor = close + 2;
                    }
                    None => {
                        push_text(out, at, "**");
                        cursor += 2;
                    }
                }
            }
            '*' => match find_from(line, cursor + 1, '*') {
                Some(close) => {
                    let start = *at;
                    push_text(out, at, &line[cursor + 1..close]);
                    runs.push(Run {
                        href: None,
                        start,
                        end: *at,
                        mark: Mark::Italic,
                    });
                    cursor = close + 1;
                }
                None => {
                    push_char(out, at, '*');
                    cursor += 1;
                }
            },
            // `_` is never a marker, so it falls through to the literal
            // arm with no special case anywhere in this function.
            character => {
                push_char(out, at, character);
                cursor += character.len_utf8();
            }
        }
    }
}

/// The byte offset of the first `needle` at or after `from`.
///
/// Every needle here is ASCII, so the offset `str::find` returns is a
/// byte offset that is also a char boundary, and `from` is one because
/// `cursor` only ever advances by a whole char.
fn find_from(line: &str, from: usize, needle: char) -> Option<usize> {
    line[from..].find(needle).map(|offset| from + offset)
}

/// `[text](url)` at `cursor`. Returns the inner `text` (a slice into
/// `line`), the URL (owned so the run's lifetime outlives the
/// interpreter), and the byte offset past the closing `)`. None
/// means "not a link", and the caller pushes the `[` as a literal
/// and continues scanning — the same contract the other unclosed
/// markers keep.
///
/// The bounds the parser enforces: both brackets must be on the same
/// line (no multi-line links), the URL may not contain whitespace
/// or an unmatched `)`, and an empty text or empty URL is not a
/// link either. Anything that would have to invent a character to
/// satisfy the form is a literal.
fn parse_link(line: &str, cursor: usize) -> Option<(&str, String, usize)> {
    let bytes = line.as_bytes();
    let close_text = find_from(line, cursor + 1, ']')?;
    if close_text == cursor + 1 {
        return None;
    }
    let after = close_text + 1;
    // The `(` between text and url is required. We don't allow the
    // user to skip it (some markdown dialects do) because a link
    // without one is a typo: a leading `(` would be in the URL,
    // a missing one a literal — pick the louder failure.
    if bytes.get(after) != Some(&b'(') {
        return None;
    }
    let url_start = after + 1;
    // The closing `)` is the *last* `)` on the line after the text, so
    // a URL may contain parens (real ones do: wikipedia, RFCs, search
    // queries). The single-line rule is what makes that well-defined:
    // a real multi-line link would need bracket-paren balancing, which
    // is not in the subset.
    let close_url = line[url_start..]
        .rfind(')')
        .map(|offset| url_start + offset)?;
    if close_url == url_start {
        return None;
    }
    // The url is the bytes between `(` and the last `)`. A whitespace
    // byte or a `<` (which is sometimes used to delimit a URL in
    // markdown) is a hard stop — the link is malformed and the caller
    // renders the whole thing literally.
    let url_bytes = &bytes[url_start..close_url];
    if url_bytes
        .iter()
        .any(|b| b.is_ascii_whitespace() || *b == b'<')
    {
        return None;
    }
    let text = &line[cursor + 1..close_text];
    let url = std::str::from_utf8(url_bytes).ok()?.to_string();
    Some((text, url, close_url + 1))
}

fn push_text(out: &mut String, at: &mut usize, text: &str) {
    for character in text.chars() {
        push_char(out, at, character);
    }
}

fn push_char(out: &mut String, at: &mut usize, character: char) {
    out.push(character);
    *at += 1;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> String {
        interpret(text).text
    }

    fn marks(text: &str) -> Vec<Mark> {
        let parsed = interpret(text);
        parsed.runs.iter().map(|run| run.mark).collect()
    }

    /// The substring a run covers, so a fixture asserts *which characters
    /// were marked* and not merely that some run exists.
    fn covered(text: &str) -> Vec<(Mark, String)> {
        let parsed = interpret(text);
        let chars: Vec<char> = parsed.text.chars().collect();
        parsed
            .runs
            .iter()
            .map(|run| {
                (
                    run.mark,
                    chars[run.start..run.end].iter().collect::<String>(),
                )
            })
            .collect()
    }

    /// Every table row, each asserted through the production parser.
    #[test]
    fn every_row_of_the_contract_table() {
        // `# text`, `## text` at line start -> bold heading, stripped.
        assert_eq!(plain("# Title"), "Title");
        assert_eq!(marks("# Title"), vec![Mark::Heading]);
        assert_eq!(
            covered("# Title"),
            vec![(Mark::Heading, "Title".to_string())]
        );
        assert_eq!(plain("## Two"), "Two");
        assert_eq!(marks("## Two"), vec![Mark::Heading]);

        // `**bold**` -> bold run.
        assert_eq!(plain("say **loud** now"), "say loud now");
        assert_eq!(
            covered("say **loud** now"),
            vec![(Mark::Bold, "loud".to_string())]
        );

        // `*italic*` -> italic run.
        assert_eq!(plain("a *b* c"), "a b c");
        assert_eq!(covered("a *b* c"), vec![(Mark::Italic, "b".to_string())]);

        // `` `code` `` -> code run, contents literal.
        assert_eq!(plain("run `cargo test` now"), "run cargo test now");
        assert_eq!(
            covered("run `cargo test` now"),
            vec![(Mark::Code, "cargo test".to_string())]
        );

        // `- item` at line start -> bullet row, marker KEPT.
        assert_eq!(plain("- first"), "- first");
        assert_eq!(marks("- first"), vec![], "a bullet marks nothing");

        // `> quote` at line start -> dimmed prefix run.
        assert_eq!(plain("> quoted"), "> quoted");
        assert_eq!(covered("> quoted"), vec![(Mark::Quote, "> ".to_string())]);

        // `[text](url)` -> link run, url kept verbatim on the run.
        let parsed = interpret("see [docs](https://example.com/runbook) here");
        assert_eq!(parsed.text, "see docs here");
        assert_eq!(
            parsed
                .runs
                .iter()
                .map(|run| (
                    run.mark,
                    parsed.text[run.start..run.end].to_string(),
                    run.href.as_deref()
                ))
                .collect::<Vec<_>>(),
            vec![(
                Mark::Link,
                "docs".to_string(),
                Some("https://example.com/runbook")
            )]
        );
    }

    /// A fence hides its markers and makes the rows between literal.
    #[test]
    fn fences_hide_their_markers_and_their_rows_are_literal() {
        let parsed = interpret("before\n```rust\nlet **x** = 1;\n```\nafter");
        assert_eq!(parsed.text, "before\n\nlet **x** = 1;\n\nafter");
        assert!(
            parsed.runs.is_empty(),
            "nothing inside a fence is marked, and the fence markers are gone: {:?}",
            parsed.runs
        );
        assert!(
            !parsed.text.contains("```"),
            "a paired fence shows no markers"
        );
    }

    /// An unclosed fence is literal text — the contract's explicit bound
    /// that keeps fence state inside one `ChatLine`.
    ///
    /// "Literal" is asserted as *verbatim*: all three backticks are still
    /// there. An earlier version let the unpaired line fall through to the
    /// inline scan, where the code rule read ``` ``` ``` as an empty code
    /// run plus one stray literal backtick, so the fence rendered as two
    /// backticks and a character vanished. The lines *after* it are
    /// ordinary lines — an unpaired fence opened no region, so there is
    /// nothing for them to be literal with respect to.
    #[test]
    fn an_unclosed_fence_is_literal() {
        let parsed = interpret("```\n**still bold**");
        assert_eq!(
            parsed.text, "```\nstill bold",
            "the unpaired fence shows all three of its backticks"
        );
        assert_eq!(
            covered("```\n**still bold**"),
            vec![(Mark::Bold, "still bold".to_string())],
            "a line after an unpaired fence is an ordinary line again"
        );
    }

    /// Every unclosed marker renders literally and never swallows the line.
    #[test]
    fn every_unclosed_marker_is_literal() {
        for (source, expected) in [
            ("**never closed", "**never closed"),
            ("*never closed", "*never closed"),
            ("`never closed", "`never closed"),
            ("a **b c", "a **b c"),
            ("x *y z", "x *y z"),
            ("q `r s", "q `r s"),
        ] {
            let parsed = interpret(source);
            assert_eq!(parsed.text, expected, "{source:?} must render literally");
            assert!(
                parsed.runs.is_empty(),
                "{source:?} must not produce a run: {:?}",
                parsed.runs
            );
        }
    }

    /// `_` is never a marker: `snake_case` survives, and `_x_` does not
    /// italicize.
    #[test]
    fn underscore_is_always_literal() {
        assert_eq!(
            plain("call snake_case_name now"),
            "call snake_case_name now"
        );
        assert_eq!(marks("call snake_case_name now"), vec![]);
        assert_eq!(plain("_not italic_"), "_not italic_");
        assert_eq!(marks("_not italic_"), vec![]);
        assert_eq!(plain("__bold__ stays"), "__bold__ stays");
        assert_eq!(marks("__bold__ stays"), vec![]);
    }

    /// Markers inside a code run are characters, not markers.
    #[test]
    fn code_contents_are_literal() {
        let parsed = interpret("`**not bold**`");
        assert_eq!(parsed.text, "**not bold**");
        assert_eq!(
            covered("`**not bold**`"),
            vec![(Mark::Code, "**not bold**".to_string())]
        );
        assert_eq!(interpret("`*a*`").text, "*a*");
    }

    /// Run offsets are **char** offsets, which is what the wrap pass
    /// reports. A byte offset would split a multi-byte glyph across two
    /// styles; this is the fixture that would catch it.
    #[test]
    fn runs_are_measured_in_characters_not_bytes() {
        let parsed = interpret("héllo **wörld** — ok");
        let chars: Vec<char> = parsed.text.chars().collect();
        for run in &parsed.runs {
            assert_eq!(
                chars[run.start..run.end].iter().collect::<String>(),
                if run.mark == Mark::Bold {
                    "wörld".to_string()
                } else {
                    String::new()
                },
                "a run must slice on char boundaries"
            );
        }
        assert_eq!(parsed.text, "héllo wörld — ok");
    }

    /// Empty and degenerate input still yields something drawable.
    #[test]
    fn degenerate_lines_are_stable() {
        for source in ["", "**", "**`", "`*", "****", "#", "# ", "-", ">"] {
            let parsed = interpret(source);
            assert!(
                parsed.runs.iter().all(|run| run.start <= run.end),
                "{source:?} produced an inverted run"
            );
            assert!(
                parsed
                    .runs
                    .iter()
                    .all(|run| { parsed.text.chars().count() >= run.end }),
                "{source:?} produced a run past the end of the text"
            );
        }
    }

    /// Multi-byte chars wedged against every closing marker stay
    /// stable: no panic, no inverted run, no run past the text. The
    /// cursor-advance invariant (`line.get(cursor..)`) only ever sees
    /// boundaries on these inputs, but they are the exact class that
    /// would break it if a future closer ever landed mid-char.
    #[test]
    fn multibyte_against_every_closer_is_stable() {
        for source in [
            "é**bold**é",
            "**bé**",
            "**é**",
            "é*italic*é",
            "*é*",
            "é`code`é",
            "`é`",
            "é[text](http://x)é",
            "[é](http://x)",
            "[text](http://é)",
            "é**",
            "**é",
            "é`",
            "`é",
            "é*",
            "*é",
            "é[unclosed",
            "[unclosedé",
        ] {
            let parsed = interpret(source);
            assert!(
                parsed.runs.iter().all(|run| run.start <= run.end),
                "{source:?} produced an inverted run"
            );
            assert!(
                parsed
                    .runs
                    .iter()
                    .all(|run| { parsed.text.chars().count() >= run.end }),
                "{source:?} produced a run past the end of the text"
            );
        }
    }

    /// Runs never overlap and are in order, so a row can be styled by
    /// walking them once.
    #[test]
    fn runs_are_ordered_and_disjoint() {
        let parsed = interpret("# H\n\ntext **b** and *i* and `c`\n- item **x**");
        let mut previous_end = 0usize;
        for run in &parsed.runs {
            assert!(
                run.start >= previous_end,
                "runs must be ordered and disjoint: {:?}",
                parsed.runs
            );
            previous_end = run.end;
        }
    }
}
