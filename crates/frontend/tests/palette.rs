//! Palette filtering: the projection `/help` and the interactive palette
//! share. Commands are built directly and the query is typed through
//! `handle_key`, the real input path, since the query is not settable.
use frontend::view::{CommandPalette, InputKey, PaletteCommand};

fn command(name: &str, summary: &str, category: &str) -> PaletteCommand {
    PaletteCommand {
        name: name.to_string(),
        aliases: &[],
        argument_hint: String::new(),
        summary: summary.to_string(),
        category: category.to_string(),
        surface: "session".to_string(),
        trust: "builtin".to_string(),
        destructive: false,
    }
}

fn typed(palette: &mut CommandPalette, query: &str) -> Vec<String> {
    palette.open();
    for character in query.chars() {
        palette.handle_key(InputKey::Char(character));
    }
    palette
        .filtered()
        .iter()
        .map(|command| command.name.clone())
        .collect()
}

/// The palette filter's rules had no fixture: `filtered` was called from
/// no test anywhere in the workspace, and the query reaches it only
/// through `handle_key`.
///
/// The precedence rule is the one with teeth. "An exact command-name
/// token wins before substring matching, so `/trust never` cannot drift
/// to a row merely because another row mentions trust in its summary" —
/// the failure is a row that merely *mentions* the word outranking the
/// command actually named, and Enter then dispatches somewhere the
/// operator did not ask for. The fixture builds exactly that decoy, in
/// the same `trust/policy` category as the real command, so the
/// category match cannot be what separates them.
///
/// The tail of an exact command is reserved for arguments.
#[test]
fn palette_filter_is_case_insensitive_and_an_exact_name_outranks_a_mention() {
    let mut palette = CommandPalette::new(vec![
        command("trust", "show or set project trust", "trust/policy"),
        command("policy", "show or set tool approval policy", "trust/policy"),
        // The decoy: its summary mentions trust, and it shares the
        // category of the real command.
        command("always", "trust a project permanently", "trust/policy"),
    ]);

    // An empty query is the whole catalog.
    assert_eq!(
        typed(&mut palette, "").len(),
        3,
        "an empty query lists every command"
    );

    // Case-insensitive, and the exact name outranks the two rows that
    // merely mention trust.
    assert_eq!(
        typed(&mut palette, "TRUST"),
        vec!["trust".to_string()],
        "case-insensitive, and an exact name beats a summary mention"
    );
    assert_eq!(
        typed(&mut palette, "trust"),
        vec!["trust".to_string()],
        "the lowercase spelling filters identically"
    );

    // An exact command keeps its argument tail.
    assert_eq!(
        typed(&mut palette, "trust never"),
        vec!["trust".to_string()],
        "a second token narrows nothing: the first token selects"
    );

    // With no exact match, substring matching spans name, summary, and
    // category, so a word appearing only in a summary still finds its
    // row rather than silently matching nothing.
    assert_eq!(
        typed(&mut palette, "permanently"),
        vec!["always".to_string()],
        "a summary-only match is found"
    );
    assert_eq!(
        typed(&mut palette, "approval"),
        vec!["policy".to_string()],
        "and so is a match on a different word"
    );

    // No match yields no rows, which is what lets the host resolver
    // produce the stable unknown error rather than the palette
    // dispatching a guess.
    palette.open();
    for character in "zzzz".chars() {
        palette.handle_key(InputKey::Char(character));
    }
    assert!(
        palette.filtered().is_empty(),
        "a no-match query yields no rows instead of a default selection"
    );
    assert!(
        palette.selected().is_none(),
        "and nothing is selected, so Enter cannot dispatch a guess"
    );
}

/// Enter's three branches are the palette's contract with the resolver,
/// and none of them had a fixture — the only palette coverage filtered
/// rows.
///
/// The branch that matters is *which* line reaches `ChatSession`. The
/// typed name matching the selected row preserves the whole tail;
/// anything else canonicalizes to the selected name. Collapsing either
/// one into the other is silent and wrong in opposite directions: always
/// preserving sends `/pol` to the resolver, which then reports an
/// unknown command for something the operator had actually highlighted;
/// always canonicalizing silently drops the arguments the operator
/// typed, so `/policy always` runs `/policy` with no argument.
///
/// The no-match branch is what keeps the stable unknown error reachable:
/// with no row selected the typed line is passed through untouched
/// rather than being replaced by a default, so the host resolver — not
/// the palette — decides it is unknown.
///
/// Wrapping is checked with a two-row projection and four presses: a
/// clamping implementation stops on the last row and selects `beta`,
/// while wrapping returns to `alpha`. Two rows rather than three so the
/// count of presses distinguishes the two implementations exactly.
#[test]
fn enter_preserves_or_canonicalizes_by_whats_typed_and_selection_wraps() {
    use frontend::view::PaletteAction;
    let cmd = |name: &str| command(name, "", "");
    let build = || CommandPalette::new(vec![cmd("alpha"), cmd("beta"), command("policy", "", "")]);

    let opened = |query: &str| {
        let mut palette = build();
        palette.open();
        for character in query.chars() {
            palette.handle_key(InputKey::Char(character));
        }
        palette
    };

    // The typed name is the selected name: the whole tail survives.
    let mut palette = opened("policy ask");
    assert_eq!(
        palette.selected().map(|c| c.name.clone()),
        Some("policy".to_string())
    );
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::Dispatch(line) => assert_eq!(
            line, "/policy ask",
            "an exact name keeps every argument the operator typed"
        ),
        other => panic!("expected a dispatch, got {other:?}"),
    }

    // The typed name is only a prefix of the selection: canonicalize.
    let mut palette = opened("pol");
    assert_eq!(
        palette.selected().map(|c| c.name.clone()),
        Some("policy".to_string())
    );
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::Dispatch(line) => assert_eq!(
            line, "/policy",
            "a partial name is canonicalized to the selection rather than \\
             sent to the resolver as an unknown command"
        ),
        other => panic!("expected a dispatch, got {other:?}"),
    }

    // No match: the typed line reaches the resolver untouched.
    let mut palette = opened("zzzz");
    assert!(
        palette.selected().is_none(),
        "nothing matches, so nothing is selected"
    );
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::Dispatch(line) => assert_eq!(
            line, "/zzzz",
            "a no-match query still dispatches, so the host resolver \\
             produces the stable unknown error instead of silence"
        ),
        other => panic!("expected a dispatch, got {other:?}"),
    }

    // With no rows, the command palette can still open help.
    let mut palette = CommandPalette::default();
    palette.open();
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::Dispatch(line) => assert_eq!(line, "/help", "an empty query is help"),
        other => panic!("expected a dispatch, got {other:?}"),
    }

    // Wrapping: two rows, four presses. Clamping would land on `beta`.
    let mut palette = opened("a");
    assert_eq!(palette.filtered().len(), 2, "the query narrows to two rows");
    for _ in 0..4 {
        palette.handle_key(InputKey::Down);
    }
    assert_eq!(
        palette.selected().map(|c| c.name.clone()),
        Some("alpha".to_string()),
        "Down wraps rather than sticking on the last row"
    );
    for _ in 0..1 {
        palette.handle_key(InputKey::Up);
    }
    assert_eq!(
        palette.selected().map(|c| c.name.clone()),
        Some("beta".to_string()),
        "and Up wraps the other way"
    );

    // Editing the query resets the selection to the first row, so a
    // narrowed projection never keeps a selection that points past it.
    let mut palette = opened("a");
    palette.handle_key(InputKey::Down);
    assert_eq!(palette.selected_index(), 1, "the selection moved down");
    palette.handle_key(InputKey::Char('l'));
    assert_eq!(
        palette.selected_index(),
        0,
        "typing resets the selection to the first row"
    );
    palette.handle_key(InputKey::Backspace);
    assert_eq!(palette.selected_index(), 0, "and so does editing it back");
}

