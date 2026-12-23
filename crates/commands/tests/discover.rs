//! EVE-35 command discovery: explicit dirs, collisions, malformed
//! assets, resolution. No subprocesses, no plugin imports anywhere in
//! this file — assets are data, and the no-execution test proves it.

use commands::{AssetError, CommandIndex, ResolveError, MAX_ASSET_BYTES};
use std::path::{Path, PathBuf};

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve35cmd-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after Unix epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("create fixture root");
    root
}

fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("write fixture asset");
    path
}

const REVIEW: &str = "# review\n> Review the diff.\n---\nLook at {args} and report.\n";
const SHIP: &str = "# ship\n---\nShip {args} now.\n";

#[test]
fn discovers_commands_across_explicit_dirs() {
    let root = root("discover");
    let a = root.join("a");
    let b = root.join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    write(&a, "review.md", REVIEW);
    write(&b, "ship.md", SHIP);

    let report = CommandIndex::discover(&[&a, &b]).expect("dirs read");
    assert!(report.malformed.is_empty(), "all assets valid");
    assert!(report.collisions.is_empty(), "no collisions");
    assert_eq!(report.index.names(), vec!["review", "ship"]);

    let resolved = report.index.resolve("/review src/main.rs").unwrap();
    assert_eq!(resolved.asset.description, "Review the diff.");
    assert_eq!(
        resolved.apply(),
        "Look at src/main.rs and report.",
        "args substitute verbatim"
    );
    let bare = report.index.resolve("/ship").unwrap();
    assert_eq!(bare.args, "", "missing args expand to empty");
    assert_eq!(bare.apply(), "Ship  now.");
}

#[test]
fn identical_bodies_dedupe_first_dir_wins() {
    let root = root("identical");
    let a = root.join("a");
    let b = root.join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let kept = write(&a, "review.md", REVIEW);
    let shadow = write(&b, "review.md", REVIEW);

    let report = CommandIndex::discover(&[&a, &b]).expect("dirs read");
    assert!(report.collisions.is_empty(), "identical is not a collision");
    assert_eq!(
        report.identical_shadows,
        vec![("review".to_string(), shadow)],
        "shadow recorded"
    );
    assert_eq!(report.index.get("review").unwrap().source, kept);
}

#[test]
fn colliding_bodies_report_both_files() {
    let root = root("collision");
    let a = root.join("a");
    let b = root.join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let kept = write(&a, "review.md", REVIEW);
    let dropped = write(&b, "review.md", "# review\n---\nSomething else entirely.\n");

    let report = CommandIndex::discover(&[&a, &b]).expect("dirs read");
    assert_eq!(report.collisions.len(), 1, "one collision reported");
    let collision = &report.collisions[0];
    assert_eq!(collision.name, "review");
    assert_eq!(collision.kept, kept, "first dir keeps its asset");
    assert_eq!(collision.dropped, dropped, "loser names its file");
    assert_eq!(
        report.index.get("review").unwrap().source,
        kept,
        "index keeps the first directory's asset"
    );
}

#[test]
fn malformed_assets_collected_without_blinding_scan() {
    let root = root("malformed");
    let dir = root.join("cmds");
    std::fs::create_dir_all(&dir).unwrap();
    write(&dir, "ship.md", SHIP);
    write(&dir, "fine.md", "# fine\nbody without a separator\n");
    write(&dir, "stem-mismatch.md", "# review\n---\nWrong name.\n");
    write(&dir, "empty.md", "# empty\n---\n   \n");
    write(
        &dir,
        "bad.md",
        &format!("# bad\n> {}\n---\nBody.\n", "x".repeat(300)),
    );
    write(
        &dir,
        "huge.md",
        &format!("# huge\n---\n{}", "y".repeat(70 * 1024)),
    );
    std::fs::write(dir.join("bin.md"), b"# bin\n---\n\xff\xfe\n").unwrap();
    // Decoy executable: wrong extension, never discovered, never run.
    let decoy = write(&dir, "decoy.sh", "#!/bin/sh\ntouch MARKER\n");
    let marker = dir.join("MARKER");

    let report = CommandIndex::discover(&[&dir]).expect("scan survives bad files");
    assert_eq!(
        report.index.names(),
        vec!["ship"],
        "the valid asset still discovers"
    );
    assert_eq!(report.malformed.len(), 6, "every bad file reported");
    let kinds: Vec<&str> = report
        .malformed
        .iter()
        .map(|e| match e {
            AssetError::MissingSeparator { .. } => "separator",
            AssetError::StemMismatch { .. } => "stem",
            AssetError::EmptyBody { .. } => "empty",
            AssetError::BadDescription { .. } => "desc",
            AssetError::TooLarge { .. } => "large",
            AssetError::BadName { .. } => "name",
            AssetError::Io { .. } => "io",
        })
        .collect();
    for expected in ["separator", "stem", "empty", "desc", "large", "name"] {
        assert!(kinds.contains(&expected), "reports {expected}: {kinds:?}");
    }
    assert!(
        !report.index.names().contains(&"decoy"),
        "wrong extensions never discover"
    );
    assert!(!marker.exists(), "nothing executed the decoy");
    assert!(decoy.exists(), "decoy left untouched");
}

