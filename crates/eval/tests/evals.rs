//! EVE-70 gate: healthy provider/model pairs pass, a regressed
//! model fails, corrupt fixtures fail closed.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use eval::{record, run_fixture, run_suite, EvalError, EvalVerdict, Fixture};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "eve70-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn echo_tool() -> Vec<String> {
    vec!["echo".to_string()]
}

/// Provider scripted-openai, model gpt-x: text, one tool call, text.
fn script_a() -> Vec<eval::ScriptEvent> {
    use eval::ScriptEvent::*;
    vec![
        Text(b"working on it".to_vec()),
        ToolCall {
            id: "call-1".to_string(),
            name: "echo".to_string(),
            args: b"{}".to_vec(),
        },
        TurnEnd,
        Text(b"done".to_vec()),
        RunEnd,
    ]
}

/// Provider scripted-local, model tiny-y: two calls across two turns.
fn script_b() -> Vec<eval::ScriptEvent> {
    use eval::ScriptEvent::*;
    vec![
        ToolCall {
            id: "call-1".to_string(),
            name: "echo".to_string(),
            args: b"{}".to_vec(),
        },
        TurnEnd,
        ToolCall {
            id: "call-2".to_string(),
            name: "echo".to_string(),
            args: b"{}".to_vec(),
        },
        TurnEnd,
        Text(b"both settled".to_vec()),
        RunEnd,
    ]
}