/// A closed palette must swallow every key, and opening must clear it.
///
/// The gate is one line at the top of `handle_key` and nothing exercised
/// it: every fixture in this file opened the palette first. That line is
/// what stops a hidden palette accumulating a query nobody can see and
/// dispatching it on the next Enter — a closed palette that still
/// consumed characters would edit an invisible buffer, and the line an
/// operator typed into their composer would come back as a command.
///
/// `Escape` and reopening are the two halves of the same claim: Escape
/// clears and dispatches nothing, and reopening does not resurrect what
/// was typed before. Together they mean a palette is always either
/// closed-and-inert or open-and-empty, with no third state carrying
/// stale text into the next use.
#[test]
fn a_closed_palette_swallows_keys_and_opening_clears_what_was_there() {
    use frontend::view::PaletteAction;
    let mut palette = CommandPalette::new(vec![command("alpha", "", ""), command("beta", "", "")]);
    assert!(!palette.is_open(), "a palette is closed by default");

    // Every key is ignored while closed, so nothing accumulates.
    for key in [
        InputKey::Char('a'),
        InputKey::Char('l'),
        InputKey::Backspace,
        InputKey::Up,
        InputKey::Down,
    ] {
        assert_eq!(
            palette.handle_key(key),
            PaletteAction::Ignored,
            "{key:?} is ignored by a closed palette"
        );
    }
    assert!(
        palette.query().is_empty(),
        "and nothing was typed into the hidden query: {:?}",
        palette.query()
    );

    // Enter on a closed palette dispatches nothing at all — not even
    // the default help line, which is what an open empty palette sends.
    assert_eq!(
        palette.handle_key(InputKey::Enter),
        PaletteAction::Ignored,
        "Enter on a closed palette is ignored rather than dispatching help"
    );

    // Open, type, and select — so there is state that could be stale. A
    // query matching one row would leave nothing to move the selection
    // off, so the palette holds two rows that share a prefix.
    palette.open();
    for character in "al".chars() {
        palette.handle_key(InputKey::Char(character));
    }
    palette.handle_key(InputKey::Down);
    assert_eq!(palette.query(), "al", "the query is live while open");
    assert_eq!(palette.filtered().len(), 1, "only alpha matches");
    assert_eq!(palette.selected_index(), 0, "so Down has nowhere to go");

    // Escape clears and dispatches nothing.
    assert_eq!(palette.handle_key(InputKey::Esc), PaletteAction::Close);
    assert!(!palette.is_open(), "Escape closes the palette");
    assert!(
        palette.query().is_empty(),
        "and clears the query rather than keeping it for next time"
    );
    assert_eq!(
        palette.selected_index(),
        0,
        "and resets the selection to the first row"
    );

    // Reopening starts empty rather than resurrecting the old query.
    palette.open();
    assert!(
        palette.query().is_empty(),
        "opening clears the query: {:?}",
        palette.query()
    );
    assert_eq!(
        palette.selected_index(),
        0,
        "and the selection starts at the first row"
    );
    // Keys work again once it is open, which is the other half of the
    // gate being an `open` check rather than a one-way latch.
    palette.handle_key(InputKey::Char('b'));
    assert_eq!(palette.query(), "b", "an open palette accepts keys again");
}