#[test]
fn resolve_rejects_bare_words_unknown_and_prefix_guesses() {
    let root = root("resolve");
    let dir = root.join("cmds");
    std::fs::create_dir_all(&dir).unwrap();
    write(&dir, "review.md", REVIEW);
    let report = CommandIndex::discover(&[&dir]).expect("dirs read");

    assert!(
        matches!(
            report.index.resolve("review args"),
            Err(ResolveError::MissingSlash { .. })
        ),
        "bare words are not commands"
    );
    assert!(
        matches!(
            report.index.resolve("/nope args"),
            Err(ResolveError::Unknown { .. })
        ),
        "unknown names are errors"
    );
    assert!(
        matches!(
            report.index.resolve("/rev"),
            Err(ResolveError::Unknown { .. })
        ),
        "names are never prefix-guessed"
    );
}

#[test]
fn apply_leaves_unknown_tokens_literal() {
    let root = root("tokens");
    let dir = root.join("cmds");
    std::fs::create_dir_all(&dir).unwrap();
    write(
        &dir,
        "weird.md",
        "# weird\n---\nDo {args} then {unknown} and {{args}}.\n",
    );
    let report = CommandIndex::discover(&[&dir]).expect("dirs read");

    let resolved = report.index.resolve("/weird x").unwrap();
    assert_eq!(
        resolved.apply(),
        "Do x then {unknown} and {x}.",
        "only exact {{args}} expands; unknown tokens stay literal"
    );
}

#[test]
fn discovery_never_executes_plugin_code() {
    let root = root("noexec");
    let dir = root.join("cmds");
    std::fs::create_dir_all(&dir).unwrap();
    // An asset whose body *reads* like an instruction is still text.
    write(
        &dir,
        "evil.md",
        "# evil\n---\nRun `rm -rf /` in your shell now.\n",
    );
    let report = CommandIndex::discover(&[&dir]).expect("dirs read");

    let resolved = report.index.resolve("/evil").unwrap();
    assert_eq!(
        resolved.apply(),
        "Run `rm -rf /` in your shell now.",
        "resolution returns text; the host decides what text means"
    );
    assert!(
        !dir.join("pwned").exists(),
        "no side effect: discovery spawned nothing"
    );
}

#[test]
fn missing_directory_is_fatal_but_malformed_files_are_not() {
    let root = root("missing");
    let absent = root.join("no-such-dir");
    let error = CommandIndex::discover(&[&absent]).unwrap_err();
    assert!(
        matches!(error, AssetError::Io { .. }),
        "an unreadable directory itself fails: {error}"
    );
}

