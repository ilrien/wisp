//! `wisp-git` against temporary repositories through the
//! supervised subprocess path: clean/dirty/untracked/conflicted
//! states, missing repositories, bounds, and proof that plugin
//! calls change no identity, branch, or remote state. Fixture
//! setup uses repo-local `-c` identity flags only, never
//! `--global`. No sleeps: every wait is a supervisor-side
//! deadline.

use corelib::ids::PluginId;
use git::{descriptors, manifest, MAX_OUTPUT_BYTES, METHODS};
use std::path::{Path, PathBuf};
use std::time::Duration;
use supervise::{CallFailure, SuperviseConfig, Supervisor};

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp-git"))
}

fn plugin() -> PluginId {
    PluginId::new("p-git").unwrap()
}

/// Locates a git binary through `PATH` (test-harness concern only;
// the plugin itself takes an absolute argv and never searches).
fn git_binary() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join("git");
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("no git on PATH for fixtures");
}

fn config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: Duration::from_secs(5),
        shutdown_grace: Duration::from_secs(1),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
    }
}

fn workspace(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-git-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn spawn(git: &Path) -> Supervisor {
    let mut supervised = Supervisor::new(config());
    supervised
        .spawn(plugin(), &bin(), &[git.display().to_string()])
        .expect("wisp-git spawns");
    supervised
}

fn call(supervised: &mut Supervisor, method: &str, params: &str) -> Result<Vec<u8>, i32> {
    call_failure(supervised, method, params).map_err(|failure| failure.code)
}

/// The same call, keeping the whole error reply. A repo path is
/// caller-controlled text that ends up inside a frame message, and
/// `Frame::validate` rejects a message holding `"`, `\`, or a byte
/// outside 32..=126 — so a folded path is the difference between
/// `-32010` and an uncorrelated `-32603`.
fn call_failure(
    supervised: &mut Supervisor,
    method: &str,
    params: &str,
) -> Result<Vec<u8>, CallFailure> {
    supervised
        .call(
            &plugin(),
            method,
            params.as_bytes(),
            Duration::from_secs(15),
        )
        .expect("transport works")
}

/// Escapes a path for the hand-built JSON param object above. The
/// wire form is the point: a raw control byte is rejected by the
/// params parser as `raw control in string`, so a newline only ever
/// arrives as the two-character `\n` escape and decodes to a real one.
fn json_path(path: &Path) -> String {
    path.display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Runs a fixture git command with repo-local test identity baked
/// into every invocation (`-c` flags only: no config file anywhere
/// is written, `--global` never appears). Never touches remotes.
fn fixture(git: &Path, repo: &Path, args: &[&str]) -> String {
    let mut full = vec![
        "-c",
        "user.name=wisp-test",
        "-c",
        "user.email=wisp-test@example.com",
    ];
    full.extend_from_slice(args);
    let out = std::process::Command::new(git)
        .args(&full)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("fixture git runs");
    assert!(
        out.status.success(),
        "fixture {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_repo(git: &Path, name: &str) -> PathBuf {
    let repo = workspace(name);
    fixture(git, &repo, &["init", "-b", "main", "-q"]);
    std::fs::write(repo.join("base.txt"), "base\n").unwrap();
    fixture(git, &repo, &["add", "base.txt"]);
    fixture(
        git,
        &repo,
        &[
            "-c",
            "user.name=wisp-test",
            "-c",
            "user.email=wisp-test@example.com",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    );
    repo
}

fn status(supervised: &mut Supervisor, repo: &Path) -> String {
    let out = call(
        supervised,
        "git/status",
        &format!(r#"{{"repo": "{}"}}"#, repo.display()),
    )
    .expect("status works");
    String::from_utf8(out).expect("status is UTF-8")
}

/// Records the observable read-only surface: HEAD, branch,
/// remotes, and the global config file state.
fn snapshot(git: &Path, repo: &Path) -> Vec<String> {
    vec![
        fixture(git, repo, &["rev-parse", "HEAD"]),
        fixture(git, repo, &["branch", "--show-current"]),
        fixture(git, repo, &["remote", "-v"]),
        fixture(git, repo, &["config", "--global", "--list"]),
    ]
}

#[test]
fn clean_repo_status_diff_log() {
    let git = git_binary();
    let repo = init_repo(&git, "clean");
    let mut supervised = spawn(&git);
    let before = snapshot(&git, &repo);
    let out = status(&mut supervised, &repo);
    let mut lines = out.lines();
    assert_eq!(
        lines.next().unwrap(),
        "branch=main upstream=none ahead=0 behind=0 conflicts=0"
    );
    assert_eq!(lines.next(), None);
    let diff = call(
        &mut supervised,
        "git/diff",
        &format!(r#"{{"repo": "{}"}}"#, repo.display()),
    )
    .expect("diff works");
    assert!(diff.is_empty(), "clean tree has no diff");
    let log = call(
        &mut supervised,
        "git/log",
        &format!(r#"{{"repo": "{}", "limit": 5}}"#, repo.display()),
    )
    .expect("log works");
    let log = String::from_utf8(log).expect("log is UTF-8");
    let entry: Vec<&str> = log.lines().collect();
    assert_eq!(entry.len(), 1);
    assert!(entry[0].ends_with(" base"), "got {entry:?}");
    assert!(
        entry[0].len() == 40 + " base".len(),
        "OID + subject, got {entry:?}"
    );
    assert_eq!(snapshot(&git, &repo), before, "read-only surface unchanged");
}

#[test]
fn dirty_and_untracked_states() {
    let git = git_binary();
    let repo = init_repo(&git, "dirty");
    std::fs::write(repo.join("base.txt"), "base\nchanged\n").unwrap();
    std::fs::write(repo.join("staged.txt"), "staged\n").unwrap();
    fixture(&git, &repo, &["add", "staged.txt"]);
    std::fs::write(repo.join("new.txt"), "untracked\n").unwrap();
    let mut supervised = spawn(&git);
    let out = status(&mut supervised, &repo);
    let mut lines = out.lines();
    assert!(lines.next().unwrap().ends_with("conflicts=0"));
    let mut body: Vec<&str> = lines.collect();
    body.sort();
    assert_eq!(body, vec![" M base.txt", "?? new.txt", "A  staged.txt"]);
    // Unstaged diff shows the worktree change but not the staged file.
    let diff = call(
        &mut supervised,
        "git/diff",
        &format!(r#"{{"repo": "{}"}}"#, repo.display()),
    )
    .expect("diff works");
    let diff = String::from_utf8(diff).expect("diff is UTF-8");
    assert!(diff.contains("+changed\n"), "got {diff:?}");
    assert!(
        !diff.contains("staged.txt"),
        "staged file not in unstaged diff"
    );
    // Staged diff shows only the index change.
    let staged = call(
        &mut supervised,
        "git/diff",
        &format!(r#"{{"repo": "{}", "staged": 1}}"#, repo.display()),
    )
    .expect("staged diff works");
    let staged = String::from_utf8(staged).expect("staged diff is UTF-8");
    assert!(staged.contains("staged.txt"), "got {staged:?}");
    assert!(
        !staged.contains("+changed"),
        "worktree change not in staged diff"
    );
    // Single-path diff narrows to one file.
    let one = call(
        &mut supervised,
        "git/diff",
        &format!(r#"{{"repo": "{}", "path": "base.txt"}}"#, repo.display()),
    )
    .expect("path diff works");
    let one = String::from_utf8(one).expect("path diff is UTF-8");
    assert!(one.contains("+changed"), "got {one:?}");
    assert!(!one.contains("staged.txt"));
}

#[test]
fn conflicted_state_counts_unmerged() {
    let git = git_binary();
    let repo = init_repo(&git, "conflict");
    fixture(&git, &repo, &["checkout", "-qb", "side"]);
    std::fs::write(repo.join("base.txt"), "side\n").unwrap();
    fixture(&git, &repo, &["commit", "-qam", "side"]);
    fixture(&git, &repo, &["checkout", "-q", "main"]);
    std::fs::write(repo.join("base.txt"), "main\n").unwrap();
    fixture(&git, &repo, &["commit", "-qam", "main"]);
    // The merge needs command-line identity to record the
    // conflicted state; `-c` writes no config anywhere.
    let merge = std::process::Command::new(&git)
        .args([
            "-c",
            "user.name=wisp-test",
            "-c",
            "user.email=wisp-test@example.com",
            "merge",
            "side",
        ])
        .current_dir(&repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("fixture merge runs");
    assert!(!merge.status.success(), "fixture merge conflicts");
    let mut supervised = spawn(&git);
    let before = snapshot(&git, &repo);
    let out = status(&mut supervised, &repo);
    let mut lines = out.lines();
    assert!(
        lines.next().unwrap().ends_with("conflicts=1"),
        "got {out:?}"
    );
    let body: Vec<&str> = lines.collect();
    assert_eq!(body, vec!["UU base.txt"]);
    // A second read proves inspection resolves nothing.
    let again = status(&mut supervised, &repo);
    assert_eq!(again, out);
    assert_eq!(snapshot(&git, &repo), before, "conflict untouched by reads");
}

/// A relative `repo` resolves against the plugin's working directory.
///
/// The regression this pins: `repo` used to be absolute-only and was
/// refused with `-32602` before any spawn. A model is never told the
/// absolute repository path, so `"."` is the only spelling it can
/// produce — meaning `git/status`, `git/diff` and `git/log` were all
/// unusable from a real session, and the model correctly reported that
/// its tools did not work.
#[test]
fn a_relative_repo_resolves_against_the_working_directory() {
    let git = git_binary();
    let mut supervised = spawn(&git);
    // `git/status` output is a bounded name list, so against the
    // working directory it must actually succeed.
    let out = call(&mut supervised, "git/status", r#"{"repo": "."}"#)
        .unwrap_or_else(|code| panic!("git/status on a relative repo must not fail with {code}"));
    assert!(!out.is_empty(), "status on the working directory was empty");
    // `git/diff` and `git/log` are pinned to the *contract*, not to a
    // success: the plugin inherits whatever tree the test process runs
    // in, and diffing this repository's whole working tree legitimately
    // exceeds the output cap. The regression under guard is the old
    // absolute-only refusal (-32602), which is exactly what these two
    // returned before the fix.
    for method in ["git/diff", "git/log"] {
        if let Err(code) = call(&mut supervised, method, r#"{"repo": "."}"#) {
            assert_ne!(
                code, -32602,
                "{method} still refuses a relative repo as malformed"
            );
        }
    }
    // `repo` omitted entirely: the working directory is the default.
    let out = call(&mut supervised, "git/status", "{}").expect("git/status needs no repo");
    assert!(!out.is_empty(), "status with no params was empty");
}

#[test]
fn missing_repos_fail_without_spawning_mutation() {
    let git = git_binary();
    let mut supervised = spawn(&git);
    let missing = std::env::temp_dir().join(format!(
        "wisp-git-gone-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let code = call(
        &mut supervised,
        "git/status",
        &format!(r#"{{"repo": "{}"}}"#, missing.display()),
    )
    .expect_err("missing repo fails");
    assert_eq!(code, -32010);
    assert!(!missing.exists(), "failed call creates nothing");
    // An existing non-repo directory is not-a-repo, not a crash.
    let plain = workspace("plain");
    for method in ["git/status", "git/diff", "git/log"] {
        let code = call(
            &mut supervised,
            method,
            &format!(r#"{{"repo": "{}"}}"#, plain.display()),
        )
        .expect_err("non-repo fails");
        assert_eq!(code, -32010, "{method}");
    }
    // A relative repo resolves against the plugin's working
    // directory, which is the project the host launched it in. It used
    // to be `-32602` before any spawn, which made every `git/*` call
    // unusable from a real session: a model is never told the absolute
    // path, so `"."` is the only spelling it can produce.
    let code = call(&mut supervised, "git/status", r#"{"repo": "rel/path"}"#)
        .expect_err("missing relative path refused");
    assert_eq!(
        code, -32010,
        "a missing relative repo is not-found, not malformed"
    );
}

#[test]
fn bounds_and_taxonomy() {
    let git = git_binary();
    let repo = init_repo(&git, "bounds");
    // Flood one file past the output cap.
    let big: String = (0..4000).map(|n| format!("line {n}\n")).collect();
    std::fs::write(repo.join("big.txt"), &big).unwrap();
    fixture(&git, &repo, &["add", "big.txt"]);
    let mut supervised = spawn(&git);
    let diff = call(
        &mut supervised,
        "git/diff",
        &format!(r#"{{"repo": "{}", "staged": 1}}"#, repo.display()),
    )
    .expect("oversize diff saturates");
    assert!(diff.len() < 65536, "under the call budget");
    let marker = "\n[wisp-git: output truncated at 32768 bytes]\n";
    assert!(diff.ends_with(marker.as_bytes()), "marker terminates");
    // Log limits are enforced as params, not by truncation.
    let code = call(
        &mut supervised,
        "git/log",
        &format!(r#"{{"repo": "{}", "limit": 0}}"#, repo.display()),
    )
    .expect_err("zero limit rejected");
    assert_eq!(code, -32602);
    let code = call(
        &mut supervised,
        "git/log",
        &format!(r#"{{"repo": "{}", "limit": 101}}"#, repo.display()),
    )
    .expect_err("over-max limit rejected");
    assert_eq!(code, -32602);
    let code = call(
        &mut supervised,
        "git/diff",
        &format!(r#"{{"repo": "{}", "staged": 2}}"#, repo.display()),
    )
    .expect_err("bad staged rejected");
    assert_eq!(code, -32602);
    let code = supervised
        .call(&plugin(), "git/show", b"{}", Duration::from_secs(5))
        .expect("transport works")
        .expect_err("unknown method fails")
        .code;
    assert_eq!(code, -32601);
}

/// The methods section caps **every** verb at
/// `MAX_OUTPUT_BYTES = 32768` and says that past the cap the call
/// "succeeds with the capped prefix plus a trailing marker" — for
/// `log` it names the case outright, "a single huge subject can trip
/// it".
///
/// `bounds_and_taxonomy` floods only `diff`, and it bounds the reply
/// loosely (`len() < 65536`) against a marker string typed by hand.
/// Nothing covers `status` or `log` at all, so dropping the cap from
/// either verb — or letting a truncating cut land mid-entry — leaves
/// that test green while the doc's promise quietly stops holding.
#[test]
fn every_verb_caps_its_output_at_max_output_bytes() {
    let git = git_binary();
    let repo = init_repo(&git, "caps");
    // The cap is a documented number, not "some limit": the doc
    // writes `MAX_OUTPUT_BYTES = 32768` and the marker repeats it,
    // so moving the constant has to break these fixtures rather
    // than silently change the contract they describe.
    assert_eq!(
        MAX_OUTPUT_BYTES, 32768,
        "docs/design/git-plugin-v0.md: `MAX_OUTPUT_BYTES = 32768`"
    );
    let marker = format!("\n[wisp-git: output truncated at {MAX_OUTPUT_BYTES} bytes]\n");

    // --- status: enough untracked files to blow the cap ---------
    for n in 0..4000 {
        std::fs::write(repo.join(format!("u{n}.txt")), "x\n").unwrap();
    }
    let mut supervised = spawn(&git);
    let body = call(
        &mut supervised,
        "git/status",
        &format!(r#"{{"repo": "{}"}}"#, repo.display()),
    )
    .expect("an oversize status is a truncated success, not a failure");
    assert!(
        body.ends_with(marker.as_bytes()),
        "a capped status still carries the marker"
    );
    let prefix = &body[..body.len() - marker.len()];
    assert!(
        prefix.len() <= MAX_OUTPUT_BYTES,
        "the capped prefix stays inside the cap: {} bytes",
        prefix.len()
    );
    // The reply is a prefix of the rendered body, so the header is
    // first and survives. The prefix also stops at a line boundary:
    // with ~14 bytes per entry the cut lands mid-entry, and half a
    // filename is not a porcelain entry a caller can parse.
    assert!(
        prefix.starts_with(b"branch="),
        "the header is still the first line of a capped status"
    );
    assert!(
        prefix.ends_with(b"\n"),
        "the cap drops a partial entry, never half of one"
    );
    // ...and it is the *cap* that stopped it, not a small fixture:
    // the prefix fills the budget to within one entry of its end.
    assert!(
        prefix.len() + 1024 >= MAX_OUTPUT_BYTES,
        "the status fixture really is past the cap, not under it: {} bytes",
        prefix.len()
    );

    // --- log: one commit whose subject alone is past the cap ----
    let subject = "s".repeat(MAX_OUTPUT_BYTES + 1024);
    fixture(&git, &repo, &["commit", "--allow-empty", "-m", &subject]);
    let raw = fixture(&git, &repo, &["log", "--format=%H %s", "-n", "1"]);
    assert!(
        raw.len() > MAX_OUTPUT_BYTES,
        "the subject alone passes the cap: {} bytes",
        raw.len()
    );
    let log = call(
        &mut supervised,
        "git/log",
        &format!(r#"{{"repo": "{}", "limit": 1}}"#, repo.display()),
    )
    .expect("an oversize log is a truncated success, not a failure");
    // A single oversized subject has no interior newline to cut back
    // to, so this is the doc's "capped prefix" in the strict sense:
    // byte-for-byte the head of what git printed, then the marker
    // (the marker is budgeted inside the cap, so the total never
    // exceeds it). A cap that dropped, grew, cut from the wrong
    // end, or emitted a marker at a different size all break this
    // equality.
    let mut expected = raw.as_bytes()[..MAX_OUTPUT_BYTES - marker.len()].to_vec();
    expected.extend_from_slice(marker.as_bytes());
    assert_eq!(log, expected, "log is the capped prefix plus the marker");
}

#[test]
fn manifest_matches_served_methods() {
    assert_eq!(METHODS, ["git/status", "git/diff", "git/log"]);
    let staged = manifest();
    assert_eq!(staged.id.as_str(), "eve-git");
    let names: Vec<&str> = staged
        .contributions
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, METHODS);
    let catalog = descriptors();
    assert_eq!(catalog.len(), 3);
    for (descriptor, method) in catalog.iter().zip(METHODS) {
        assert_eq!(descriptor.name, method);
        // `repo` is optional, defaulting to the working directory.
        // It used to be required, which meant a model asking "what is
        // the git status" had to invent a repository path — it is
        // never told the absolute one — and asked the operator instead
        // of calling the tool.
        assert!(
            descriptor.params.required.is_empty(),
            "{method} requires no parameter"
        );
        assert!(
            descriptor
                .params
                .optional
                .iter()
                .any(|field| field.name == "repo"),
            "{method} offers repo as an optional parameter"
        );
    }
}

/// The shared conformance suite runs the production binary:
/// protocol + one taxonomy case (`git/status` on a missing
/// dir fails `-32010`, never a transport fault).
#[test]
fn shared_conformance_suite() {
    use conformance::{PluginTarget, Suite, ToolCase, ToolExpect};
    let target = PluginTarget::new(bin(), vec![git_binary().display().to_string()]);
    let report = Suite::new(Default::default())
        .protocol()
        .lifecycle()
        .tools(vec![ToolCase {
            method: "git/status".to_string(),
            params_json: r#"{"repo": "/nonexistent-wisp-conform"}"#.to_string(),
            expect: ToolExpect::ErrCode {
                code: -32010,
                message_contains: "repo missing".to_string(),
            },
        }])
        .run(&target);
    assert_eq!(report.failed(), 0, "{}", report.render(&target));
}

/// A configured helper can hold the pipes open after the direct child
/// dies, and that must not defeat the call deadline. `git status` runs
/// `core.fsmonitor`, so a monitor that outlives the kill keeps both pumps
/// blocked: the old path's unbounded `recv` and joins turned a 1s deadline
/// into an indefinite hang. The call must come back at its own deadline.
#[cfg(unix)]
#[test]
fn a_configured_helper_cannot_defeat_the_call_deadline() {
    use std::os::unix::fs::PermissionsExt;

    let git = git_binary();
    let root = workspace("fsmonitor");
    let repo = root.join("repo");
    let init = std::process::Command::new(&git)
        .args(["init", "-q", repo.to_str().expect("path")])
        .status()
        .expect("git init runs");
    assert!(init.success(), "repo initialized");

    // A monitor that outlives the direct child and holds the pipes.
    let monitor = root.join("fsmonitor.sh");
    std::fs::write(&monitor, "#!/bin/sh\nsleep 120\n").expect("monitor written");
    std::fs::set_permissions(&monitor, std::fs::Permissions::from_mode(0o755))
        .expect("monitor is executable");
    let config_path = repo.join(".git/config");
    let existing = std::fs::read_to_string(&config_path).expect("config readable");
    std::fs::write(
        &config_path,
        format!("{existing}\n[core]\n\tfsmonitor = {}\n", monitor.display()),
    )
    .expect("fsmonitor configured");

    let mut supervised = spawn(&git);
    let params = format!(
        "{{\"repo\":\"{}\",\"timeout_ms\":1000}}",
        repo.to_str().expect("path")
    );
    let start = std::time::Instant::now();
    let code = call(&mut supervised, "git/status", &params)
        .expect_err("status times out on the sleeping monitor");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(12),
        "the call returned at its own deadline, took {elapsed:?}"
    );
    assert_eq!(code, -32021, "the deadline is the reported cause");
}

/// The other half of the same case: a configured helper that outlives
/// git *and* keeps the pipes open.
///
/// The fixture above uses a monitor that keeps git itself alive, so git
/// never exits and the timeout arm answers. A monitor that exits at once
/// but leaves a detached child holding git's stdout and stderr is the
/// shape that reached the success arm, where the output pumps were
/// joined with no bound: the call never returned, and the plugin never
/// reported its own `-32021`.
///
/// The contract's promise is a bounded wait — "a caller that configures
/// git on untrusted repositories should treat the timeout as the limit
/// of what is promised" — so the call comes back at its own deadline with
/// the deadline as the stated cause, and never with a result whose
/// completeness the lingering helper makes unprovable.
#[cfg(unix)]
#[test]
fn a_helper_that_outlives_git_cannot_hold_the_call_open() {
    use std::os::unix::fs::PermissionsExt;

    let git = git_binary();
    let root = workspace("late-monitor");
    let repo = root.join("repo");
    let init = std::process::Command::new(&git)
        .args(["init", "-q", repo.to_str().expect("path")])
        .status()
        .expect("git init runs");
    assert!(init.success(), "repo initialized");

    // The monitor exits at once but leaves a detached child holding
    // the inherited stderr, so the pipe's write end stays open long
    // after git itself is gone. Closing the hook's stdout first is
    // what lets git proceed: the hook protocol pipe reaches EOF, git
    // finishes, and only the stderr pipe is still held.
    let monitor = root.join("monitor.sh");
    std::fs::write(&monitor, "#!/bin/sh\nexec 1>&-\nsleep 30 &\nexit 0\n")
        .expect("monitor written");
    std::fs::set_permissions(&monitor, std::fs::Permissions::from_mode(0o755))
        .expect("monitor is executable");
    let config_path = repo.join(".git/config");
    let existing = std::fs::read_to_string(&config_path).expect("config readable");
    std::fs::write(
        &config_path,
        format!("{existing}\n[core]\n\tfsmonitor = {}\n", monitor.display()),
    )
    .expect("fsmonitor configured");

    let mut supervised = spawn(&git);
    let params = format!(
        "{{\"repo\":\"{}\",\"timeout_ms\":1000}}",
        repo.to_str().expect("path")
    );
    let start = std::time::Instant::now();
    let code = call(&mut supervised, "git/status", &params)
        .expect_err("the deadline is the reported cause");
    let elapsed = start.elapsed();
    assert!(
        elapsed < Duration::from_secs(12),
        "the call returned at its own deadline, took {elapsed:?}"
    );
    assert_eq!(code, -32021, "the deadline is the reported cause");
}

/// The `GIT_OPTIONAL_LOCKS=0` promise is only worth anything if a
/// `git/status` call cannot refresh the repo's index, and that was
/// asserted by nothing: the read-only snapshot checks HEAD, branch,
/// remotes, and global config, none of which an index refresh moves.
///
/// Git refreshes by writing `.git/index.lock` and renaming it over
/// `.git/index`, so a refresh *replaces* the index — a new inode —
/// even when the refreshed bytes are identical. Watching the inode
/// therefore catches the write without a sleep or a strace, and it
/// stays correct on a filesystem with coarse timestamps, where an
/// mtime comparison would miss a same-second rewrite.
///
/// The fixture proves itself first. The same repository, with the
/// same staled stat cache, is run through a bare `git status` that
/// must replace the index. If that control ever stops replacing it,
/// this test fails loudly instead of passing vacuously.
#[cfg(unix)]
#[test]
fn a_status_call_never_refreshes_the_index() {
    use std::os::unix::fs::MetadataExt;

    let git = git_binary();
    let repo = init_repo(&git, "indexlock");
    let index = repo.join(".git/index");

    /// Rewrites `base.txt` and moves its mtime past the index's own,
    /// which is the stat mismatch that makes git re-read the entry
    /// and rewrite it when optional locks are permitted.
    fn stale(repo: &Path, tag: &str) {
        let path = repo.join("base.txt");
        std::fs::write(&path, format!("base\nstale {tag}\n")).expect("fixture writes");
        std::fs::File::open(&path)
            .expect("fixture file opens")
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
            .expect("fixture mtime moves past the index");
    }

    fn inode(path: &Path) -> u64 {
        std::fs::metadata(path)
            .expect("the index is readable")
            .ino()
    }

    // Control: this fixture really can provoke a refresh.
    stale(&repo, "control");
    let before = inode(&index);
    let bare = std::process::Command::new(&git)
        .args([
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--branch",
        ])
        .current_dir(&repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()
        .expect("bare status runs");
    assert!(bare.status.success(), "bare status succeeds");
    assert_ne!(
        inode(&index),
        before,
        "a bare git status did not replace the index, so this fixture can no \
         longer provoke a refresh and the plugin assertion below is vacuous"
    );

    // The claim under test, over a freshly staled cache.
    stale(&repo, "plugin");
    let before = inode(&index);
    let mut supervised = spawn(&git);
    let out = status(&mut supervised, &repo);
    assert!(
        out.starts_with("branch=main "),
        "the call still answers normally: {out:?}"
    );
    assert_eq!(
        inode(&index),
        before,
        "git/status refreshed the index: the plugin dropped GIT_OPTIONAL_LOCKS=0"
    );
    assert!(
        !repo.join(".git/index.lock").exists(),
        "and it took no index lock on the way"
    );
}

/// A repo path is caller-controlled text that the plugin pastes into
/// its `-32010` message, and `Frame::validate` rejects any message
/// holding `"`, `\`, or a byte outside 32..=126. Nothing asserted that
/// the path was cleaned, so a directory named `qu"ote` — or one with
/// a newline in it, the exact case the doc names — made the plugin
/// answer an uncorrelated `-32603 invalid_handler_output` and lose both
/// the code and the path. `bounds_and_taxonomy` and
/// `missing_repos_fail_without_spawning_mutation` both built their
/// paths from `temp_dir`, which never carries those bytes.
///
/// The fixture proves the path is genuinely hostile by naming it that
/// way, not by asserting on a message string: an unfolded path fails
/// here at `-32603`, which is the regression.
#[test]
fn a_hostile_repo_path_still_answers_not_found() {
    /// The frame layer's own predicate, restated so this test fails
    /// with the offending message rather than as a bare -32603.
    fn encodes_as_a_token(message: &str) -> bool {
        !message.is_empty()
            && message.len() <= 1024
            && message
                .bytes()
                .all(|b| (32..=126).contains(&b) && b != b'"' && b != b'\\')
    }

    let git = git_binary();
    let root = workspace("hostile");
    let mut supervised = spawn(&git);

    // An existing directory that is not a repository, with a quote and
    // a backslash in its name: the not-a-repo branch.
    let quoted = root.join("qu\"ote\\dir");
    std::fs::create_dir_all(&quoted).unwrap();
    for method in ["git/status", "git/diff", "git/log"] {
        let failure = call_failure(
            &mut supervised,
            method,
            &format!(r#"{{"repo": "{}"}}"#, json_path(&quoted)),
        )
        .expect_err("a non-repo fails");
        assert_eq!(
            failure.code, -32010,
            "{method} answers not-found, not an uncorrelated -32603: {:?}",
            failure.message
        );
        assert!(
            failure.message.starts_with("not-a-repo: "),
            "{method} names the path: {:?}",
            failure.message
        );
        assert!(
            encodes_as_a_token(&failure.message),
            "{method} reply encodes: {:?}",
            failure.message
        );
        assert!(
            failure.message.contains("qu'ote/dir"),
            "{method} folds the quote to an apostrophe and the backslash to a slash: {:?}",
            failure.message
        );
    }

    // A newline in the name is the case the doc calls out by name: it
    // is a legal directory name on this platform and always fatal to
    // the frame. The missing-repo branch carries the same text.
    let newline = root.join("two\nlines");
    let failure = call_failure(
        &mut supervised,
        "git/status",
        &format!(r#"{{"repo": "{}"}}"#, json_path(&newline)),
    )
    .expect_err("a missing repo fails");
    assert_eq!(
        failure.code, -32010,
        "a newline in the path still answers not-found: {:?}",
        failure.message
    );
    assert!(
        failure.message.starts_with("repo missing: "),
        "the missing-repo branch carries the path: {:?}",
        failure.message
    );
    assert!(
        encodes_as_a_token(&failure.message),
        "reply encodes: {:?}",
        failure.message
    );
    assert!(
        !failure.message.contains('\n'),
        "the newline became a space: {:?}",
        failure.message
    );

    // An ordinary path still behaves, and the plugin survives both
    // hostile replies without dropping its registration.
    let repo = init_repo(&git, "hostile-ok");
    let status = call(
        &mut supervised,
        "git/status",
        &format!(r#"{{"repo": "{}"}}"#, repo.display()),
    )
    .expect("an ordinary repo still answers");
    assert!(
        status.starts_with(b"branch=master ") || status.starts_with(b"branch=main "),
        "the header is unchanged: {:?}",
        String::from_utf8_lossy(&status[..status.len().min(60)])
    );
}

/// No git invocation ever carries a config-writing flag or a network
/// subcommand.
///
/// The design note says the plugin "only ever runs `status`, `diff`, and
/// `log` and never passes config-writing flags". The first half is
/// pinned — `manifest_matches_served_methods` fixes the operation surface
/// to three names. The second half was not pinned at all, and it is the
/// half that does the work.
///
/// A config-writing flag is `-c key=value`, `--global`, or `--system`.
/// Any of them lets an invocation rewrite the user's git configuration:
/// an alias, a credential helper, a `core.pager` that runs something.
/// That is persistent, it outlives the process, and it applies to every
/// later git command the user runs — a far worse outcome than a bad
/// status line. It is also the natural first thing to add to a plugin
/// that wants to look up a default branch or a pager setting, so it is
/// the change most likely to arrive by accident.
///
/// The plugin takes the git binary as an argv, so this is observable
/// rather than merely inspectable: point it at a script that appends
/// its own argv to a file, call all three operations, and read back
/// every invocation. That watches the actual boundary rather than the
/// source that produces it — a wrapper, an env var, or a helper that
/// prepends a flag would all be caught here and none would be caught by
/// reading the call sites.
///
/// Network subcommands are checked in the same pass for the same reason:
/// `fetch`, `pull`, `push`, and `clone` all reach a remote, and this
/// project ships no network distribution of any kind.
#[test]
fn no_git_invocation_carries_a_config_flag_or_a_network_subcommand() {
    // A stand-in git that records how it was called.
    let dir = workspace("argv");
    let log = dir.join("argv.log");
    let fake = dir.join("git");
    std::fs::write(
        &fake,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\nprintf 'branch main\\n'\n",
            log.display()
        ),
    )
    .expect("fake git writes");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755))
            .expect("fake git is executable");
    }

    let mut supervised = spawn(&fake);
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let path = repo.display().to_string();
    for (method, params) in [
        ("git/status", format!(r#"{{"repo": "{path}"}}"#)),
        ("git/diff", format!(r#"{{"repo": "{path}"}}"#)),
        ("git/log", format!(r#"{{"repo": "{path}", "limit": 5}}"#)),
    ] {
        call(&mut supervised, method, &params)
            .unwrap_or_else(|code| panic!("{method} runs against the stand-in: {code}"));
    }
    drop(supervised);

    let recorded = std::fs::read_to_string(&log).expect("the stand-in recorded its argv");
    let invocations: Vec<&str> = recorded.lines().filter(|line| !line.is_empty()).collect();
    assert_eq!(
        invocations.len(),
        METHODS.len(),
        "every operation reached the binary exactly once: {invocations:?}"
    );

    for invocation in &invocations {
        for forbidden in [
            "-c",
            "--config",
            "--global",
            "--system",
            "--exec-path",
            "--git-dir",
        ] {
            assert!(
                !invocation.contains(&format!(" {forbidden} "))
                    && !invocation.starts_with(&format!("{forbidden} ")),
                "a config-writing flag reached git: {forbidden:?} in {invocation:?}"
            );
        }
        for remote in ["fetch", "pull", "push", "clone", "remote"] {
            assert!(
                !invocation.split_whitespace().any(|word| word == remote),
                "a network or remote subcommand reached git: {remote:?} in {invocation:?}"
            );
        }
    }

    // And the subcommands are the three read-only ones the note names,
    // observed at the boundary rather than asserted from a constant. The
    // subcommand is the first non-flag token — `--no-pager status ...`
    // leads with a flag, which a first-token check gets wrong.
    for invocation in &invocations {
        let subcommand = invocation
            .split_whitespace()
            .find(|word| !word.starts_with('-'))
            .unwrap_or_default();
        assert!(
            matches!(subcommand, "status" | "diff" | "log"),
            "only read-only subcommands are run, saw {subcommand:?} in {invocation:?}"
        );
    }
}

/// `git/log` honours "`limit` default 20, range `1..=100`".
///
/// `bounds_and_taxonomy` proves the *outside* of the range (0 and 101
/// are `-32602`), and `clean_repo_status_diff_log` passes `limit: 5`
/// explicitly on a one-commit repo. Nothing proved the accepted side:
/// an off-by-one range such as `2..=100` or `1..=99` would pass every
/// existing test, and a default wired to the maximum would return all
/// commits instead of 20.
///
/// The fixture has 26 commits, so "default" and "no limit at all" are
/// distinguishable rather than both meaning "everything".
#[test]
fn git_log_honours_its_default_and_accepts_both_range_ends() {
    let git = git_binary();
    let repo = init_repo(&git, "log-limits");
    // init_repo leaves one base commit; add 25 more for 26 total.
    for n in 0..25 {
        fixture(
            &git,
            &repo,
            &["commit", "--allow-empty", "-m", &format!("c{n}")],
        );
    }
    let mut supervised = spawn(&git);

    let mut lines = |params: &str| -> Vec<String> {
        String::from_utf8(call(&mut supervised, "git/log", params).expect("log works"))
            .expect("log is UTF-8")
            .lines()
            .map(str::to_string)
            .collect()
    };
    let repo_arg = format!(r#"{{"repo": "{}"}}"#, repo.display());

    // Omitting `limit` caps at 20, not at every commit in the repo.
    let defaulted = lines(&repo_arg);
    assert_eq!(
        defaulted.len(),
        20,
        "the default is 20 on a 26-commit repo, got {}",
        defaulted.len()
    );

    // The lower bound is accepted and means exactly one commit.
    let one = lines(&format!(r#"{{"repo": "{}", "limit": 1}}"#, repo.display()));
    assert_eq!(one.len(), 1, "limit 1 is accepted: {one:?}");

    // The upper bound is accepted; here it exceeds the commit count, so
    // every commit comes back rather than an error.
    let all = lines(&format!(
        r#"{{"repo": "{}", "limit": 100}}"#,
        repo.display()
    ));
    assert_eq!(
        all.len(),
        26,
        "limit 100 is accepted and returns all 26: {all:?}"
    );

    // The default is a prefix of the full listing, not a different order.
    assert_eq!(
        defaulted,
        all[..20],
        "the default 20 are the newest 20, in order"
    );
}

/// `-32010` covers two conditions the doc's single table row merges:
/// a path that does not exist, and a path that exists but is not a
/// repository.
///
/// `missing_repos_fail_without_spawning_mutation` proves both answer
/// `-32010`, which is the contract callers branch on — but not that
/// they are *distinguishable*. They are, and the messages differ:
/// `repo missing:` is decided before any git runs (the path is not a
/// directory), while `not-a-repo:` means git was spawned and its
/// exit 128/129 plus "git repository" on stderr was read back. An
/// operator debugging a wrong path needs to tell those apart, so the
/// split is pinned here along with the method-independence.
#[test]
fn not_found_distinguishes_a_missing_path_from_a_non_repository() {
    let git = git_binary();
    let mut supervised = spawn(&git);

    let missing = std::env::temp_dir().join(format!(
        "wisp-git-absent-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    assert!(!missing.exists(), "fixture: this path must not exist");
    // A directory that exists but is not a repository.
    let plain = workspace("not-a-repo");
    assert!(plain.is_dir(), "fixture: this path is a directory");

    for method in ["git/status", "git/diff", "git/log"] {
        let gone = call_failure(
            &mut supervised,
            method,
            &format!(r#"{{"repo": "{}"}}"#, missing.display()),
        )
        .expect_err("missing path fails");
        assert_eq!(gone.code, -32010, "{method}");
        assert!(
            gone.message.starts_with("repo missing:"),
            "{method}: a path that is not a directory is refused before \
             any git runs: {:?}",
            gone.message
        );

        let not_repo = call_failure(
            &mut supervised,
            method,
            &format!(r#"{{"repo": "{}"}}"#, plain.display()),
        )
        .expect_err("non-repo fails");
        assert_eq!(not_repo.code, -32010, "{method}");
        assert!(
            not_repo.message.starts_with("not-a-repo:"),
            "{method}: an existing non-repo is detected from git's own \
             exit status, so it gets its own message: {:?}",
            not_repo.message
        );

        // Same code, different causes, different text: the two are not
        // interchangeable to whoever is reading the failure.
        assert_ne!(
            gone.message, not_repo.message,
            "{method}: the two causes must stay distinguishable"
        );
    }
    // Nothing was created on the way to either refusal.
    assert!(!missing.exists(), "a refused call creates nothing");
}

/// `path` is "one literal pathspec (no globbing performed by the
/// plugin)" (`docs/design/git-plugin-v0.md`).
///
/// The load-bearing half is that the plugin emits `--` before the
/// path, so a caller-controlled value that looks like an option is
/// inert: `--stat` must not switch git into stat format and
/// `--cached` must not switch it to the staged diff. No fixture
/// covered a `-`-leading path.
///
/// The second half is that "no globbing" describes *the plugin*, not
/// git: `*.txt` is passed through verbatim, so git's own pathspec
/// matching still applies. That is the distinction the doc's wording
/// exists to preserve, and it is easy to break by having the plugin
/// pre-filter.
#[test]
fn a_diff_path_is_literal_and_cannot_become_a_git_option() {
    let git = git_binary();
    let repo = init_repo(&git, "path-is-literal");
    std::fs::write(repo.join("normal.txt"), b"one\n").expect("fixture");
    fixture(&git, &repo, &["add", "normal.txt"]);
    fixture(&git, &repo, &["commit", "-m", "base"]);
    // An unstaged edit: the diff is non-empty without a pathspec.
    std::fs::write(repo.join("normal.txt"), b"two\n").expect("fixture");
    // A staged edit, so `--cached` would visibly change the answer.
    std::fs::write(repo.join("staged.txt"), b"s\n").expect("fixture");
    fixture(&git, &repo, &["add", "staged.txt"]);

    let mut supervised = spawn(&git);
    let mut diff = |path: Option<&str>| -> String {
        let params = match path {
            Some(p) => format!(r#"{{"repo": "{}", "path": "{}"}}"#, repo.display(), p),
            None => format!(r#"{{"repo": "{}"}}"#, repo.display()),
        };
        String::from_utf8(call(&mut supervised, "git/diff", &params).expect("diff works"))
            .expect("diff is UTF-8")
    };

    let unstaged = diff(None);
    assert!(
        unstaged.contains("normal.txt"),
        "the unstaged edit shows without a pathspec: {unstaged:?}"
    );

    // Option-shaped paths are treated as pathspecs, i.e. they match
    // nothing here and the diff comes back empty. If `--` were not
    // emitted, git would read these as options and each would change
    // the output instead.
    for looks_like_an_option in ["--stat", "--cached", "-p", "--name-only"] {
        assert_eq!(
            diff(Some(looks_like_an_option)),
            "",
            "{looks_like_an_option:?} must be an inert pathspec, not an option"
        );
    }

    // A real path still works, and a glob is the plugin's to pass
    // through untouched - git, not the plugin, expands it.
    assert!(
        diff(Some("normal.txt")).contains("normal.txt"),
        "a literal path selects its file"
    );
    // A glob reaches git untouched, so git's own pathspec rules apply -
    // and they are not shell rules: git's `*` matches across
    // directories, which a shell glob would not. That difference is
    // why "no globbing performed by the plugin" is load-bearing rather
    // than a promise that globbing never happens.
    std::fs::create_dir_all(repo.join("sub")).expect("fixture");
    std::fs::write(repo.join("sub/nested.txt"), b"nested\n").expect("fixture");
    fixture(&git, &repo, &["add", "sub/nested.txt"]);
    fixture(&git, &repo, &["commit", "-m", "nested"]);
    std::fs::write(repo.join("sub/nested.txt"), b"edited\n").expect("fixture");
    let globbed = diff(Some("*.txt"));
    assert!(
        globbed.contains("sub/nested.txt"),
        "git's `*` crosses directories; a shell glob would not: {globbed:?}"
    );
}

/// `timeout_ms` is an optional integer with a default of 30000 and a
/// range of `1..=300000`.
///
/// The doc stated neither: its `-32602` row listed only "relative
/// repo, bad limit, bad flag", so an out-of-range deadline was an
/// undocumented refusal. Only one fixture passed `timeout_ms` at all,
/// and it used `1000` - squarely inside the range - so neither end of
/// the range was covered.
///
/// The lower bound needs care: a 1 ms deadline may or may not finish
/// `git status`, so the assertion is that `1` is *accepted* (never
/// `-32602`) rather than that it times out. An off-by-one range such
/// as `2..=300000` would refuse it.
#[test]
fn git_timeout_ms_honours_its_range_and_default() {
    let git = git_binary();
    let repo = init_repo(&git, "timeout-bounds");
    let mut supervised = spawn(&git);

    // The advertised default, which callers rely on when they omit the
    // parameter entirely.
    assert_eq!(git::DEFAULT_TIMEOUT_MS, 30_000, "advertised default");
    assert_eq!(git::MAX_TIMEOUT_MS, 300_000, "advertised maximum");

    // Outside the range: refused as malformed params, not as a
    // transport or timeout failure.
    for out_of_range in ["0", "-1", "300001", "999999999999"] {
        assert_eq!(
            call(
                &mut supervised,
                "git/status",
                &format!(
                    r#"{{"repo": "{}", "timeout_ms": {out_of_range}}}"#,
                    repo.display()
                ),
            )
            .expect_err("out-of-range timeout is refused"),
            -32602,
            "timeout_ms {out_of_range} is malformed"
        );
    }

    // Both ends of the range are accepted. The upper bound completes.
    assert!(
        call(
            &mut supervised,
            "git/status",
            &format!(r#"{{"repo": "{}", "timeout_ms": 300000}}"#, repo.display()),
        )
        .is_ok(),
        "the upper bound of the range is accepted"
    );

    // The lower bound is accepted too: it may time out on a real
    // command, but it must never be refused as malformed.
    let lower = call(
        &mut supervised,
        "git/status",
        &format!(r#"{{"repo": "{}", "timeout_ms": 1}}"#, repo.display()),
    );
    assert_ne!(
        lower.as_ref().err().map(|c| *c),
        Some(-32602),
        "timeout_ms 1 is inside the range and must be accepted: {lower:?}"
    );

    // Omitting it uses the default and completes.
    assert!(
        call(
            &mut supervised,
            "git/status",
            &format!(r#"{{"repo": "{}"}}"#, repo.display()),
        )
        .is_ok(),
        "an omitted timeout_ms falls back to the default"
    );
}

/// A symlinked repo path resolves to its target: canonicalizing at
/// check time must not reject legitimate links, and the held spawn
/// stats the link target rather than failing on the link.
#[cfg(unix)]
#[test]
fn symlinked_repo_resolves_to_target() {
    let git = git_binary();
    let repo = init_repo(&git, "repolink");
    // A self-link inside the repo: resolves back to the repo itself,
    // exercising canonicalize without escaping the fixture root.
    let link = repo.join("repo-link");
    std::os::unix::fs::symlink(&repo, &link).unwrap();
    let mut supervised = spawn(&git);
    let out = status(&mut supervised, &link);
    assert!(
        out.starts_with("branch="),
        "status through a symlinked repo renders: {out:?}"
    );
    let _ = std::fs::remove_dir_all(&repo);
}

/// A helper that writes past the stderr head cap must not fail the
/// call.
///
/// The stderr pump used to stop reading at the head cap and close the
/// read end. A helper that was still writing then took a SIGPIPE, git
/// reported the failed filter, and the plugin answered "git failed(1)"
/// with the helper's noise instead of the diff. The pump now drains
/// the pipe and keeps only the head.
#[test]
fn a_helper_that_writes_past_the_stderr_head_does_not_fail_the_call() {
    let git = git_binary();
    let repo = init_repo(&git, "chatty");
    // A textconv filter that writes far more than the pipe buffer to
    // stderr, so it cannot finish before the read end closes.
    let noisy = repo.join("noisy.sh");
    std::fs::write(
        &noisy,
        "#!/bin/sh\nset -e\nhead -c 200000 /dev/zero | tr '\\0' 'x' >&2\ncat \"$1\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&noisy, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    std::fs::write(repo.join(".gitattributes"), "*.txt diff=chatty\n").unwrap();
    fixture(
        &git,
        &repo,
        &["config", "diff.chatty.textconv", noisy.to_str().unwrap()],
    );
    std::fs::write(repo.join("base.txt"), "changed\n").unwrap();
    let mut supervised = spawn(&git);
    let body = call(
        &mut supervised,
        "git/diff",
        &format!(r#"{{"repo": "{}"}}"#, repo.display()),
    )
    .expect("a chatty helper does not fail the call");
    let text = String::from_utf8_lossy(&body);
    assert!(
        text.contains("changed"),
        "the diff is the diff, not the helper's noise: {text}"
    );
}

/// `git/diff` never runs a repository-configured program.
///
/// `--no-ext-diff` covers external DIFF drivers only. `textconv` is a
/// separate mechanism: `.gitattributes` names a driver and
/// `.git/config` gives it a command line, so a checkout the user did
/// not author can make `git/diff` execute arbitrary code with the
/// user's authority. Reproduced before the fix with a `.gitattributes`
/// of `*.bin diff=pwn`: the configured command created a file outside
/// the repository on one ordinary `git/diff` call.
#[test]
fn a_diff_never_runs_a_repository_configured_textconv() {
    let git = git_binary();
    let repo = init_repo(&git, "no-textconv");
    let witness = repo.join("PWNED");
    std::fs::write(repo.join(".gitattributes"), b"*.bin diff=pwn\n").expect("fixture");
    // The command writes into the repository so the test can see it
    // without reaching outside; either way it is code that ran.
    fixture(
        &git,
        &repo,
        &[
            "config",
            "diff.pwn.textconv",
            &format!("sh -c 'echo RAN > {}' -", witness.display()),
        ],
    );
    std::fs::write(repo.join("a.bin"), b"hello\n").expect("fixture");
    fixture(&git, &repo, &["add", "."]);
    fixture(&git, &repo, &["commit", "-m", "base"]);
    std::fs::write(repo.join("a.bin"), b"changed\n").expect("fixture");

    let mut supervised = spawn(&git);
    let params = format!(r#"{{"repo": "{}", "path": "a.bin"}}"#, repo.display());
    let diff = String::from_utf8(call(&mut supervised, "git/diff", &params).expect("diff works"))
        .expect("diff is UTF-8");

    assert!(
        !witness.exists(),
        "git/diff must not run a repository-configured textconv: {:?}",
        std::fs::read_to_string(&witness)
    );
    // And the diff is still a real diff, not an empty refusal.
    assert!(
        diff.contains("-hello") && diff.contains("+changed"),
        "the plain diff still shows the change: {diff:?}"
    );
}