/// `render_unified_diff` is a public formatter with a 200-line bound, a
/// fixed context width, a common-prefix/suffix scan, and a truncation
/// marker — and no test called it. Its two production call sites are the
/// `/edit` preview paths, and the grep hits for its truncation marker sit
/// in that production code rather than in any fixture, so both the bound
/// and the marker were unasserted.
///
/// The bound matters because this text goes into an approval prompt and
/// into the transcript: an unbounded diff is an unbounded approval
/// surface. The context width is the other half — it decides how much
/// unchanged material frames the change, and a wrong value either hides
/// the edit or drowns it.
///
/// There is also a unit mismatch worth pinning rather than papering
/// over: this renderer truncates in **lines**, and the CLI appends a
/// second marker of its own in **bytes** on top. So a truncated diff can
/// carry both notices, and they are not the same limit.
#[test]
fn the_unified_diff_is_bounded_and_frames_the_change() {
    use frontend::view::render_unified_diff;

    // Identical inputs are reported as no change rather than as a diff
    // with every line marked, which is what an empty prefix and suffix
    // would otherwise produce.
    let unchanged = render_unified_diff("a.txt", "one\ntwo\n", "one\ntwo\n");
    assert_eq!(
        unchanged, "(no changes)",
        "identical inputs report no change rather than a whole-file diff"
    );

    // A single changed line in the middle: the common head and tail are
    // detected, and the hunk header reports the changed span, not the
    // whole file.
    let body = "line1\nline2\nline3\nline4\nline5\n";
    let edited = body.replace("line3", "line3-changed");
    let diff = render_unified_diff("b.txt", body, &edited);
    assert!(
        diff.starts_with("--- b.txt\n+++ b.txt\n@@ "),
        "the diff is a unified header naming the file: {diff:.60}"
    );
    assert!(
        diff.contains("-line3\n") && diff.contains("+line3-changed\n"),
        "and the changed line appears as a removal and an addition: {diff}"
    );
    assert!(
        !diff.contains("-line1\n-"),
        "and the unchanged head is not marked as removed: {diff}"
    );

    // The bound. A diff with far more changed lines than the cap is cut
    // to the cap and says so, so a reader is never left with a silently
    // partial hunk.
    let long_before = (0..400)
        .map(|n| format!("old-{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let long_after = (0..400)
        .map(|n| format!("new-{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let big = render_unified_diff("big.txt", &long_before, &long_after);
    let body_lines = big
        .lines()
        .skip_while(|line| !line.starts_with("@@ "))
        .skip(1)
        .filter(|line| line.starts_with('-') || line.starts_with('+') || line.starts_with(' '))
        .count();
    assert!(
        body_lines <= 200,
        "the diff body is bounded at 200 lines, got {body_lines}"
    );
    assert!(
        big.contains("[…diff truncated at 200 lines]"),
        "and a bounded diff says so in a line count: {big:.80}"
    );
    // The marker is about lines, which is this renderer's unit; the CLI
    // appends its own byte notice on top, and the two are not the same
    // limit.
    assert!(
        !big.contains("bytes]"),
        "this renderer's marker counts lines, not bytes"
    );
}

/// `/undo` is documented as "reverts the view to before the last user
/// line" — view-only, with the journal left as the append-only truth. The
/// primitive behind it, `undo_last_exchange`, had no test of its own: the
/// one end-to-end `/undo` fixture uses a *single* exchange, so the
/// boundary that matters was never exercised.
///
/// That boundary is an index. `rposition` finds the last user line and
/// `truncate` cuts there, so a wrong index is invisible with one exchange
/// and visible with several: one line short and a dangling assistant
/// reply survives with no question to answer it; one line long and an
/// earlier exchange is destroyed with it. Both look like a working undo
/// in a single-turn session, which is why the one-exchange fixture
/// passed through all of this.
///
/// The view-only half is asserted too, and it is cheap: reverting changes
/// the view's lines and nothing else, so the text is read back from the
/// view rather than inferred from a diff report.
#[test]
fn undo_removes_only_the_last_exchange() {
    use frontend::view::ChatView;

    let mut view = ChatView::new();
    // Three exchanges, each a user line followed by an assistant reply.
    for n in 1..=3 {
        view.push_user(&format!("question-{n}"));
        view.begin_assistant();
        view.append_chunk(&format!("answer-{n}"));
    }
    assert_eq!(view.lines().len(), 6, "the fixture built three exchanges");

    // Undo takes the last one and stops there.
    assert!(
        view.undo_last_exchange(),
        "an undo with history reports work done"
    );
    assert_eq!(view.lines().len(), 4, "exactly one exchange is removed");
    let texts: Vec<&str> = view.lines().iter().map(|line| line.text.as_str()).collect();
    assert_eq!(
        texts,
        vec!["question-1", "answer-1", "question-2", "answer-2",],
        "the last exchange is gone and every earlier one is intact, in order"
    );

    // A second undo takes the one before it, so the primitive really is
    // "the last" rather than "whatever happened to be cut".
    assert!(view.undo_last_exchange());
    assert_eq!(
        view.lines().len(),
        2,
        "a second undo removes the previous exchange, not nothing and not two"
    );
    assert_eq!(
        view.lines()[0].text,
        "question-1",
        "the first exchange remains"
    );

    // Undoing past the beginning is refused rather than truncating to zero
    // silently: the caller uses the return to explain, so a false here
    // would claim work it did not do.
    assert!(view.undo_last_exchange());
    assert!(view.lines().is_empty(), "only the first exchange was left");
    assert!(
        !view.undo_last_exchange(),
        "and with no user line left, undo reports there was nothing to do"
    );
    // A system line is not an exchange: it is not a user line, so it must
    // not become the cut point. This is what the `rposition` on
    // `Role::User` exists for, and a naive "cut at the last line" would
    // delete a system banner instead of the exchange above it.
    let mut view = ChatView::new();
    view.push_system("a banner");
    view.push_user("question");
    view.begin_assistant();
    view.append_chunk("answer");
    assert!(view.undo_last_exchange());
    assert_eq!(
        view.lines().len(),
        1,
        "the banner survives; the cut is at the user line, not the last line"
    );
    assert_eq!(view.lines()[0].text, "a banner");
}

/// The hunk carries exactly **3 lines of context** on each side.
///
/// The design note says the renderer emits a single hunk with "`---`/
/// `+++`/`@@` headers, 3 lines of context", and the sibling fixture pins
/// the header shape and the 200-line bound. The context *radius* was
/// never asserted: that fixture changes line 3 of a five-line file, where
/// any radius from 2 upward shows the same single line plus the rest.
/// Nothing noticed that the constant moved, or that `@@`'s counts — which
/// are derived from it — moved with it.
///
/// The radius is what makes the diff readable rather than a whole-file
/// wall, so it is worth pinning from both sides: the full three lines
/// around a change in the middle of a long file, and fewer at the edges,
/// because a file whose change is on line two has no line one to show.
#[test]
fn the_hunk_carries_exactly_three_lines_of_context() {
    use frontend::view::render_unified_diff;

    let numbered = |lines: usize| -> String {
        (1..=lines)
            .map(|n| format!("line{n}"))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n"
    };
    let body = |diff: &str| -> Vec<String> {
        diff.lines()
            .skip_while(|line| !line.starts_with("@@ "))
            .skip(1)
            .map(str::to_string)
            .collect()
    };

    // A change in the middle of a twelve-line file: three unchanged lines
    // above it, three below, and nothing else.
    let before = numbered(12);
    let after = before.replace("line7", "line7-changed");
    let diff = render_unified_diff("c.txt", &before, &after);
    let hunk = body(&diff);
    let shown: Vec<String> = hunk
        .iter()
        .filter(|line| line.starts_with(' ') || line.starts_with('-') || line.starts_with('+'))
        .cloned()
        .collect();
    let expected: Vec<String> = ["line4", "line5", "line6"]
        .iter()
        .map(|line| format!(" {line}"))
        .chain([
            "-line7".to_string(),
            "+line7-changed".to_string(),
            " line8".to_string(),
            " line9".to_string(),
            " line10".to_string(),
        ])
        .collect();
    assert_eq!(
        shown, expected,
        "three lines of context either side of the change, and no more"
    );
    // The header's counts are derived from the radius, so they are part of
    // the same claim: the hunk spans lines 4..10, which is seven lines.
    assert!(
        diff.contains("@@ -4,7 +4,7 @@"),
        "and the header reports the span the context produced: {}",
        diff.lines().nth(2).unwrap_or("<no header>")
    );

    // At the edge there is nothing to show, and the radius is capped by
    // what exists rather than padded.
    let before = numbered(12);
    let after = before.replace("line2", "line2-changed");
    let diff = render_unified_diff("d.txt", &before, &after);
    let shown: Vec<String> = body(&diff)
        .iter()
        .filter(|line| line.starts_with(' '))
        .cloned()
        .collect();
    assert_eq!(
        shown,
        vec![
            " line1".to_string(),
            " line3".to_string(),
            " line4".to_string(),
            " line5".to_string()
        ],
        "a change on line two shows one line above it and three below: \\
         the radius is capped by what exists"
    );

    // And a change on the *last* line is the mirror image, which is what
    // makes the first case's asymmetry meaningful rather than a typo.
    let before = numbered(12);
    let after = before.replace("line12", "line12-changed");
    let diff = render_unified_diff("e.txt", &before, &after);
    let shown: Vec<String> = body(&diff)
        .iter()
        .filter(|line| line.starts_with(' '))
        .cloned()
        .collect();
    assert_eq!(
        shown,
        vec![
            " line9".to_string(),
            " line10".to_string(),
            " line11".to_string()
        ],
        "a change on the last line shows three above and none below"
    );
}

/// A pure insertion or deletion renders a hunk with an **empty side**,
/// and its `@@` counts differ — which is the shape `/diff` reads when it
/// reports "both sides' counts".
///
/// The sibling fixture only changes a line's *content*, so both sides of
/// its hunk always have a line in them. A one-sided hunk is the shape an
/// `/edit` produces whenever the new text is a different length from the
/// old — appending a line, or removing one — and it is the case where the
/// two counts in the header differ, so an off-by-one in either is
/// invisible to everything in the suite today. `@@ -1,3 +1,4 @@` for an
/// appended line is the whole content of the claim.
///
/// The adjacent case is the sharp one: appending a line makes the common
/// prefix the entire old file, so a guard that tested only the old side
/// would report "(no changes)" for a file that did change.
#[test]
fn a_one_sided_hunk_reports_its_two_counts_and_is_not_no_change() {
    use frontend::view::render_unified_diff;

    let changed = |diff: &str| -> Vec<String> {
        diff.lines()
            .skip_while(|line| !line.starts_with("@@ "))
            .skip(1)
            .map(str::to_string)
            .collect()
    };

    // --- a pure insertion: three lines in context, one added -------
    let before = "a\nb\nc\n";
    let after = "a\nb\nc\nd\n";
    let diff = render_unified_diff("i.txt", before, after);
    assert_eq!(
        diff.lines().nth(2),
        Some("@@ -1,3 +1,4 @@"),
        "the header counts both sides, and they differ by the added line"
    );
    let hunk = changed(&diff);
    assert_eq!(
        hunk,
        vec![
            " a".to_string(),
            " b".to_string(),
            " c".to_string(),
            "+d".to_string()
        ],
        "the added line is the only change, with the whole old file as \\
         context — the prefix is the entire old side, so there is nothing \\
         to remove"
    );
    assert!(
        !hunk.iter().any(|line| line.starts_with('-')),
        "and nothing is marked as removed"
    );

    // --- a pure deletion: the mirror, and the counts move the other way
    let before = "a\nb\nc\nd\ne\n";
    let after = "a\nb\nd\ne\n";
    let diff = render_unified_diff("d.txt", before, after);
    assert_eq!(
        diff.lines().nth(2),
        Some("@@ -1,5 +1,4 @@"),
        "a deleted line makes the old side longer, not the new one"
    );
    let hunk = changed(&diff);
    assert_eq!(
        hunk,
        vec![
            " a".to_string(),
            " b".to_string(),
            "-c".to_string(),
            " d".to_string(),
            " e".to_string()
        ],
        "and nothing is marked as added"
    );

    // --- an append is not "no changes" ------------------------------
    // The guard that produces "(no changes)" compares the common prefix
    // with both sides' lengths; for an append the prefix *is* the whole
    // old file, so testing only the old side would call a changed file
    // unchanged. The `assert_ne!` below is the assertion written for that
    // mutation, though in practice it fires one line earlier — a broken
    // guard makes this diff literally "(no changes)", so the header-count
    // assertion above catches it first. Kept because it states the claim
    // on its own terms rather than as a side effect.
    assert_ne!(
        render_unified_diff("i.txt", before, after),
        "(no changes)",
        "an appended line is a change"
    );
    assert_eq!(
        render_unified_diff("same.txt", before, before),
        "(no changes)",
        "while identical inputs stay a no-change report"
    );

    // --- and the counts track the real side lengths, not one of them -
    // A copy-paste slip that sized both counts from `new_lines` would be
    // invisible on every content change (where the sides are equal) and
    // wrong on exactly these.
    let before = "x\ny\nz\n";
    let after = "x\ny\nz\n1\n2\n";
    let diff = render_unified_diff("g.txt", before, after);
    assert_eq!(
        diff.lines().nth(2),
        Some("@@ -1,3 +1,5 @@"),
        "two appended lines: the new side is five, the old side three"
    );
}

/// The status line is dense: absent fields are absent, not empty, and the
/// live pair rides at the end on one separator — rightmost, the way pi
/// puts the model at the right edge of its footer.
///
/// The platform doc says "trust, loadout, provider, policy, and phase
/// remain visible in one dense status line", and `StatusSnapshot::line`
/// is what puts them there — it renders the page, feeds both web
/// projections, and backs `/status`. **No fixture called it.** Every
/// status assertion in the tree reads the fields off the snapshot, so the
/// rendering was untested: dropping the empty-field filter would emit
/// `provider= model= trust=off` into all four surfaces and nothing would
/// fail, which is the opposite of dense.
///
/// The order is part of the claim too. It names a *sequence*, and a
/// reordered field list reads as a different line to anything scraping
/// it, so the fixture pins the rendered string rather than the set.
#[test]
fn the_status_line_is_dense_and_puts_the_live_pair_last() {
    use frontend::view::StatusSnapshot;

    let full = StatusSnapshot {
        loadout: "default".to_string(),
        provider: "mock-chat".to_string(),
        model: "small".to_string(),
        trust: "workspace".to_string(),
        policy: "ask".to_string(),
        phase: "idle".to_string(),
        status: "running".to_string(),
        hints: "press ? for help".to_string(),
        ..StatusSnapshot::default()
    };
    assert_eq!(
        full.line(),
        "loadout default · trust workspace · policy ask · idle running · \
         press ? for help · mock-chat/small",
        "every field present, in the documented order, with the live pair
         rightmost behind the hints — the model is the last thing dropped"
    );

    // Absent fields are absent, not rendered as empty pairs — the
    // property that makes the line dense.
    let partial = StatusSnapshot {
        provider: String::new(),
        model: String::new(),
        phase: String::new(),
        hints: String::new(),
        ..full.clone()
    };
    let line = partial.line();
    assert_eq!(
        line, "loadout default · trust workspace · policy ask · running",
        "the empty fields leave no label behind"
    );
    assert!(
        !line.contains("mock-chat") && !line.contains("small") && !line.contains("idle"),
        "and no dangling value at all: {line}"
    );

    // Hints with nothing to hang them on must not leave a leading
    // separator: the guard is `if !line.is_empty()` before the `" · "`,
    // and that is the easy half to drop.
    let hints_only = StatusSnapshot {
        loadout: String::new(),
        provider: String::new(),
        model: String::new(),
        trust: String::new(),
        policy: String::new(),
        phase: String::new(),
        status: String::new(),
        hints: "no loadout resolved".to_string(),
        ..StatusSnapshot::default()
    };
    assert_eq!(
        hints_only.line(),
        "no loadout resolved",
        "hints alone are the line, with no separator in front of them"
    );
    assert!(
        !hints_only.line().starts_with(' '),
        "and no leading space from a separator that had nothing before it"
    );
}

/// The narrow-terminal half of the density rule: the on-screen strip
/// fits its width by dropping whole fields — the live pair last, so
/// the model an operator is about to talk to is the last thing to go —
/// so a small terminal loses detail, never mid-word clips.
/// `line()` keeps the full wording for `/status`, logs, and export,
/// where no width exists; `line_fit` is only the bottom row.
#[test]
fn the_status_line_fits_narrow_terminals_by_dropping_fields() {
    use frontend::view::StatusSnapshot;

    let fresh = StatusSnapshot {
        loadout: "coding".to_string(),
        provider: "echo".to_string(),
        model: "local".to_string(),
        trust: "undecided".to_string(),
        policy: "allow+destructive-ask".to_string(),
        phase: "startup".to_string(),
        status: "ready".to_string(),
        hints: "/help · y/n approvals".to_string(),
        ..StatusSnapshot::default()
    };
    // The cap is the priority subset (model, policy, trust) — the
    // same three fields at any width, with the live pair rightmost.
    // `line_fit(200)` is no longer the full line: loadout, phase,
    // and hints live on `/status` and the first paint, never on the
    // strip, so a wide terminal cannot grow the strip into a wall.
    let cap = "trust undecided · policy allow+destructive-ask · echo/local";
    assert_eq!(
        fresh.line_fit(200),
        cap,
        "wide terminal: the cap is the cap, nothing wider"
    );
    assert_eq!(
        fresh.line_fit(80),
        cap,
        "80 columns: the cap is the cap, the cap fits"
    );
    assert_eq!(fresh.line_fit(60), cap, "60 columns: the cap still fits");
    // The cap is 61 chars. At 50, trust drops first; at 30, only
    // the pair survives.
    assert_eq!(
        fresh.line_fit(50),
        "policy allow+destructive-ask · echo/local",
        "trust drops first inside the cap"
    );
    assert_eq!(
        fresh.line_fit(30),
        "echo/local",
        "policy and trust drop, the pair is the lone survivor"
    );
    assert_eq!(
        fresh.line_fit(5),
        "echo/local",
        "identity outranks brevity: the lone survivor prints whole"
    );
    assert_eq!(
        StatusSnapshot::default().line_fit(80),
        "",
        "empty in, empty out"
    );
}

/// The library half of the palette rule, and the keyboard priority that
/// sits beside it.
///
/// "Typing `/` in an ordinary composer opens the palette. A pending tool
/// approval owns the keyboard first, so `/` and other keys cannot leak
/// into palette filtering while an operator must answer `y` or `n`." The
/// rule is implemented twice — here and in the terminal session — and
/// until this turn only the terminal copy had a fixture, so this half of
/// the document had no evidence at all behind it.
///
/// The priority half is the one worth pinning, and it is not implied by
/// the trigger: with a permission pending, a keystroke must go to *neither*
/// the palette nor the composer. Both would be wrong — the palette would
/// filter the command the operator is being asked to approve, and the
/// composer would build a line nobody is going to submit.
#[test]
fn a_slash_opens_the_palette_only_when_no_approval_owns_the_keyboard() {
    use frontend::view::{InputKey, SessionView};

    let mut view = SessionView::new();
    assert!(!view.palette_is_open(), "the palette starts closed");

    // An empty composer: the slash opens the palette and is not text.
    view.handle_key(InputKey::Char('/'));
    assert!(
        view.palette_is_open(),
        "an empty composer opens the palette on a slash"
    );
    assert_eq!(view.input(), "", "and the slash is not also composer text");

    // A pending approval owns the keyboard first.
    view.close_palette();
    view.show_permission("tool/shell", "run ls", true, true);
    assert!(
        view.permission().is_some(),
        "an approval is pending, so the operator must answer y or n"
    );
    view.handle_key(InputKey::Char('/'));
    assert!(
        !view.palette_is_open(),
        "a slash cannot open the palette while an approval is pending: it \\
         would filter the command being approved"
    );
    assert_eq!(
        view.input(),
        "",
        "and it does not reach the composer either: nobody can submit a line \\
         until the approval is answered"
    );

    // Every other key is equally inert while the approval is pending.
    for key in [InputKey::Char('a'), InputKey::Enter, InputKey::Up] {
        view.handle_key(key);
        assert!(
            !view.palette_is_open() && view.input().is_empty(),
            "no key reaches the palette or the composer while an approval \\
             is pending"
        );
    }

    // Once the approval is cleared the trigger applies again, so the
    // palette is a consequence of an empty composer and nothing else.
    view.clear_permission();
    view.handle_key(InputKey::Char('/'));
    assert!(
        view.palette_is_open(),
        "clearing the approval hands the keyboard back, and the trigger \\
         applies again"
    );
}

/// One navigation case: the key, the view it acts on, and what the
/// view is expected to say afterwards.
struct NavigationCase {
    what: &'static str,
    draft: &'static str,
    from: u16,
    /// Every key pressed in order, so a chord is one case.
    keys: Vec<InputKey>,
    scroll: u16,
    draft_after: &'static str,
    redraw: bool,
}

/// The read contract's keys, each with the action it takes and the
/// redraw answer it gives (`tui-read-v0.md`, Navigation).
///
/// Both halves matter. The action is what the operator sees; the redraw
/// answer is what the driver spends a frame on, and a key that changed
/// nothing must say so rather than redraw forever.
/// How far this fixture's history reaches back, in rows.
///
/// The view cannot wrap text, so the driver measures the history with
/// the renderer's own engine and tells the view the result; `Home` is
/// that number of rows up, not a request only the renderer could
/// interpret. A table that left it unset would be asserting that `Home`
/// is a number the view invented.
const HISTORY_ROWS: u16 = 24;

fn navigation_case(case: NavigationCase) {
    let mut view = frontend::view::SessionView::new();
    view.set_viewport_height(10);
    view.push_user("the first question");
    view.push_user("the second question");
    view.begin_assistant();
    view.append_chunk("an answer with more than one row of history");
    view.set_max_scroll(HISTORY_ROWS);
    view.scroll_up(case.from);
    if !case.draft.is_empty() {
        for character in case.draft.chars() {
            view.insert_char(character);
        }
    }
    let mut redraw = false;
    for key in case.keys {
        // The last key's answer is the one the driver acts on.
        redraw = view.handle_key(key);
    }
    assert_eq!(
        view.scroll_offset(),
        case.scroll,
        "{}: scroll offset",
        case.what
    );
    assert_eq!(view.input(), case.draft_after, "{}: draft", case.what);
    assert_eq!(
        redraw, case.redraw,
        "{}: redraw answer (scroll {} from {})",
        case.what, case.scroll, case.from
    );
}

#[test]
fn every_contract_key_maps_to_a_view_action_and_a_redraw_answer() {
    let cases = [
        NavigationCase {
            // T05: `Up` is the history-browse key, not a transcript
            // scroll. With no history the call is a no-op: the
            // scroll offset is unchanged, the draft is unchanged,
            // and the redraw is false because nothing visible
            // moved. The transcript still scrolls through the
            // `kk`/`jj`/`gg`/`GG` vim arm, PageUp/PageDown,
            // Home/End, and the wheel.
            what: "Up is history-recall, not a transcript scroll",
            draft: "",
            from: 0,
            keys: vec![InputKey::Up],
            scroll: 0,
            draft_after: "",
            redraw: false,
        },
        NavigationCase {
            what: "k is the same gesture",
            draft: "",
            from: 4,
            keys: vec![InputKey::Char('k'), InputKey::Char('k')],
            scroll: 5,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "Down is history-recall, not a transcript scroll",
            draft: "",
            from: 4,
            keys: vec![InputKey::Down],
            scroll: 4,
            draft_after: "",
            redraw: false,
        },
        NavigationCase {
            what: "j is the same gesture",
            draft: "",
            from: 1,
            keys: vec![InputKey::Char('j'), InputKey::Char('j')],
            scroll: 0,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "PageUp moves a whole viewport",
            draft: "",
            from: 0,
            keys: vec![InputKey::PageUp],
            scroll: 10,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "PageDown moves a whole viewport back",
            draft: "",
            from: 10,
            keys: vec![InputKey::PageDown],
            scroll: 0,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "Home goes to the top of the history",
            draft: "",
            from: 3,
            keys: vec![InputKey::Home],
            scroll: HISTORY_ROWS,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "g goes to the top of the history",
            draft: "",
            from: 3,
            keys: vec![InputKey::Char('g'), InputKey::Char('g')],
            scroll: HISTORY_ROWS,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "End re-sticks to the newest output",
            draft: "",
            from: 7,
            keys: vec![InputKey::End],
            scroll: 0,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "G re-sticks to the newest output",
            draft: "",
            from: 7,
            keys: vec![InputKey::Char('G'), InputKey::Char('G')],
            scroll: 0,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "a navigation letter types once the composer has text",
            draft: "run",
            from: 0,
            keys: vec![InputKey::Char('k')],
            scroll: 0,
            draft_after: "runk",
            redraw: true,
        },
        NavigationCase {
            what: "g types too, so the word is typable",
            draft: "run",
            from: 2,
            keys: vec![InputKey::Char('g')],
            scroll: 2,
            draft_after: "rung",
            redraw: true,
        },
        NavigationCase {
            // T05: `Down` from the top of the transcript used to
            // scroll one row; now it is the history-recall key, so
            // it is a no-op when no history exists.
            what: "Down from the top is no-op without history",
            draft: "",
            from: HISTORY_ROWS,
            keys: vec![InputKey::Down],
            scroll: HISTORY_ROWS,
            draft_after: "",
            redraw: false,
        },
        NavigationCase {
            what: "PageDown from the top is a viewport down",
            draft: "",
            from: HISTORY_ROWS,
            keys: vec![InputKey::PageDown],
            scroll: HISTORY_ROWS - 10,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "j from the top is one row down too",
            draft: "",
            from: HISTORY_ROWS,
            keys: vec![InputKey::Char('j'), InputKey::Char('j')],
            scroll: HISTORY_ROWS - 1,
            draft_after: "",
            redraw: true,
        },
        NavigationCase {
            what: "Up at the top changes nothing",
            draft: "",
            from: HISTORY_ROWS,
            keys: vec![InputKey::Up],
            scroll: HISTORY_ROWS,
            draft_after: "",
            redraw: false,
        },
        NavigationCase {
            what: "PageUp at the top changes nothing",
            draft: "",
            from: HISTORY_ROWS,
            keys: vec![InputKey::PageUp],
            scroll: HISTORY_ROWS,
            draft_after: "",
            redraw: false,
        },
        NavigationCase {
            what: "Down at the newest row changes nothing",
            draft: "",
            from: 0,
            keys: vec![InputKey::Down],
            scroll: 0,
            draft_after: "",
            redraw: false,
        },
        NavigationCase {
            what: "End with nothing scrolled changes nothing",
            draft: "",
            from: 0,
            keys: vec![InputKey::End],
            scroll: 0,
            draft_after: "",
            redraw: false,
        },
        NavigationCase {
            what: "Esc is not a navigation key",
            draft: "run",
            from: 1,
            keys: vec![InputKey::Esc],
            scroll: 1,
            draft_after: "run",
            redraw: false,
        },
        NavigationCase {
            what: "Enter is the session's to submit, not the view's",
            draft: "run",
            from: 1,
            keys: vec![InputKey::Enter],
            scroll: 1,
            draft_after: "run",
            redraw: false,
        },
        NavigationCase {
            // T05: `Shift+Enter` is the composer's own newline. It
            // types a line break at the caret, it never submits, and
            // it never scrolls the transcript — the draft grows, so
            // the frame has to be redrawn.
            what: "Shift+Enter is a newline, not a submit",
            draft: "run",
            from: 1,
            keys: vec![InputKey::ShiftEnter],
            scroll: 1,
            draft_after: "run\n",
            redraw: true,
        },
        NavigationCase {
            // T05: the newline lands at the caret, not at the end:
            // `Left` from the end, Shift+Enter, then the rest is
            // typed after the break. A newline that always appended
            // would split a draft the operator did not choose to
            // split — here the break is between the `u` and the `n`,
            // which is where the caret was left. And the `X` lands
            // where the caret is, right after the break (F1): typing
            // that always appended would put it after the `n`
            // instead, resurrecting the end-of-draft lie for the
            // very keystroke the case is about.
            what: "a newline lands at the caret, not the end",
            draft: "run",
            from: 0,
            keys: vec![InputKey::Left, InputKey::ShiftEnter, InputKey::Char('X')],
            scroll: 0,
            draft_after: "ru\nXn",
            redraw: true,
        },
        NavigationCase {
            what: "Ctrl-C leaves, which is the session's answer",
            draft: "run",
            from: 1,
            keys: vec![InputKey::ControlC],
            scroll: 1,
            draft_after: "run",
            redraw: false,
        },
        NavigationCase {
            what: "Ctrl-D is the same",
            draft: "run",
            from: 1,
            keys: vec![InputKey::ControlD],
            scroll: 1,
            draft_after: "run",
            redraw: false,
        },
    ];
    for case in cases {
        navigation_case(case);
    }
}

/// A key with no view action is a no-op, not a surprise. Two kinds: an
/// ordinary letter is text (a redraw, but never a gesture), and a key
/// the surface does not name changes nothing and says so.
/// A navigation letter is also the first letter of a word, and a word
/// has to be typable.
///
/// vim tells a gesture from text with modes; this surface has one
/// keyboard, so a gesture has to be repeated (`gg` is the top, `kk` a row
/// up). A letter that is not repeated was text all along, and it lands in
/// the draft in full — with the letter that disarmed it.
#[test]
fn a_navigation_letter_is_typed_when_the_word_turns_out_to_need_it() {
    let mut view = frontend::view::SessionView::new();
    view.set_viewport_height(10);
    view.set_max_scroll(HISTORY_ROWS);
    view.push_user("first question");
    view.push_user("second question");

    // "git status", typed from an empty composer one character at a
    // time: the `g` arms, the `i` proves it was a word.
    for (index, character) in "git status".chars().enumerate() {
        let redraw = view.handle_key(InputKey::Char(character));
        assert_eq!(
            view.input(),
            &"git status"[..=index],
            "after {index} characters: {character:?} must not be swallowed"
        );
        assert_eq!(view.scroll_offset(), 0, "typing never scrolls");
        assert!(redraw, "and every character needs a frame");
    }

    // The same for the other claimed letters, as words.
    for word in ["kill the port", "just once", "Go north"] {
        let mut view = frontend::view::SessionView::new();
        view.set_viewport_height(10);
        view.set_max_scroll(HISTORY_ROWS);
        view.push_user("first question");
        for character in word.chars() {
            view.handle_key(InputKey::Char(character));
        }
        assert_eq!(view.input(), word, "{word:?} is typable from empty");
        assert_eq!(view.scroll_offset(), 0, "{word:?} scrolled nothing");
    }

    // The first press is typed, so the operator sees it; the repeat
    // takes it back and moves the view.
    let mut view = frontend::view::SessionView::new();
    view.set_viewport_height(10);
    view.set_max_scroll(HISTORY_ROWS);
    view.push_user("first question");
    assert!(
        view.handle_key(InputKey::Char('k')),
        "the first `k` is text the operator can see"
    );
    assert_eq!(view.input(), "k", "so it appears in the composer at once");
    assert!(
        view.handle_key(InputKey::Char('k')),
        "and the repeat is the row up, which does need a frame"
    );
    assert_eq!(view.scroll_offset(), 1, "one row up");
    assert_eq!(view.input(), "", "with the letter handed back");

    // A gesture abandoned by a navigation key is text, not a jump: the
    // operator typed a letter and then wanted the view. Under T05
    // `Up` is the history-browse key, so the repeat gesture is
    // now `g` then `g` (the same key twice), not `g` then `Up`.
    view.handle_key(InputKey::Char('g'));
    assert_eq!(view.input(), "g", "typed");
    view.handle_key(InputKey::Char('g'));
    assert_eq!(view.scroll_offset(), HISTORY_ROWS, "and the view moved");
    assert_eq!(view.input(), "", "the letter is handed back");
    view.stick_to_bottom();
    view.backspace();
    view.handle_key(InputKey::Char('g'));
    view.handle_key(InputKey::Char('g'));
    assert_eq!(
        view.scroll_offset(),
        HISTORY_ROWS,
        "a fresh `gg` still reaches the top"
    );
}

/// A submitted word does not arm the next word's first letter.
///
/// The arming letter belongs to the draft a submit drains. Carried over,
/// it takes back the first `k` of "kill" as if it were a repeat — the
/// row scrolls and the composer is left with "ill", with no keypress to
/// explain it.
#[test]
fn a_submitted_letter_does_not_arm_the_next_word() {
    let mut view = frontend::view::SessionView::new();
    view.set_viewport_height(10);
    view.set_max_scroll(HISTORY_ROWS);
    view.push_user("first question");
    view.push_system("first answer");

    view.handle_key(InputKey::Char('k'));
    assert_eq!(view.input(), "k", "the arming letter is visible");
    assert_eq!(view.take_input(), "k", "and is submitted");
    assert_eq!(view.input(), "", "leaving an empty composer");

    // "keep" opens with the armed letter, which is where a carried-over
    // arm would steal it.
    for character in "keep".chars() {
        assert!(
            view.handle_key(InputKey::Char(character)),
            "typing after a submit is text and needs a frame"
        );
    }
    assert_eq!(
        view.input(),
        "keep",
        "the first letter of the next word is a letter, not a repeat"
    );
    assert_eq!(view.scroll_offset(), 0, "and nothing scrolled");

    // The caret belongs to the drained draft too: left where it was, the
    // first character of the next word would land at the same index as
    // before, and the redraw answer — which is what the driver spends a
    // frame on — would have nothing to compare.
    let mut caret = frontend::view::SessionView::new();
    for character in "abc".chars() {
        caret.handle_key(InputKey::Char(character));
    }
    assert_eq!(caret.take_input(), "abc", "submitted");
    assert!(caret.input().is_empty(), "an empty composer");
    assert!(
        caret.handle_key(InputKey::Char('x')),
        "and typing into it is a change the answer must see"
    );
    assert_eq!(caret.input(), "x");
}

#[test]
fn an_unmapped_key_changes_nothing_and_says_so() {
    let mut view = frontend::view::SessionView::new();
    view.set_viewport_height(10);
    view.set_max_scroll(HISTORY_ROWS);
    view.scroll_up(2);
    assert!(
        view.handle_key(InputKey::Char('z')),
        "an ordinary letter in an empty composer is text, and text needs a frame"
    );
    assert_eq!(view.input(), "z", "and it lands in the draft");
    assert_eq!(
        view.scroll_offset(),
        2,
        "without scrolling: a letter the contract does not claim is not a gesture"
    );

    // With the palette up, the navigation keys mean nothing to it, and
    // the view says "no frame" rather than redrawing an unchanged one.
    view.open_palette();
    for key in [
        InputKey::PageUp,
        InputKey::PageDown,
        InputKey::Home,
        InputKey::End,
        InputKey::ControlC,
        InputKey::ControlD,
    ] {
        assert_eq!(
            view.handle_palette_key(key),
            frontend::view::PaletteAction::Ignored,
            "the palette ignores {key:?} rather than inventing a meaning"
        );
        assert!(
            !view.handle_key(key),
            "{key:?} through the view is a no-op, not a redraw"
        );
        assert!(view.palette_is_open(), "and the palette stays open");
        assert_eq!(view.scroll_offset(), 2, "with the transcript where it was");
    }
}

/// New output wins over scrollback: a reply that lands while the
/// operator is reading history puts them back at the newest row.
#[test]
fn arriving_output_re_sticks_the_transcript() {
    let mut view = frontend::view::SessionView::new();
    view.set_viewport_height(10);
    view.set_max_scroll(HISTORY_ROWS);
    view.push_user("first");
    view.scroll_to_top();
    assert!(view.is_scrolled(), "the operator is reading back");
    view.append_chunk("an answer arrives");
    assert!(
        !view.is_scrolled(),
        "and the answer pulls the window back to it"
    );
    assert_eq!(view.scroll_offset(), 0);

    view.scroll_up(4);
    view.push_user("another question");
    assert_eq!(view.scroll_offset(), 0, "a new line re-sticks too");
}

/// A page is a viewport tall, and a zero-height viewport still moves
/// rather than making the key a dead press.
#[test]
fn a_page_is_the_viewport_and_never_zero() {
    let mut view = frontend::view::SessionView::new();
    view.set_viewport_height(24);
    view.set_max_scroll(40);
    view.push_user("first");
    view.handle_key(InputKey::PageUp);
    assert_eq!(view.scroll_offset(), 24);
    view.set_viewport_height(0);
    view.stick_to_bottom();
    view.handle_key(InputKey::PageUp);
    assert_eq!(view.scroll_offset(), 1, "a page is at least one row");
    assert_eq!(view.viewport_height(), 0);
}

/// A key that changes what is on screen must say so.
///
/// `handle_key` returns "the frame changed", and every caller uses that
/// answer to decide whether to redraw. The `/` on an empty composer moves
/// the draft's length not at all — it takes the keystroke instead of
/// inserting it — so nothing about the composer changed, and the answer
/// used to be "no change". That was consistent with a surface that drew
/// no palette, where there was nothing new to draw. Once the terminal
/// surface renders the palette it occupies most of the screen, and the
/// honest answer became "changed": the operator pressed `/` and saw
/// nothing happen until some unrelated key happened to force a redraw.
///
/// The rule is general, so the fixture is stated generally: the palette's
/// open state is part of what "the view changed" means, and this pins the
/// keystroke that depends on it.
#[test]
fn opening_the_palette_reports_a_frame_change() {
    let mut view = frontend::view::SessionView::new();

    // A slash on an empty composer opens the palette and takes the key,
    // so the composer is untouched — and the frame is not.
    assert!(!view.palette_is_open(), "the palette starts closed");
    assert_eq!(view.input(), "", "and the composer starts empty");
    assert!(
        view.handle_key(InputKey::Char('/')),
        "a `/` that opens the palette changed the frame, so the surface \
         must redraw: without this the palette appears to do nothing"
    );
    assert!(view.palette_is_open(), "the palette is open");
    assert_eq!(view.input(), "", "and the keystroke was not composer text");

    // The same key on a non-empty composer is text, and already reported
    // a change — the rule does not double-count or regress it.
    let mut typed = frontend::view::SessionView::new();
    typed.handle_key(InputKey::Char('g'));
    typed.handle_key(InputKey::Char('i'));
    assert!(
        typed.handle_key(InputKey::Char('/')),
        "a slash after text is composer text, which changes the draft"
    );
    assert_eq!(typed.input(), "gi/", "and it lands in the draft");
    assert!(
        !typed.palette_is_open(),
        "without opening the palette: `/` after text is part of a path"
    );
}

/// The model picker is a search box and a typed-id box: when the
/// operator types an id that is not in the cached catalog, Enter
/// dispatches `/model <id>` so the session can switch anyway. The
/// session rejects unknown ids when a non-empty catalog exists, so
/// the picker is the safe surface; the local echo smoke provider
/// proves this is the path a fresh session actually needs.
#[test]
fn model_picker_dispatches_a_typed_id_when_no_row_matches() {
    use frontend::view::{InputKey, PaletteAction, PaletteCommand};
    let mut palette = frontend::view::CommandPalette::new(vec![PaletteCommand::new(
        "smoke-model",
        "current",
        "loopback",
        "loopback",
        "model",
        "cached",
        false,
    )]);
    palette.open_models(palette.commands().to_vec());
    for character in "gpt-5".chars() {
        palette.handle_key(InputKey::Char(character));
    }
    assert!(
        palette.selected().is_none(),
        "the typed id does not match the only catalog row"
    );
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::Dispatch(line) => assert_eq!(
            line, "/model gpt-5",
            "a typed id in the model picker dispatches as /model <id>: \
             the session decides what to do with it"
        ),
        other => panic!("expected a dispatch, got {other:?}"),
    }
}

/// A typed id that matches a catalog row still dispatches that row
/// (no surprise regression): the selection wins when one exists.
#[test]
fn model_picker_dispatches_a_selected_row_even_with_a_query() {
    use frontend::view::{InputKey, PaletteAction, PaletteCommand};
    let mut palette = frontend::view::CommandPalette::new(vec![
        PaletteCommand::new("alpha", "current", "mock", "mock", "model", "cached", false),
        PaletteCommand::new("beta", "", "mock", "mock", "model", "cached", false),
    ]);
    palette.open_models(palette.commands().to_vec());
    palette.handle_key(InputKey::Down); // select beta
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::Dispatch(line) => assert_eq!(
            line, "/model mock beta",
            "the selected catalog row dispatches with its provider, so a \
             row on another provider switches providers too"
        ),
        other => panic!("expected a dispatch, got {other:?}"),
    }
}

/// The picker dispatch is case-insensitive against the row name, so
/// the typed `M1` matches the `m1` catalog row under the caret — not
/// the live-provider bare-id form, which would silently switch
/// providers.
#[test]
fn model_picker_dispatch_matches_row_name_case_insensitively() {
    use frontend::view::{InputKey, PaletteAction, PaletteCommand};
    let mut palette = frontend::view::CommandPalette::new(vec![PaletteCommand::new(
        "m1", "current", "mock", "mock", "model", "cached", false,
    )]);
    palette.open_models(palette.commands().to_vec());
    for c in "M1".chars() {
        palette.handle_key(InputKey::Char(c));
    }
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::Dispatch(line) => assert_eq!(
            line, "/model mock m1",
            "uppercase types match the row's lowercase name, dispatching \
             that row's provider: {line:?}"
        ),
        other => panic!("expected a dispatch, got {other:?}"),
    }
}

/// A provider picker routes Enter to SelectProvider, never to a slash
/// dispatch: provider names are not slash commands and must not reach
/// the registry. A filter matching nothing is Updated, not a dispatch.
#[test]
fn provider_picker_selects_by_name_never_dispatches() {
    use frontend::view::{InputKey, PaletteAction, PaletteCommand};
    let mut palette = frontend::view::CommandPalette::new(vec![
        PaletteCommand::new(
            "openai",
            "needs login",
            "https://api.openai.com/v1",
            "openai",
            "provider",
            "known",
            false,
        ),
        PaletteCommand::new(
            "ollama",
            "needs login",
            "http://localhost:11434/v1",
            "ollama",
            "provider",
            "known",
            false,
        ),
    ]);
    palette.open_providers(palette.commands().to_vec());
    assert!(palette.is_provider_picker());
    assert!(palette.is_model_picker(), "providers reuse the model modal");
    for c in "ollama".chars() {
        palette.handle_key(InputKey::Char(c));
    }
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::SelectProvider(name) => assert_eq!(name, "ollama"),
        other => panic!("expected a provider selection, got {other:?}"),
    }
    assert!(!palette.is_open(), "the picker closes on select");
}