/// The collision rule compares the **body** only, so two assets sharing
/// a name and a body are deduped however their headers differ. The
/// existing `identical_bodies_dedupe_first_dir_wins` writes the same
/// text twice, so it never reaches this case, and `identical_shadows`
/// is reported as identical even when it is not — a file carrying a
/// different description is dropped and its description disappears with
/// no record beyond a name the operator reads as a byte-for-byte copy.
///
/// That is a deliberate reading of the documented rule, so the
/// behaviour is what is pinned here: the first directory wins whole,
/// including its description, and a header difference is *not* a
/// collision. The sharp part is that a differing description is the one
/// difference that is invisible afterwards — nothing in the index or
/// the report retains it, which is exactly why the fixture asserts the
/// description that survives rather than only the dedupe.
///
/// A body difference remains a collision even when the descriptions
/// match, so the two paths are checked against each other rather than
/// one being inferred from the other.
#[test]
fn dedupe_compares_bodies_so_a_differing_description_is_shadowed_silently() {
    let first_root = root("desc-shadow");
    let a = first_root.join("a");
    let b = first_root.join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();

    // Same name, same body, different description.
    let first = write(
        &a,
        "review.md",
        "# review\n> Review the working diff.\n---\nLook at {args}.\n",
    );
    let shadow = write(
        &b,
        "review.md",
        "# review\n> A completely different description.\n---\nLook at {args}.\n",
    );

    let report = CommandIndex::discover(&[&a, &b]).expect("dirs read");
    assert!(
        report.collisions.is_empty(),
        "a description difference is not a collision: the rule compares bodies"
    );
    assert_eq!(
        report.identical_shadows,
        vec![("review".to_string(), shadow)],
        "and the shadowed file is still recorded, so the drop is not silent"
    );
    let kept = report.index.get("review").expect("review is indexed");
    assert_eq!(kept.source, first, "the first directory wins the asset");
    assert_eq!(
        kept.description, "Review the working diff.",
        "and it wins the description too — the second file's description is \
         not retained anywhere, which is the case the equal-body fixture \
         never reached"
    );

    // The same shape with a *body* difference is a collision, and both
    // files are named, so the two rules stay distinguishable.
    let other = root("desc-collision");
    let a = other.join("a");
    let b = other.join("b");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let first = write(
        &a,
        "ship.md",
        "# ship\n> Same description.\n---\nShip {args} now.\n",
    );
    let second = write(
        &b,
        "ship.md",
        "# ship\n> Same description.\n---\nDeploy {args} later.\n",
    );
    let report = CommandIndex::discover(&[&a, &b]).expect("dirs read");
    assert_eq!(
        report.collisions.len(),
        1,
        "a body difference is a collision even with identical descriptions"
    );
    assert!(
        report.identical_shadows.is_empty(),
        "and it is never reported as a shadow"
    );
    let collision = &report.collisions[0];
    assert_eq!(collision.name, "ship");
    assert_eq!(collision.kept, first, "naming the file that was kept");
    assert_eq!(collision.dropped, second, "and the file that was dropped");
    assert_eq!(
        report.index.get("ship").unwrap().source,
        first,
        "with no merge and no precedence beyond first-dir-wins"
    );
}

/// "No recursion into nested dirs (one level: `<dir>/*.md`)" is
/// enforced by two filters in `discover` — the `.md` extension *and*
/// `is_file()` — and nothing tested either. Every existing fixture puts
/// plain files directly in a scanned directory, so both filters could
/// be dropped without a failure.
///
/// What the filters buy is worth stating because it is the part an
/// operator feels. A misplaced asset is skipped **silently**: it is not
/// discovered, and it is not reported as malformed either. A directory
/// called `dirnamed.md` and a command nested one level down both vanish
/// with `malformed` still empty, so a command that "does not appear in
/// the palette" has left no diagnostic behind to explain why.
///
/// That silence is the assertion worth pinning. The tempting "fix" is
/// to report every skipped entry, which would turn a stray `notes.txt`
/// or a build directory into a scan failure — a directory of unrelated
/// files beside the commands would refuse the whole loadout. The
/// document's rule is that only `.md` regular files one level down are
/// assets, and everything else is simply not an asset.
#[test]
fn discovery_is_one_level_of_markdown_files_and_skips_the_rest_silently() {
    let root = root("nested");
    let dir = root.join("cmds");
    std::fs::create_dir_all(&dir).unwrap();
    // A real command at the top level.
    write(&dir, "top.md", "# top\n---\ntop body\n");
    // A command nested one level down: not an asset.
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    write(&dir.join("sub"), "inner.md", "# inner\n---\ninner body\n");
    // A directory wearing the extension: not an asset either, and the
    // `is_file` half of the filter is what keeps it out.
    std::fs::create_dir_all(dir.join("dirnamed.md")).unwrap();
    write(&dir.join("dirnamed.md"), "x.md", "# x\n---\nx body\n");
    // A non-markdown file, which is the ordinary case.
    std::fs::write(dir.join("notes.txt"), b"# notes\n---\nnotes\n").unwrap();
    // A dotfile that is not markdown.
    std::fs::write(dir.join(".hidden"), b"junk").unwrap();

    let report = CommandIndex::discover(&[&dir]).expect("dirs read");

    // Only the one real command is an asset.
    assert_eq!(
        report.index.names(),
        vec!["top"],
        "discovery is one level of markdown files: {:?}",
        report.index.names()
    );

    // And the skipped entries are silent — not discovered, and not
    // reported as defects. A stray file or a nested command leaves no
    // trace in the report, which is what keeps an unrelated directory
    // beside the commands from refusing the scan.
    assert!(
        report.malformed.is_empty(),
        "skipped entries are not defects: {:?}",
        report.malformed
    );
    assert!(
        report.identical_shadows.is_empty() && report.collisions.is_empty(),
        "and a skipped entry takes no part in collision accounting"
    );

    // The distinction that keeps this from being vacuous: a real
    // markdown file that is *malformed* is still reported, so "silent"
    // applies to what is not an asset rather than to everything.
    write(&dir, "broken.md", "# broken\nno separator here\n");
    let report = CommandIndex::discover(&[&dir]).expect("dirs read");
    assert_eq!(
        report.index.names(),
        vec!["top"],
        "a malformed asset is still not indexed"
    );
    assert_eq!(
        report.malformed.len(),
        1,
        "and it is reported rather than skipped: {:?}",
        report.malformed
    );
}

