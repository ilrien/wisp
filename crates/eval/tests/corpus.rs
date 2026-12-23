//! R4 gate: the committed fixture corpus replays green.
//!
//! Unlike the record-then-replay tests, these fixtures were recorded
//! once and committed: a behavior change anywhere in the loop,
//! gate, or executor surfaces here as a mismatch. An empty or
//! missing corpus fails — a deleted baseline must never pass.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use eval::{run_suite, EvalVerdict, Fixture};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "evecorpus-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

fn corpus_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

#[test]
fn committed_corpus_replays_green() {
    let dir = corpus_dir();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("corpus dir readable")
        .map(|entry| entry.expect("corpus entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "eval"))
        .collect();
    paths.sort();
    assert!(
        !paths.is_empty(),
        "corpus must hold fixtures: {}",
        dir.display()
    );
    let mut fixtures = Vec::with_capacity(paths.len());
    for path in &paths {
        fixtures.push(Fixture::load(path).expect("corpus fixture parses"));
    }
    // Non-vacuous, per category rather than in aggregate: an admit count is
    // a floor over the whole corpus, so deleting the only denial fixture
    // left the gate green while it stopped pinning the gate-denial path
    // (that fixture contributes zero admits, because denials journal
    // nothing and are pinned by `Counts.denied` alone).
    let admits: usize = fixtures
        .iter()
        .flat_map(|fixture| fixture.expect.iter())
        .filter(|event| matches!(event, eval::ExpectEvent::Admit(_)))
        .count();
    assert!(admits >= 4, "corpus must pin admissions, got {admits}");
    let denials: usize = fixtures
        .iter()
        .flat_map(|fixture| fixture.expect.iter())
        .filter(|event| matches!(event, eval::ExpectEvent::Counts { denied, .. } if *denied > 0))
        .count();
    assert!(
        denials >= 1,
        "the corpus must pin a gate denial, got {denials}"
    );
    let multi_call = fixtures.iter().any(|fixture| {
        fixture
            .expect
            .iter()
            .filter(|event| matches!(event, eval::ExpectEvent::Admit(_)))
            .count()
            >= 2
    });
    assert!(multi_call, "the corpus must pin a multi-call turn");
    // Per-provider floors, not just aggregate ones: a corpus of six
    // openai fixtures would pass every count above while pinning no
    // other provider's baseline. Each family named here must hold at
    // least one committed fixture. (Labels are baseline slots, not wire
    // coverage: replay drives `ScriptedProvider`, never a wire adapter,
    // so provider wire parsing stays pinned by the provider matrix
    // tests. DeepSeek and Grok/xAI are covered by the openai family —
    // both ride `ApiShape::OpenAi` with no loop-visible distinction.)
    for family in [
        "scripted-openai",
        "scripted-anthropic",
        "scripted-gemini",
        "scripted-local",
    ] {
        assert!(
            fixtures.iter().any(|fixture| fixture.provider == family),
            "the corpus must pin a {family} baseline, got: {:?}",
            fixtures
                .iter()
                .map(|fixture| fixture.provider.as_str())
                .collect::<Vec<_>>()
        );
    }
    // The exact corpus is a fixture set, not a growing pile: a name that
    // is not committed cannot be replayed by anyone else.
    assert_eq!(
        paths.len(),
        6,
        "the committed corpus is exactly six fixtures: {paths:?}"
    );
    for path in &paths {
        let name = path
            .file_name()
            .expect("fixture name")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            std::process::Command::new("git")
                .args(["ls-files", "--error-unmatch"])
                .arg(path)
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .status()
                .map(|status| status.success())
                .unwrap_or(false),
            true,
            "{name} must be tracked by git"
        );
    }
    let report = run_suite(&scratch("corpus"), &fixtures).expect("suite runs");
    assert_eq!(report.results.len(), fixtures.len());
    for (name, verdict) in &report.results {
        assert_eq!(*verdict, EvalVerdict::Match, "{name} must match");
    }
    assert!(report.passed());
}