/// A model picker is not a provider picker and vice versa: the render
/// chrome branches on the distinction, so the predicate must be exact.
#[test]
fn provider_predicate_distinguishes_model_rows() {
    use frontend::view::{InputKey, PaletteAction, PaletteCommand};
    let mut palette = frontend::view::CommandPalette::new(vec![PaletteCommand::new(
        "m1", "current", "mock", "mock", "model", "cached", false,
    )]);
    palette.open_models(palette.commands().to_vec());
    assert!(palette.is_model_picker());
    assert!(
        !palette.is_provider_picker(),
        "model rows are not provider rows"
    );
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::Dispatch(line) => assert_eq!(line, "/model mock m1"),
        other => panic!("model rows still dispatch, got {other:?}"),
    }
}

/// A theme picker's Enter must not fall through to the model dispatch.
///
/// The theme branch only fires when a row is selected, so a query that
/// filtered every theme row out skipped it and landed on the model
/// fallback, which dispatches `/model <typed>` and switches the live
/// model on the strength of a theme query.
#[test]
fn an_unmatched_theme_query_does_not_dispatch_a_model_switch() {
    fn theme(name: &str) -> PaletteCommand {
        PaletteCommand {
            name: name.to_string(),
            aliases: &[],
            argument_hint: String::new(),
            summary: "a theme".to_string(),
            category: "theme".to_string(),
            surface: "theme".to_string(),
            trust: "builtin".to_string(),
            destructive: false,
        }
    }
    // The command palette's own rows are stashed and the theme rows swap
    // in, which is what `is_model_picker` reports on.
    let mut palette = CommandPalette::new(vec![command("/help", "help", "session")]);
    palette.open_models(vec![theme("default"), theme("mono")]);
    // A query no theme name matches leaves nothing selected.
    for character in "zzzz".chars() {
        palette.handle_key(InputKey::Char(character));
    }
    assert!(
        palette.filtered().is_empty(),
        "no theme row survives the query: {:?}",
        palette.filtered().len()
    );
    let action = palette.handle_key(InputKey::Enter);
    assert!(
        !matches!(action, frontend::view::PaletteAction::Dispatch(ref line) if line.starts_with("/model")),
        "an empty theme query must not switch the model: {action:?}"
    );
}