#[test]
fn a_harness_failure_is_reported_as_harness_and_never_as_a_model_verdict() {
    // `wisp eval run` is documented as reporting three per-fixture
    // verdicts - MATCH / MISMATCH / HARNESS - and every fixture so far
    // has produced only the first two. HARNESS is the one that must
    // never be confused with the others: it means the replay itself
    // could not run, so the model is not implicated at all. Mapping
    // that onto Mismatch would blame a healthy model for a harness
    // bug, and because every other fixture replays green, a suite
    // whose one bad image produced a model verdict would still look
    // like an ordinary single-fixture regression.
    let dir = scratch("harness-verdict");
    let fixture = record(&dir, "scripted-openai", "gpt-x", &echo_tool(), &script_a())
        .expect("records a healthy fixture");

    // The contrast that gives the verdict its meaning: replayed
    // against a fresh real directory, the same fixture matches.
    let replay_dir = scratch("harness-verdict-replay");
    assert!(matches!(
        run_fixture(&replay_dir, &fixture),
        EvalVerdict::Match
    ));
    let _ = std::fs::remove_dir_all(&replay_dir);

    // A fixture whose catalog cannot even be staged is a harness
    // problem, not a model one: the replay fails before the model is
    // asked to reproduce anything. `session_catalog` stages each name,
    // so an unusable one is refused before a session is opened.
    let mut unstaggable = fixture.clone();
    unstaggable.catalog_tools = vec![String::new()];
    let harness_dir = scratch("harness-verdict-unstaggable");
    let verdict = run_fixture(&harness_dir, &unstaggable);
    match &verdict {
        EvalVerdict::Harness(detail) => {
            assert!(
                !detail.is_empty(),
                "a harness verdict says what went wrong, so it is actionable"
            );
        }
        other => panic!("a replay that cannot start is a harness verdict, got {other:?}"),
    }
    // And it is specifically not a mismatch, which would be a claim
    // about the model, nor a match, which would be a claim that the
    // model reproduced the recording. Neither is supportable here.
    assert!(
        !matches!(verdict, EvalVerdict::Mismatch { .. }),
        "an unrunnable replay says nothing about the model, so it must \
         not be reported as a mismatch: {verdict:?}"
    );
    assert!(
        !matches!(verdict, EvalVerdict::Match),
        "and it certainly did not reproduce the recording: {verdict:?}"
    );
    let _ = std::fs::remove_dir_all(&harness_dir);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn healthy_pairs_pass_after_file_round_trip() {
    let dir = scratch("healthy");
    let fixtures = [
        record(
            &dir.join("rec-a"),
            "scripted-openai",
            "gpt-x",
            &echo_tool(),
            &script_a(),
        )
        .expect("record a"),
        record(
            &dir.join("rec-b"),
            "scripted-local",
            "tiny-y",
            &echo_tool(),
            &script_b(),
        )
        .expect("record b"),
        // Denial pin: script calls a tool the catalog withholds.
        record(
            &dir.join("rec-c"),
            "scripted-openai",
            "gpt-x",
            &echo_tool(),
            &[
                eval::ScriptEvent::ToolCall {
                    id: "call-1".to_string(),
                    name: "nope".to_string(),
                    args: b"{}".to_vec(),
                },
                eval::ScriptEvent::RunEnd,
            ],
        )
        .expect("record c"),
    ];
    let mut loaded = Vec::new();
    for (i, fixture) in fixtures.iter().enumerate() {
        // Non-vacuous: a/b admit and settle, c denies the unlisted tool.
        let admits = fixture
            .expect
            .iter()
            .filter(|e| matches!(e, eval::ExpectEvent::Admit(_)))
            .count();
        let denied = match fixture.expect.last() {
            Some(eval::ExpectEvent::Counts { denied, .. }) => *denied,
            other => panic!("expect ends in counts, got {other:?}"),
        };
        if i < 2 {
            assert!(admits >= 1, "fixture {i} must admit");
            assert_eq!(denied, 0, "fixture {i} must not deny");
        } else {
            assert_eq!(admits, 0, "denial fixture admits nothing");
            assert_eq!(denied, 1, "denial fixture pins one denial");
        }
        let path = dir.join(format!("f-{i}.eval"));
        fixture.save(&path).expect("save");
        let back = Fixture::load(&path).expect("load");
        assert_eq!(&back, fixture, "file round trip is exact");
        loaded.push(back);
    }
    let report = run_suite(&dir.join("suite"), &loaded).expect("suite runs");
    assert_eq!(report.results.len(), 3);
    for (name, verdict) in &report.results {
        assert_eq!(*verdict, EvalVerdict::Match, "{name} must match");
    }
    assert!(report.passed());
}

#[test]
fn regressed_model_swap_fails_the_gate() {
    let dir = scratch("regressed");
    // Record the expectation from the full healthy script.
    let healthy = record(
        &dir.join("rec"),
        "scripted-openai",
        "gpt-x",
        &echo_tool(),
        &script_a(),
    )
    .expect("record");
    // The swapped model drops the tool call: same texts, no admission.
    use eval::ScriptEvent::*;
    let degraded = vec![
        Text(b"working on it".to_vec()),
        TurnEnd,
        Text(b"done".to_vec()),
        RunEnd,
    ];
    let regressed = Fixture {
        provider: "scripted-openai".to_string(),
        model: "gpt-x-regressed".to_string(),
        catalog_tools: echo_tool(),
        script: degraded,
        expect: healthy.expect.clone(),
    };
    match run_fixture(&dir.join("replay"), &regressed) {
        EvalVerdict::Mismatch {
            at,
            expected,
            observed,
        } => {
            assert!(
                expected.contains("Admit"),
                "divergence is the dropped admission, got {expected}"
            );
            assert_eq!(at, 1, "text matches first, admission diverges second");
            let _ = observed;
        }
        other => panic!("regressed model must mismatch, got {other:?}"),
    }
}

#[test]
fn corrupt_fixtures_fail_closed() {
    let dir = scratch("corrupt");
    let fixture = record(
        &dir.join("rec"),
        "scripted-openai",
        "gpt-x",
        &echo_tool(),
        &script_a(),
    )
    .expect("record");
    let bytes = fixture.encode().expect("encode");
    // Truncated.
    assert!(matches!(
        Fixture::decode(&bytes[..bytes.len() / 2]),
        Err(EvalError::Truncated)
    ));
    // Bad magic.
    let mut bad = bytes.clone();
    bad[0] ^= 0xff;
    assert_eq!(Fixture::decode(&bad), Err(EvalError::BadMagic));
    // Script-section offset: magic + version + provider + model +
    // tools-count + one "echo" entry.
    let script_at = 8 + 2 + (2 + "scripted-openai".len()) + (2 + "gpt-x".len()) + 4 + (2 + 4);
    // Absurd element count refuses before any allocation (no abort).
    let mut huge = bytes.clone();
    huge[script_at..script_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(matches!(Fixture::decode(&huge), Err(EvalError::Truncated)));
    // Bad script tag.
    let mut tag = bytes.clone();
    tag[script_at + 4] = 9;
    assert!(matches!(
        Fixture::decode(&tag),
        Err(EvalError::BadTag {
            section: "script",
            ..
        })
    ));
    // Oversize image refuses at decode.
    let mut big = bytes.clone();
    big.resize(eval::MAX_FIXTURE_BYTES + 1, 0);
    assert!(matches!(
        Fixture::decode(&big),
        Err(EvalError::Oversize { .. })
    ));
    // Trailing bytes.
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(matches!(
        Fixture::decode(&trailing),
        Err(EvalError::TrailingBytes { .. })
    ));
    // Empty provider / model refuse at encode.
    let mut empty = fixture.clone();
    empty.provider.clear();
    assert_eq!(empty.encode(), Err(EvalError::EmptyProvider));
    let mut empty = fixture.clone();
    empty.model.clear();
    assert_eq!(empty.encode(), Err(EvalError::EmptyModel));
    // Suite cap refuses instead of truncating.
    let many = vec![fixture.clone(); eval::MAX_FIXTURES + 1];
    assert!(matches!(
        run_suite(&dir.join("suite"), &many),
        Err(EvalError::TooManyFixtures { .. })
    ));
}

/// "Exact text chunks hash per turn (order matters, whitespace
/// matters)." Whitespace is the half nothing pins.
///
/// The existing divergence test swaps a whole script, so it would fail
/// for a dozen reasons at once — a dropped admission, a missing turn —
/// and cannot tell you whether the text itself was compared. An eval
/// whose text hash normalised whitespace, or trimmed its input, would
/// pass that test unchanged while quietly accepting a model that emits
/// `working on it` where it used to emit `working on it `.
///
/// This isolates it: one expectation recorded from the healthy script,
/// replayed first against itself (so a Match here proves the
/// expectation is reachable, and the test is not passing for a trivial
/// reason) and then against a script differing in a single trailing
/// space. The only thing that changed is one byte of assistant text.
#[test]
fn whitespace_in_assistant_text_diverges_the_expectation() {
    let dir = scratch("whitespace");
    let healthy_expect = record(
        &dir.join("rec"),
        "scripted-openai",
        "gpt-x",
        &echo_tool(),
        &script_a(),
    )
    .expect("record")
    .expect;

    // Sanity: the healthy script matches its own recorded expectation.
    // Without this, a fixture that can never match would satisfy every
    // assertion below for the wrong reason.
    let healthy = Fixture {
        provider: "scripted-openai".to_string(),
        model: "gpt-x".to_string(),
        catalog_tools: echo_tool(),
        script: script_a(),
        expect: healthy_expect.clone(),
    };
    match run_fixture(&dir.join("replay-healthy"), &healthy) {
        EvalVerdict::Match => {}
        other => panic!("the recorded expectation must match its own script: {other:?}"),
    }

    // One trailing space on the first text chunk, nothing else.
    use eval::ScriptEvent::*;
    let trailing = vec![
        Text(b"working on it ".to_vec()),
        ToolCall {
            id: "call-1".to_string(),
            name: "echo".to_string(),
            args: b"{}".to_vec(),
        },
        TurnEnd,
        Text(b"done".to_vec()),
        RunEnd,
    ];
    let whitespace = Fixture {
        provider: "scripted-openai".to_string(),
        model: "gpt-x".to_string(),
        catalog_tools: echo_tool(),
        script: trailing,
        expect: healthy_expect,
    };
    match run_fixture(&dir.join("replay-space"), &whitespace) {
        EvalVerdict::Mismatch {
            at,
            expected,
            observed,
        } => {
            assert_eq!(at, 0, "the first text chunk is the first divergence");
            assert!(
                expected.contains("TextHash"),
                "the divergence is the text hash, not some later element: \
                 expected {expected}"
            );
            assert_ne!(
                expected, observed,
                "and the two hashes are distinct: a trimmed or normalised \
                 hash would make them equal"
            );
        }
        other => panic!("a trailing space must diverge the expectation, got {other:?}"),
    }
}

/// "Call ids normalized by first appearance" — the other half of the
/// normalization sentence, and the half a provider change would break.
///
/// A recorded expectation has to survive the model naming its calls
/// differently. Call ids are arbitrary: `call-1` today, `call_abc` or a
/// UUID after a provider upgrade, for the same behaviour. If the raw id
/// reached the expectation, every stored fixture would rot on an
/// unrelated provider change and the gate would stop being trusted —
/// which is worse than it being absent, because a gate that cries wolf
/// gets switched off.
///
/// This is the deliberate mirror of
/// `whitespace_in_assistant_text_diverges_the_expectation`: that one
/// asserts the eval is *sensitive* to what the model said, this one
/// asserts it is *insensitive* to what it called its calls. Both halves
/// of "what the model did must match; where it ran must not" have to be
/// pinned, because a harness that normalized everything — or nothing —
/// would satisfy either test on its own.
#[test]
fn a_changed_call_id_still_matches_the_recorded_expectation() {
    let dir = scratch("call-id");
    let healthy_expect = record(
        &dir.join("rec"),
        "scripted-openai",
        "gpt-x",
        &echo_tool(),
        &script_a(),
    )
    .expect("record")
    .expect;

    let healthy = Fixture {
        provider: "scripted-openai".to_string(),
        model: "gpt-x".to_string(),
        catalog_tools: echo_tool(),
        script: script_a(),
        expect: healthy_expect.clone(),
    };
    // Sanity: reachable, so a Mismatch below is about the id and nothing
    // else.
    match run_fixture(&dir.join("replay-healthy"), &healthy) {
        EvalVerdict::Match => {}
        other => panic!("the recorded expectation must match its own script: {other:?}"),
    }

    // Identical behaviour, arbitrary call name.
    use eval::ScriptEvent::*;
    let renamed = vec![
        Text(b"working on it".to_vec()),
        ToolCall {
            id: "toolu_01HZY8QK7Rm2nV".to_string(),
            name: "echo".to_string(),
            args: b"{}".to_vec(),
        },
        TurnEnd,
        Text(b"done".to_vec()),
        RunEnd,
    ];
    let fixture = Fixture {
        provider: "scripted-openai".to_string(),
        model: "gpt-x".to_string(),
        catalog_tools: echo_tool(),
        script: renamed,
        expect: healthy_expect,
    };
    match run_fixture(&dir.join("replay-renamed"), &fixture) {
        EvalVerdict::Match => {}
        other => panic!(
            "a renamed call must not break a recorded fixture — the id is \
             normalized by first appearance, so only its ordinal is \
             compared: {other:?}"
        ),
    }
}

/// Admissions enter the expectation one element per call, by tool name,
/// in the order they happened.
///
/// Two claims ride on that single element and neither is pinned. A
/// harness that de-duplicated admissions — a very natural-looking
/// "tidy the expectation" change — would drop the second `Admit("echo")`
/// from a two-call fixture and the sequence would still line up, because
/// every later element shifts by one and the comparison stops at the
/// first mismatch having already been caused by the deletion. The eval
/// would keep reporting, and keep saying the wrong thing.
///
/// Ordering is the same claim seen from the other side: admissions are
/// sequence elements, not a set, so two calls to the same tool are two
/// positions in the run and their relative order is what the model did.
///
/// Unlike the text and call-id fixtures this needs no hash arithmetic.
/// `ExpectEvent` is public, so the recorded expectation can be read
/// directly and counted — which also means the assertion cannot be
/// satisfied by some compensating change elsewhere in the pipeline.
#[test]
fn admissions_are_one_element_per_call_in_order() {
    let dir = scratch("admit-count");
    // script_b makes two calls to the same tool across two turns.
    let two = record(
        &dir.join("rec-b"),
        "scripted-openai",
        "gpt-x",
        &echo_tool(),
        &script_b(),
    )
    .expect("record")
    .expect;
    // script_a makes one.
    let one = record(
        &dir.join("rec-a"),
        "scripted-openai",
        "gpt-x",
        &echo_tool(),
        &script_a(),
    )
    .expect("record")
    .expect;

    fn admits(events: &[eval::ExpectEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                eval::ExpectEvent::Admit(name) => Some(name.as_str()),
                _ => None,
            })
            .collect()
    }

    let admits_b = admits(&two);
    assert_eq!(
        admits_b.len(),
        2,
        "two calls to the same tool are two admissions, not one: {:?}",
        admits_b
    );
    assert!(
        admits_b.iter().all(|name| *name == "echo"),
        "both admissions are keyed by tool name: {admits_b:?}"
    );
    assert_eq!(
        admits(&one).len(),
        1,
        "and a one-call script records exactly one, so the second is not \
         an artefact of the pair"
    );

    // They are sequence positions, not a set: in script_b the admission
    // precedes the settlement of its own call, and each call settles
    // before the next is admitted.
    let first_admit = two
        .iter()
        .position(|e| matches!(e, eval::ExpectEvent::Admit(_)))
        .expect("an admission");
    let second_admit = two
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, eval::ExpectEvent::Admit(_)))
        .map(|(index, _)| index)
        .nth(1)
        .expect("a second admission");
    assert!(
        first_admit < second_admit,
        "admissions keep sequence order: {first_admit} then {second_admit}"
    );
    // Both calls settle, so the sequence interleaves admit/settle rather
    // than grouping admissions — a de-duplicating pass would have to
    // decide where the survivors went.
    let settles = two
        .iter()
        .filter(|e| matches!(e, eval::ExpectEvent::Settled { .. }))
        .count();
    assert_eq!(settles, 2, "each admission has its own settlement: {two:?}");
}