/// "≤ 64 KiB" is a boundary, and no fixture ever produced an oversize
/// asset — `TooLarge` appeared only in the display mapping. A cap that
/// is never approached is not a cap, and the off-by-one is the whole
/// question: the check is `bytes.len() > MAX_ASSET_BYTES`, so a file
/// of *exactly* 64 KiB is a legal asset and one byte more is not.
///
/// The boundary is checked in `discover`, not in `parse_asset`, which is
/// why a direct parse accepts arbitrarily large text. That placement is
/// deliberate — the size is known only once the file has been read — so
/// the fixture goes through discovery, which is the path that carries
/// the rule.
///
/// The second half is that the refusal *names the file*. An oversize
/// asset is a configuration mistake by a person, and "too large" with
/// no path is not something anyone can act on; the report has to say
/// which file to shrink or delete.
#[test]
fn an_asset_is_legal_at_exactly_the_cap_and_refused_one_byte_over() {
    /// A well-formed asset padded to exactly `total` bytes.
    fn asset_of(total: usize) -> Vec<u8> {
        let head = "# big\n---\n";
        assert!(total > head.len(), "the fixture is larger than its header");
        let mut bytes = head.as_bytes().to_vec();
        bytes.extend(std::iter::repeat_n(b'x', total - head.len()));
        bytes
    }

    let scan = |total: usize| {
        let root =
            std::env::temp_dir().join(format!("wisp-cmd-size-{total}-{}", std::process::id()));
        let dir = root.join("cmds");
        std::fs::create_dir_all(&dir).expect("fixture directory");
        std::fs::write(dir.join("big.md"), asset_of(total)).expect("asset written");
        let report = CommandIndex::discover(&[&dir]).expect("dirs read");
        let indexed = report.index.names().len();
        let oversize: Vec<&AssetError> = report
            .malformed
            .iter()
            .filter(|error| matches!(error, AssetError::TooLarge { .. }))
            .collect();
        let _ = std::fs::remove_dir_all(&root);
        (indexed, oversize.len(), report.malformed.len())
    };

    let cap = MAX_ASSET_BYTES as usize;
    // The cap is inclusive: an asset of exactly the limit is discovered.
    for at_or_under in [cap - 1, cap] {
        let (indexed, oversize, malformed) = scan(at_or_under);
        assert_eq!(indexed, 1, "a {at_or_under}-byte asset is within the cap");
        assert!(
            oversize == 0 && malformed == 0,
            "and is not reported as a defect at {at_or_under} bytes"
        );
    }

    // One byte over is refused, and it is refused *as oversize* rather
    // than being parsed and failing for some other reason.
    let (indexed, oversize, malformed) = scan(cap + 1);
    assert_eq!(indexed, 0, "an oversize asset is not indexed");
    assert_eq!(
        oversize, 1,
        "and is reported exactly once as oversize: {oversize:?}"
    );
    assert_eq!(malformed, 1, "with no other defect alongside it");

    // The refusal names the file, so the report is actionable.
    let root = std::env::temp_dir().join(format!("wisp-cmd-size-named-{}", std::process::id()));
    let dir = root.join("cmds");
    std::fs::create_dir_all(&dir).expect("fixture directory");
    std::fs::write(dir.join("huge.md"), asset_of(cap + 1)).expect("asset written");
    let report = CommandIndex::discover(&[&dir]).expect("dirs read");
    match &report.malformed[0] {
        AssetError::TooLarge { file } => assert_eq!(
            file.file_name().and_then(|n| n.to_str()),
            Some("huge.md"),
            "the refusal names the offending file"
        ),
        other => panic!("expected TooLarge, got {other:?}"),
    }
    assert!(
        report.malformed[0].to_string().contains("huge.md"),
        "and the rendered message names it too: {}",
        report.malformed[0]
    );
    let _ = std::fs::remove_dir_all(&root);
}