/// A command row and a resume row used to carry the same `surface` string,
/// which is why dispatch needed an `is_model_picker()` gate and four
/// predicates to tell them apart. The gate is gone and the tags are distinct,
/// so this is the case that would silently break first: a session command
/// must dispatch `/diff`, never `/resume diff`.
#[test]
fn a_session_command_row_does_not_dispatch_a_resume() {
    use frontend::view::{InputKey, PaletteAction};
    let mut palette = CommandPalette::new(vec![command("diff", "show drift", "navigation")]);
    palette.open();
    for character in "diff".chars() {
        palette.handle_key(InputKey::Char(character));
    }
    match palette.handle_key(InputKey::Enter) {
        PaletteAction::Dispatch(line) => assert_eq!(line, "/diff"),
        other => panic!("a session command must run itself, got {other:?}"),
    }
}

/// The picker tags are distinct, so `row_kind` reads one kind off a
/// homogeneous list and `None` off a mixed one. A mixed list has no single
/// kind, and guessing one is how an arm falls through into another.
#[test]
fn row_kind_reads_one_kind_off_a_homogeneous_list() {
    use frontend::view::RowKind;
    let theme =
        |name: &str| PaletteCommand::new(name, "", "a theme", "theme", "theme", "builtin", false);
    let model =
        |name: &str| PaletteCommand::new(name, "", "mock", "mock", "model", "cached", false);
    let session = |name: &str| {
        PaletteCommand::new(name, "", "a session", "session", "resume", "saved", false)
    };

    let mut palette = CommandPalette::new(vec![]);
    palette.open_models(vec![theme("default"), theme("mono")]);
    assert_eq!(palette.row_kind(), Some(RowKind::Theme));

    let mut palette = CommandPalette::new(vec![]);
    palette.open_models(vec![model("m1"), model("m2")]);
    assert_eq!(palette.row_kind(), Some(RowKind::Model));

    let mut palette = CommandPalette::new(vec![]);
    palette.open_models(vec![session("chat-1"), session("chat-2")]);
    assert_eq!(palette.row_kind(), Some(RowKind::Session));

    // The command palette's own rows are a command kind rather than a
    // picker kind, whatever their entry surface says.
    let mut palette = CommandPalette::new(vec![command("diff", "show drift", "navigation")]);
    palette.open();
    assert_eq!(palette.row_kind(), Some(RowKind::Command));

    let mut palette = CommandPalette::new(vec![]);
    palette.open_models(vec![theme("default"), model("m1")]);
    assert_eq!(palette.row_kind(), None, "a mixed list has no single kind");
}