/// A gate denial journals nothing; it pins only `Counts.denied`.
///
/// The `Fixture` contract says it outright — "script calls naming other
/// tools are gate-denied (denials journal nothing, so they pin only
/// `Counts.denied`)" — and nothing pinned it. The property matters
/// because it is what makes a denial *cheap to assert*: the expectation
/// stays short, so a fixture can name a tool the model must not reach
/// without describing a whole settlement it never had.
///
/// "Journals nothing" is the load-bearing half, and it is the half that
/// fails quietly. A denial that journaled an admission — one plausible
/// refactor away, since the policy check and the admission are adjacent
/// — would add an `Admit` element, shift every later element, and the
/// eval would still report a mismatch, still at an index, still with
/// believable values on both sides. It would be reporting the wrong
/// reason for the wrong run.
///
/// The three count buckets are asserted separately for the same reason.
/// A denial counted as a settlement would make `settled: 1` read as
/// ordinary success, and a fixture asserting only "it failed" would be
/// satisfied.
#[test]
fn a_gate_denied_call_journals_nothing_and_pins_only_the_denied_count() {
    let dir = scratch("denied");
    use eval::ScriptEvent::*;
    let denied_script = vec![
        Text(b"working on it".to_vec()),
        // "rm" is not in the catalog below, so this call is gate-denied.
        ToolCall {
            id: "call-1".to_string(),
            name: "rm".to_string(),
            args: b"{}".to_vec(),
        },
        TurnEnd,
        Text(b"done".to_vec()),
        RunEnd,
    ];
    let fixture = record(
        &dir.join("rec"),
        "scripted-openai",
        "gpt-x",
        &echo_tool(),
        &denied_script,
    )
    .expect("record");

    let events = fixture.expect;

    // It journals nothing: no admission for the denied tool, no
    // settlement, no tool output. Only the text chunks and turn markers
    // remain, because those are what the model actually did.
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, eval::ExpectEvent::Admit(name) if name == "rm")),
        "a denied call must not journal an admission: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, eval::ExpectEvent::Settled { .. })),
        "and must not journal a settlement: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, eval::ExpectEvent::Output { .. })),
        "nor any tool output, because the tool never ran: {events:?}"
    );
    // The text the model did emit is still there, so the denial did not
    // swallow the turn.
    let texts = events
        .iter()
        .filter(|event| matches!(event, eval::ExpectEvent::TextHash(_)))
        .count();
    assert_eq!(texts, 2, "both text chunks survive the denial: {events:?}");

    // And the three buckets stay separate.
    let counts = events
        .iter()
        .find_map(|event| match event {
            eval::ExpectEvent::Counts {
                turns,
                settled,
                failed,
                denied,
            } => Some((*turns, *settled, *failed, *denied)),
            _ => None,
        })
        .expect("a terminal counts element");
    let (turns, settled, failed, denied) = counts;
    assert_eq!(denied, 1, "the denial is counted exactly once: {events:?}");
    assert_eq!(settled, 0, "and is not counted as a settlement: {events:?}");
    assert_eq!(failed, 0, "nor as a failure: {events:?}");
    // Two, not one: the denied call still ends a turn and the run ends
    // another, so the count tracks Turn markers rather than turns that
    // produced a settlement. An earlier draft asserted one here and was
    // wrong — the denial does not swallow the turn boundary.
    assert_eq!(
        turns, 2,
        "turns track turn markers, not settlements: {events:?}"
    );
}