/// Every arm of the dispatch table, one Enter each. The point is that each
/// picker dispatches on its own row kind and cannot fall through into
/// another arm -- the theme picker must not reach the model arm, and the
/// resume picker must not reach the theme arm.
#[test]
fn every_picker_arm_dispatches_on_its_own_row_kind() {
    use frontend::view::{InputKey, PaletteAction, RowKind};
    let theme =
        |name: &str| PaletteCommand::new(name, "", "a theme", "theme", "theme", "builtin", false);
    let provider = |name: &str| {
        PaletteCommand::new(
            name,
            "needs login",
            "local",
            name,
            "provider",
            "known",
            false,
        )
    };
    let session = |name: &str| {
        PaletteCommand::new(name, "", "a session", "session", "resume", "saved", false)
    };
    let model =
        |name: &str| PaletteCommand::new(name, "", "mock", "mock", "model", "cached", false);

    let arm = |rows: Vec<PaletteCommand>, typed: &str| {
        let mut palette = CommandPalette::new(vec![]);
        palette.open_models(rows);
        for character in typed.chars() {
            palette.handle_key(InputKey::Char(character));
        }
        palette.handle_key(InputKey::Enter)
    };

    match arm(vec![theme("mono")], "mono") {
        PaletteAction::Dispatch(line) => assert_eq!(line, "/styles mono"),
        other => panic!("theme arm: {other:?}"),
    }
    match arm(vec![provider("ollama")], "ollama") {
        PaletteAction::SelectProvider(name) => assert_eq!(name, "ollama"),
        other => panic!("provider arm: {other:?}"),
    }
    match arm(vec![session("chat-1")], "chat-1") {
        PaletteAction::Dispatch(line) => assert_eq!(line, "/resume chat-1"),
        other => panic!("session arm: {other:?}"),
    }
    match arm(vec![model("m1")], "m1") {
        PaletteAction::Dispatch(line) => assert_eq!(line, "/model mock m1"),
        other => panic!("model arm: {other:?}"),
    }

    // A query that empties the list must still stop in its own arm. The
    // theme arm is the one whose fall-through was a live-model switch.
    assert_eq!(arm(vec![theme("mono")], "zzzz"), PaletteAction::Updated);
    assert_eq!(
        arm(vec![provider("ollama")], "zzzz"),
        PaletteAction::Updated
    );
    // The resume arm's fallback is a direct jump on the typed id.
    match arm(vec![session("chat-1")], "chat-9") {
        PaletteAction::Dispatch(line) => assert_eq!(line, "/resume chat-9"),
        other => panic!("session arm fallback: {other:?}"),
    }
    // And the command palette's own Enter is still its own arm.
    let mut palette = CommandPalette::new(vec![command("diff", "show drift", "navigation")]);
    palette.open();
    assert_eq!(
        palette.handle_key(InputKey::Enter),
        PaletteAction::Dispatch("/diff".to_string()),
        "Enter runs the highlighted row even with an empty filter"
    );
    let _ = RowKind::Command;
}