/// `EvalReport::passed()` is vacuously true when nothing ran.
///
/// The docs call this the boolean the test gate asserts on, which reads
/// as a trustworthy answer to "did the corpus pass". It is not. It is
/// `results.iter().all(...)`, and `[].iter().all(..)` is `true`, so
/// `run_suite` over an empty fixture list returns a green report having
/// executed nothing.
///
/// That is the sharpest form of the failure this crate is built to
/// prevent. A corrupt fixture is a failed eval, and the crate refuses to
/// skip — but an empty *suite* is not corrupt, it is absent, and it
/// passes. A caller that filters the corpus down to nothing (a tag that
/// matches no fixture, a directory that failed to enumerate, a
/// `--filter` typo) gets a green gate over zero coverage, and nothing
/// in the output distinguishes it from a clean run.
///
/// This pins the hazard rather than the wish. Asserting `passed()` is
/// false for an empty report would fail against the code as written, and
/// the fix is a behaviour change nobody asked for. Asserting it is true
/// documents the constraint every caller inherits: the non-emptiness
/// check in `committed_corpus_replays_green` is load-bearing, not
/// decoration, and any future caller inherits that duty.
///
/// It also fails loudly if someone does fix `passed()` to refuse empty
/// reports — which is the right outcome, because the doc would then need
/// updating rather than drifting.
#[test]
fn an_empty_suite_reports_green_so_callers_must_check_non_emptiness() {
    let report = run_suite(&scratch("empty-suite"), &[]).expect("an empty suite is not an error");
    assert_eq!(
        report.results.len(),
        0,
        "nothing ran, so nothing is reported: {:?}",
        report.results
    );
    assert!(
        report.passed(),
        "and yet the report is green — this is the hazard, not an \
         endorsement. Callers must assert the suite was non-empty \
         before trusting passed()."
    );

    // The contrast that makes it non-obvious: one fixture failing is
    // caught, so the green above is not a general failure to notice
    // problems. It is specifically the empty case.
    let failing = Fixture {
        provider: "scripted-openai".to_string(),
        model: "gpt-x".to_string(),
        catalog_tools: echo_tool(),
        script: script_b(),
        // Expectation from a different script, so the verdict diverges.
        expect: record(
            &scratch("empty-suite-src"),
            "scripted-openai",
            "gpt-x",
            &echo_tool(),
            &script_a(),
        )
        .expect("record")
        .expect,
    };
    let one = run_suite(&scratch("empty-suite-one"), &[failing]).expect("suite runs");
    assert_eq!(one.results.len(), 1);
    assert!(
        !one.passed(),
        "a single diverging fixture is caught, so the vacuous pass is \
         specific to running nothing at all: {:?}",
        one.results
    );
}