#[test]
fn every_picker_filters_each_word_and_restores_its_selection_after_backspace() {
    use frontend::view::{PaletteAction, RowKind};

    for (surface, kind, expected) in [
        (
            "model",
            RowKind::Model,
            PaletteAction::Dispatch("/model beta m1".into()),
        ),
        (
            "provider",
            RowKind::Provider,
            PaletteAction::SelectProvider("m1".into()),
        ),
        (
            "theme",
            RowKind::Theme,
            PaletteAction::Dispatch("/styles m1".into()),
        ),
        (
            "resume",
            RowKind::Session,
            PaletteAction::Dispatch("/resume m1".into()),
        ),
    ] {
        let rows = vec![
            PaletteCommand::new(
                "m1",
                "current",
                "fast inference",
                "alpha",
                surface,
                "cached",
                false,
            ),
            PaletteCommand::new(
                "m1",
                "",
                "steady inference",
                "beta",
                surface,
                "cached",
                false,
            ),
            PaletteCommand::new(
                "m10",
                "",
                "fast inference",
                "beta",
                surface,
                "cached",
                false,
            ),
        ];
        let mut palette = CommandPalette::new(vec![command("help", "", "")]);
        palette.open_models(rows);
        assert_eq!(palette.row_kind(), Some(kind));
        let type_query = |palette: &mut CommandPalette, text: &str| {
            for key in text.chars().map(InputKey::Char) {
                assert_eq!(palette.handle_key(key), PaletteAction::Updated);
            }
        };
        type_query(&mut palette, "M1");
        assert_eq!(palette.filtered().len(), 2, "{kind:?} exact name");
        palette.handle_key(InputKey::Up);
        assert_eq!(palette.selected_index(), 1, "{kind:?} wraps upward");
        type_query(&mut palette, "  BETA\u{2003}steady");
        assert_eq!(
            palette.selected_index(),
            0,
            "{kind:?} editing resets the selection"
        );
        assert_eq!(palette.filtered().len(), 1, "{kind:?} words span fields");
        assert_eq!(palette.selected().expect("one match").category, "beta");
        type_query(&mut palette, " garbage");
        assert!(
            palette.filtered().is_empty(),
            "{kind:?} rejects an unmatched word"
        );
        for key in [InputKey::Down, InputKey::Up, InputKey::Enter] {
            assert_eq!(
                palette.handle_key(key),
                PaletteAction::Updated,
                "{kind:?} {key:?}"
            );
            assert!(
                palette.is_open() && palette.selected().is_none(),
                "{kind:?}"
            );
        }
        for _ in " garbage".chars() {
            palette.handle_key(InputKey::Backspace);
        }
        assert_eq!(palette.handle_key(InputKey::Enter), expected, "{kind:?}");
        assert!(!palette.is_open());
        assert!(palette.query().is_empty());
        assert_eq!(palette.commands()[0].name, "help");
    }
}

#[test]
fn command_search_matches_all_words_until_a_name_or_alias_owns_the_tail() {
    use frontend::view::PaletteAction;
    let mut palette = CommandPalette::new(vec![
        command("clear", "remove temporary files", "workspace"),
        command("inspect", "read temporary files", "workspace").with_aliases(&["peek"]),
        command("edit", "edit project files", "workspace"),
    ]);
    for (query, expected) in [
        ("temporary read", vec!["inspect"]),
        ("files workspace temporary", vec!["clear", "inspect"]),
        ("temporary absent", vec![]),
        ("pe temporary", vec!["inspect", "clear"]),
        ("isnpect temporary", vec!["inspect"]),
        ("PEEK text with spaces", vec!["inspect"]),
    ] {
        assert_eq!(typed(&mut palette, query), expected, "{query}");
    }
    assert_eq!(
        palette.handle_key(InputKey::Enter),
        PaletteAction::Dispatch("/inspect text with spaces".into())
    );
    palette.open();
    palette.handle_key(InputKey::Down);
    assert_eq!(
        palette.handle_key(InputKey::Enter),
        PaletteAction::Dispatch("/inspect".into())
    );
}

#[test]
fn model_search_dispatches_the_visible_provider_and_never_saves_a_default() {
    use frontend::view::PaletteAction;
    let models = vec![
        PaletteCommand::new(
            "MiniMax-M3",
            "current",
            "minimax",
            "minimax",
            "model",
            "cached",
            false,
        ),
        PaletteCommand::new(
            "minimax/minimax-m3.1-flash",
            "",
            "kilocode",
            "kilocode",
            "model",
            "cached",
            false,
        ),
    ];
    let mut palette = CommandPalette::default();
    for (query, action) in [
        ("minimax asdfasdf", PaletteAction::Updated),
        ("minimax3 asdfasdf", PaletteAction::Updated),
        (
            "minimax3",
            PaletteAction::Dispatch("/model minimax MiniMax-M3".into()),
        ),
        (
            "KILO minimax3",
            PaletteAction::Dispatch("/model kilocode minimax/minimax-m3.1-flash".into()),
        ),
        ("save", PaletteAction::Updated),
        (
            "minimax kilo",
            PaletteAction::Dispatch("/model kilocode minimax/minimax-m3.1-flash".into()),
        ),
        (
            "m3.1",
            PaletteAction::Dispatch("/model kilocode minimax/minimax-m3.1-flash".into()),
        ),
    ] {
        palette.open_models(models.clone());
        for key in query.chars().map(InputKey::Char) {
            palette.handle_key(key);
        }
        assert_eq!(
            palette.selected().is_none(),
            action == PaletteAction::Updated
        );
        assert_eq!(palette.handle_key(InputKey::Enter), action, "{query}");
        assert_eq!(palette.is_open(), action == PaletteAction::Updated);
    }
}

#[test]
fn model_search_prefers_both_base_models_and_recovers_adjacent_letter_typos() {
    let models = [
        ("MiniMax-M3-Lightning", "first"),
        ("MiniMax-M3", "first"),
        ("MiniMax-M3-preview", "second"),
        ("MiniMax-M3", "second"),
    ]
    .into_iter()
    .map(|(model, provider)| {
        PaletteCommand::new(model, "", provider, provider, "model", "cached", false)
    })
    .collect::<Vec<_>>();
    let mut palette = CommandPalette::default();
    for query in ["minimax3", "minmiax3"] {
        palette.open_models(models.clone());
        for key in query.chars().map(InputKey::Char) {
            palette.handle_key(key);
        }
        let rows = palette.filtered();
        assert_eq!(rows.len(), 4, "{query}");
        assert_eq!(rows[0].name, "MiniMax-M3", "{query}");
        assert_eq!(rows[1].name, "MiniMax-M3", "{query}");
        palette.handle_key(InputKey::Down);
        assert_eq!(
            palette.handle_key(InputKey::Enter),
            frontend::view::PaletteAction::Dispatch("/model second MiniMax-M3".into())
        );
    }
}

#[test]
fn picker_ranks_literal_hits_ahead_of_shorthand() {
    let mut palette = CommandPalette::new(vec![
        command("model", "switch the model", "providers"),
        command("mdl-diagnostics", "show debug information", "session"),
        command("inspect", "show mdl details", "session"),
        command("report", "mentions metal dust levels", "session"),
    ]);
    assert_eq!(
        typed(&mut palette, "mdl"),
        ["mdl-diagnostics", "inspect", "model"]
    );
    assert_eq!(typed(&mut palette, "mdl swi"), ["model"]);
    assert!(typed(&mut palette, "mdl nonexistent").is_empty());
}
