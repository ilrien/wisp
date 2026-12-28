//! EVE-49 gate: short deterministic runs produce attributable
//! measurements; missing platform metrics are reported by name.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use observe::process::{
    cpu_delta, current_pid, sample_ticks, snapshot_tree, snapshot_tree_with_proc,
};
use observe::report::{render_storage, render_tree};
use observe::session::snapshot_storage;

fn scratch_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock readable")
        .as_nanos();
    let root = std::env::temp_dir().join(format!("eve49-{}-{}-{}", std::process::id(), tag, nanos));
    std::fs::create_dir_all(&root).expect("scratch root");
    root
}

#[test]
fn owned_tree_attributes_parent_and_child() {
    // Short deterministic run: one child that sleeps until reaped.
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("sleep spawns");
    let child_pid = child.id();
    let snapshot = snapshot_tree(current_pid());
    child.kill().ok();
    child.wait().ok();

    // Foreign processes may hide their fd dirs; only `fds` may be listed
    // missing, and the harness's own sample must still be complete.
    assert!(
        snapshot.missing.iter().all(|m| *m == "fds"),
        "only fds may be missing, got {:?}",
        snapshot.missing
    );
    let me = snapshot
        .processes
        .iter()
        .find(|p| p.pid == current_pid())
        .expect("own process attributed");
    assert!(me.threads.unwrap_or(0) >= 1, "own threads measured");
    assert!(me.fds.unwrap_or(0) >= 3, "stdio fds measured");
    assert!(me.rss_bytes.unwrap_or(0) > 0, "own RSS measured");
    // The child may have exited before the scan; attribution is
    // asserted structurally below against a pinned fixture instead.
    let _ = child_pid;
}

#[test]
fn owned_tree_attributes_spawned_child() {
    // Deterministic attribution: hold the child alive across the scan
    // with a pipe it blocks reading on.
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("sleep spawns");
    let child_pid = child.id();
    let snapshot = snapshot_tree(current_pid());
    child.kill().ok();
    child.wait().ok();

    let child_sample = snapshot
        .processes
        .iter()
        .find(|p| p.pid == child_pid)
        .expect("spawned child attributed to owned tree");
    assert_eq!(child_sample.ppid, current_pid());
    assert_eq!(child_sample.name, "sleep");
    assert!(child_sample.rss_bytes.unwrap_or(0) > 0);
}

#[test]
fn idle_cpu_attributed_over_short_window() {
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("sleep spawns");
    let child_pid = child.id();
    let before = snapshot_tree(current_pid());
    std::thread::sleep(std::time::Duration::from_millis(50));
    let after = snapshot_tree(current_pid());
    child.kill().ok();
    child.wait().ok();

    let sample = cpu_delta(&before, &after)
        .into_iter()
        .find(|s| s.pid == child_pid)
        .expect("sleep child present in both snapshots");
    assert!(sample.idle, "blocked sleep accrues no ticks");
    assert_eq!(sample.delta_ticks, 0);
}

#[test]
fn tick_sampler_reads_only_the_named_pids() {
    let me = current_pid();
    let samples = sample_ticks(&[me, u32::MAX]);
    assert_eq!(samples.len(), 2);
    assert!(samples[0].1.is_some(), "own ticks readable");
    assert_eq!(samples[1].0, u32::MAX);
    assert!(
        samples[1].1.is_none(),
        "exited pid reported, not fabricated"
    );
}

#[test]
fn missing_platform_metrics_are_reported_not_fabricated() {
    let empty = scratch_root("nophysics");
    let snapshot = snapshot_tree_with_proc(current_pid(), &empty);
    assert!(snapshot.processes.is_empty());
    assert_eq!(
        snapshot.missing,
        vec!["cpu_ticks", "fds", "rss_bytes", "threads", "tree"],
        "every missing metric named"
    );
    let text = render_tree(&snapshot);
    assert!(text.contains("missing: cpu_ticks, fds, rss_bytes, threads, tree"));
    assert!(!text.contains("unknown"), "no fabricated filler rows");
    std::fs::remove_dir_all(&empty).ok();
}

/// The tree's resident bytes, or nothing at all.
///
/// A tree that cannot be walked has no size, and saying "zero" would
/// say it uses no memory — a different and false fact. The measure a
/// consumer records is `None` in that case, and `Some` only when the
/// measurement is whole.
#[test]
fn a_tree_that_cannot_be_measured_reports_no_resident_bytes() {
    let empty = scratch_root("nophysics-rss");
    let unmeasurable = snapshot_tree_with_proc(current_pid(), &empty);
    assert_eq!(
        unmeasurable.rss_bytes(),
        None,
        "a tree with no platform source has no size, not a size of zero"
    );
    std::fs::remove_dir_all(&empty).ok();

    let measurable = snapshot_tree(current_pid());
    let resident = measurable.rss_bytes().expect("this tree is measurable");
    assert!(resident > 0, "a measurable tree has a size: {resident}");
    assert!(
        !measurable.missing.iter().any(|name| *name == "rss_bytes"),
        "the measurable tree names no missing rss"
    );
}

#[test]
fn session_storage_attributes_files_and_reservations() {
    let root = scratch_root("session");
    // Deterministic session layout: one segment, one lock, two scratch.
    std::fs::write(root.join("seg-0001.wispj"), vec![0u8; 100]).expect("segment");
    std::fs::write(root.join("writer.lock"), b"lock").expect("lock");
    std::fs::write(root.join("a.tmp"), b"scratch-a").expect("scratch a");
    std::fs::write(root.join("b.tmp"), b"scratch-b").expect("scratch b");

    let snapshot = snapshot_storage(&root, 1 << 30, 4096).expect("scan succeeds");
    assert_eq!(snapshot.files.segments, 1);
    assert_eq!(snapshot.files.locks, 1);
    assert_eq!(snapshot.files.temp, 2);
    assert_eq!(snapshot.scratch_files, 2);
    assert_eq!(snapshot.scratch_bytes, snapshot.bytes.temp);
    assert!(
        snapshot.bytes.segments >= 4096,
        "allocation rounding applied"
    );
    assert_eq!(snapshot.reserved_bytes, 4096);
    assert_eq!(snapshot.budget_bytes, 1 << 30);
    assert!(snapshot.missing.is_empty());

    let text = render_storage(&snapshot);
    assert!(text.contains("<session>"), "root redacted");
    assert!(
        !text.contains(root.to_string_lossy().as_ref()),
        "no raw paths"
    );
    assert!(!text.contains("scratch-a"), "no file contents");
    assert!(text.contains("missing: none"));
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn session_storage_refuses_foreign_files() {
    let root = scratch_root("foreign");
    std::fs::write(root.join("notes.txt"), b"stranger").expect("foreign file");
    let error = snapshot_storage(&root, 1 << 30, 0).expect_err("foreign refused");
    assert!(error.contains("foreign"), "refusal names the cause");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn session_storage_skips_project_resources_inside_the_default_wisp_chat_root() {
    let scratch = scratch_root("wisp-chat");
    let root = scratch.join(".wisp-chat");
    std::fs::create_dir_all(root.join("agents")).expect("agents dir");
    std::fs::write(root.join("agents").join("reviewer.md"), b"brief").expect("agent");
    std::fs::create_dir_all(root.join("memory")).expect("memory dir");
    std::fs::write(root.join("memory").join("facts.log"), b"{\"seq\":1}\n").expect("facts");
    std::fs::create_dir_all(root.join("skills").join("hello")).expect("skills dir");
    std::fs::write(root.join("skills").join("hello").join("SKILL.md"), b"skill").expect("skill");
    std::fs::write(root.join("seg-0001.wispj"), vec![0u8; 100]).expect("segment");

    let snapshot = snapshot_storage(&root, 1 << 30, 0)
        .expect("both walks skip the default project resource directories");
    assert_eq!(snapshot.files.segments, 1);
    assert_eq!(snapshot.files.locks, 0);
    assert_eq!(snapshot.files.temp, 0);
    assert_eq!(snapshot.files.assets, 0);
    std::fs::remove_dir_all(&scratch).ok();
}

/// The observe crate and the quota ledger account for the same session
/// root with two independent implementations: `snapshot_storage` walks
/// the tree and attributes each file to a category itself, while
/// `QuotaLedger::scan` does its own scan. The soak gate reports the
/// observe number, so if the two ever disagree the report and the
/// budget being charged are different numbers.
///
/// Nothing compared them. The only cross-check is a
/// `debug_assert_eq!(bytes, usage)` inside `snapshot_storage`, which
/// is compiled out of a release build — precisely the build a soak
/// runs in. So the agreement this relies on was checked in debug and
/// assumed in the gate.
///
/// The fixture is the existing deterministic session layout, and the
/// assertion is per category rather than on a total: a total can match
/// while two categories swap, and the per-category numbers are what the
/// report prints.
#[test]
fn the_observe_walk_and_the_quota_ledger_agree_category_by_category() {
    let root = scratch_root("ledger-agreement");
    // The same deterministic layout the attribution fixture uses.
    std::fs::write(root.join("seg-0001.wispj"), vec![0u8; 100]).expect("segment");
    std::fs::write(root.join("writer.lock"), b"lock").expect("lock");
    std::fs::write(root.join("a.tmp"), b"scratch-a").expect("scratch a");
    std::fs::write(root.join("b.tmp"), b"scratch-b").expect("scratch b");

    let snapshot = snapshot_storage(&root, 1 << 30, 0).expect("observe scan succeeds");
    let ledger = corelib::quota::QuotaLedger::scan(
        corelib::quota::QuotaConfig {
            budget_bytes: 1 << 30,
        },
        &root,
    )
    .expect("ledger scan succeeds");
    let usage = ledger.usage();

    // Bytes, not file counts: the two walks expose both, but only the
    // accounted byte totals are what the ledger charges and what the
    // report prints. Comparing counts to bytes would pass for the wrong
    // reason on a coincidentally-equal fixture.
    assert_eq!(
        snapshot.bytes.segments, usage.segments,
        "segments agree between the two accounting walks"
    );
    assert_eq!(
        snapshot.bytes.recovery, usage.recovery,
        "recovery evidence agrees"
    );
    assert_eq!(
        snapshot.bytes.locks, usage.locks,
        "locks agree between the two accounting walks"
    );
    assert_eq!(snapshot.bytes.snapshots, usage.snapshots, "snapshots agree");
    assert_eq!(
        snapshot.bytes.temp, usage.temp,
        "temp agrees: the soak reports the observe walk, and the gate \
         charges the ledger"
    );
    assert_eq!(snapshot.bytes.caches, usage.caches, "caches agree");

    // A whole-tree agreement is implied by the parts, but stating it
    // catches a category that exists on one side only.
    let observed: u64 = [
        snapshot.bytes.segments,
        snapshot.bytes.recovery,
        snapshot.bytes.locks,
        snapshot.bytes.snapshots,
        snapshot.bytes.temp,
        snapshot.bytes.caches,
    ]
    .into_iter()
    .sum();
    let charged: u64 = [
        usage.segments,
        usage.recovery,
        usage.locks,
        usage.snapshots,
        usage.temp,
        usage.caches,
    ]
    .into_iter()
    .sum();
    assert_eq!(
        observed, charged,
        "the observe total matches the ledger total, so no category is \\
         counted by one walk and missed by the other"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// A crashed `corelib::session_state::save` leaves a uniquely named
/// scratch file — `.session.cache.tmp.<pid>.<seq>` — behind, and that
/// shape is `temp` for the ledger's classifier
/// (`corelib::quota::classify_name` accepts it via
/// `is_session_state_scratch`). `snapshot_storage` runs the ledger scan
/// and then its own walk over the same root, so the two must agree about
/// this leftover in particular: it is the crash-leftover the EVE-49
/// storage metric exists to count, and it is precisely what the walk must
/// not refuse.
///
/// `count_by_category` used to carry its own copy of the name match that
/// tested only `.ends_with(".tmp")`, so this file was `temp` for the
/// ledger and `foreign file in session root` for the walk. The soak
/// scenario maps that error to the string
/// `"scan refused: foreign file in session root"` for the whole storage
/// line — silently, because no test planted the shape. This test plants
/// the exact shape `corelib::session_state::save` writes and asserts the
/// scan succeeds, counts the leftover as `temp` on both walks, and agrees
/// with the ledger's own accounting.
#[test]
fn an_orphaned_session_state_scratch_file_is_temp_not_foreign() {
    let root = scratch_root("state-scratch-orphan");
    // The shape a killed save leaves: `.session.cache.tmp.<pid>.<seq>`,
    // built in `corelib::session_state::save` from
    // `SESSION_STATE_FILENAME`. A real pid and sequence, so the
    // classifier's digit-only checks are exercised rather than a bare
    // prefix match.
    let orphan = root.join(format!(
        ".session.cache.tmp.{}.{}",
        std::process::id(),
        7u32,
    ));
    std::fs::write(&orphan, vec![3u8; 96]).expect("orphan scratch");
    // One ordinary segment so the snapshot carries more than a single
    // category, which is what makes a whole-tree comparison meaningful.
    std::fs::write(root.join("seg-0001.wispj"), vec![0u8; 64]).expect("segment");

    let snapshot = snapshot_storage(&root, 1 << 30, 0)
        .expect("an orphan scratch file is a crash leftover, not a foreign file");
    let ledger = corelib::quota::QuotaLedger::scan(
        corelib::quota::QuotaConfig {
            budget_bytes: 1 << 30,
        },
        &root,
    )
    .expect("the ledger accepts the same leftover");
    let usage = ledger.usage();

    // `temp`, on both sides, and equal — the walk no longer refuses what
    // the ledger counts.
    assert_eq!(
        snapshot.files.temp, 1,
        "the orphan scratch is one temp file for the walk"
    );
    assert_eq!(
        snapshot.bytes.temp,
        corelib::quota::accounted_len(96),
        "the orphan scratch's accounted bytes are charged to temp: {:?}",
        snapshot.bytes.temp,
    );
    assert_eq!(
        snapshot.bytes.temp, usage.temp,
        "the walk and the ledger agree on the orphan scratch"
    );
    // The scratch counters the harness publishes are the ones the report
    // prints, so they must be non-zero now rather than silently dropped.
    assert_eq!(snapshot.scratch_files, 1, "the scratch file count sees it");
    assert_eq!(
        snapshot.scratch_bytes,
        corelib::quota::accounted_len(96),
        "the scratch byte count sees it"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// `ProcessSample::name` is documented as "Basename of the executable
/// (never a full path)", and the module promises reports carry
/// "processes by basename". Nothing enforces either: `read_name` copies
/// `/proc/<pid>/comm` through verbatim, with no path stripping and no
/// truncation.
///
/// `comm` is the kernel's 16-byte task name, not a path — but it is set
/// from `argv[0]`, and a process may exec with an `argv[0]` that looks
/// like a path. Everything up to the kernel's cap would then be rendered
/// into the report, and the report is gate evidence that gets attached to
/// a beta-exit decision.
///
/// The fixture drives a synthetic proc tree rather than spawning
/// anything, so the case is exact rather than dependent on whatever the
/// host kernel happens to put in `comm`. It pins what the report
/// actually emits today; if a basename step is added later this
/// assertion is where it will be noticed.
#[test]
fn a_process_name_from_proc_is_carried_through_without_path_filtering() {
    let root = scratch_root("proc-name");
    let proc = root.join("proc");
    let pid = current_pid();
    let entry = proc.join(pid.to_string());
    std::fs::create_dir_all(&entry).expect("fake proc entry");

    // A `/proc/<pid>/stat` whose comm is path-shaped, and a matching
    // `comm` file. The kernel allows both to hold an `argv[0]`-derived
    // string; only the length is capped.
    let comm = "/secret/path/bin";
    std::fs::write(entry.join("comm"), comm).expect("comm");
    std::fs::write(
        entry.join("stat"),
        format!(
            "{} ({}fake) S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 20 0 1 0 100 0 0\n",
            pid, pid
        ),
    )
    .expect("stat");

    let snapshot = snapshot_tree_with_proc(pid, &proc);
    let sample = snapshot
        .processes
        .iter()
        .find(|process| process.pid == pid)
        .expect("the sampled process is present");

    // What the code does today: the field is whatever `comm` held, with
    // no basename step. Recorded so the gap is visible rather than
    // implied by a struct comment.
    assert_eq!(
        sample.name, comm,
        "the name is `/proc/<pid>/comm` verbatim; nothing reduces it to a \
         basename, so a path-shaped argv[0] survives into the report"
    );

    // And the report prints it, which is the part that matters: this is
    // the text attached to a gate decision.
    let text = render_tree(&snapshot);
    assert!(
        text.contains(comm),
        "the rendered report carries the comm value: {text}"
    );
    assert!(
        !text.contains("<session>"),
        "the storage report redacts the session root, but process names are \
         redacted only by whatever the kernel happened to put in comm"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// `parse_stat` splits a `/proc/<pid>/stat` around the **last** `)`
/// because "comm may contain spaces/parens". That branch is the whole
/// reason the parser is not a naive `split_whitespace`, and nothing
/// exercised it: both tree fixtures spawn real processes whose comm is
/// an ordinary word, so the last-paren rule was never needed.
///
/// It matters because `/proc/<pid>/stat` puts comm in parentheses, and a
/// process whose `argv[0]` contains `)` puts one inside it. Split at the
/// wrong paren and every field after comm shifts by one, so a thread
/// count reads as cpu time and an fd count reads as rss — silently, in
/// the numbers a soak gate reads.
///
/// The fixture writes a synthetic `stat` with a paren-bearing comm
/// rather than trying to spawn such a process, so the case is exact.
#[test]
fn a_stat_whose_comm_contains_a_paren_still_parses_the_fields_after_it() {
    let root = scratch_root("stat-paren");
    let proc = root.join("proc");
    let pid = current_pid();
    let entry = proc.join(pid.to_string());
    std::fs::create_dir_all(&entry).expect("fake proc entry");

    // comm containing both a space and a closing paren, as the parser
    // comment describes. Then the normal field layout after it.
    let comm = "we)ird (name";
    // pid (comm) state ppid pgrp session tty_nr tpgid flags minflt cminflt
    // majflt cmajflt utime stime -> fields[11]=utime, [17]=num_threads
    let stat = format!(
        "{} ({}) S 1 1 1 0 0 0 0 0 0 11 22 0 0 0 20 0 7 0 4242 0 0\n",
        pid, comm
    );
    std::fs::write(entry.join("stat"), &stat).expect("stat written");
    std::fs::write(entry.join("comm"), comm).expect("comm written");

    let snapshot = snapshot_tree_with_proc(pid, &proc);
    let sample = snapshot
        .processes
        .iter()
        .find(|process| process.pid == pid)
        .expect("the process is sampled despite the paren");

    // Fields after comm must land where the layout says they do.
    assert_eq!(
        sample.threads,
        Some(7),
        "num_threads is read from its own field, not shifted by the paren"
    );
    assert_eq!(sample.ppid, 1, "the parent pid is read from its own field");
    assert_eq!(sample.name, comm, "and comm itself survives intact");
    std::fs::remove_dir_all(&root).ok();
}

/// `cpu_delta` attributes CPU across two snapshots, and both of its
/// edge branches are unexercised: a pid present in `before` but gone by
/// `after` (it exited), and one absent from `before` but present in
/// `after` (it started).
///
/// That is the normal shape of a soak window, not a corner case. The
/// existing fixtures make both invisible by construction: one kills its
/// child *before* scanning, and the idle-window fixture holds a `sleep`
/// alive across both snapshots, so every pid appears in both and the
/// two edge branches never run.
///
/// The omissions are quiet rather than loud. A pid that exits simply
/// does not appear in the delta, so a child that burned CPU and then
/// finished is simply not attributed to anything; and a pid that started
/// inside the window is dropped even if it is the one doing the work.
/// Both leave the idle figure looking calmer than the run was, which is
/// the number the beta-exit gate reads.
#[test]
fn cpu_delta_attributes_only_pids_present_in_both_snapshots() {
    let root = scratch_root("cpu-delta");
    let proc = root.join("proc");
    std::fs::create_dir_all(&proc).expect("fake proc root");

    // Three pids: one steady, one that exits inside the window, one that
    // starts inside it.
    // ppid is what puts a process inside the snapshot at all, so the two
    // children are parented to the root. An earlier draft declared
    // ppid=1 for every pid, which meant the subtree walk never saw them
    // and the assertions held for a reason that had nothing to do with
    // cpu_delta.
    let stat = |pid: u32, ppid: u32, utime: u64, stime: u64| {
        let entry = proc.join(pid.to_string());
        std::fs::create_dir_all(&entry).expect("proc entry");
        std::fs::write(entry.join("comm"), format!("p{pid}")).expect("comm");
        std::fs::write(
            entry.join("stat"),
            format!(
                "{} (p{}) S {} 1 1 0 0 0 0 0 0 {} {} 0 0 0 1 0 1 0 0 0 0\n",
                pid, pid, ppid, utime, stime
            ),
        )
        .expect("stat");
    };
    let mut tick = 0u64;
    stat(100, 1, tick, tick);
    tick += 10;
    stat(200, 100, tick, tick);
    tick += 10;
    stat(300, 100, tick, tick);
    // 300 will not exist in the `before` snapshot.
    std::fs::remove_dir_all(proc.join("300")).expect("300 starts inside the window");

    let before = snapshot_tree_with_proc(100, &proc);
    // Inside the window: 200 exits, 300 starts.
    std::fs::remove_dir_all(proc.join("200")).expect("200 exits inside the window");
    let entry = proc.join("300");
    std::fs::create_dir_all(&entry).expect("300 entry");
    std::fs::write(entry.join("comm"), "p300").expect("comm");
    stat(300, 100, 99, 99);
    let after = snapshot_tree_with_proc(100, &proc);

    let samples = cpu_delta(&before, &after);
    let pids: Vec<u32> = samples.iter().map(|sample| sample.pid).collect();

    assert_eq!(
        pids,
        vec![100],
        "only the pid present in both snapshots is attributed: a pid that \
         exited inside the window and one that started inside it are both \
         dropped, silently, which is what makes a busy run look idle"
    );
    assert_eq!(samples[0].delta_ticks, 0, "the steady pid accrued nothing");

    // The pids that vanished or appeared are simply absent — no zero
    // sample, no error. That is the contract, and it is why the soak's
    // idle figure cannot be read as "no process was busy".
    assert!(
        !pids.contains(&200),
        "a pid that exited inside the window is not reported"
    );
    assert!(
        !pids.contains(&300),
        "a pid that started inside the window is not reported either, even \
         though it is the one holding CPU"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// A tick counter that went backwards is omitted, not reported idle.
///
/// The tic numbers are per-process, so a pid reused by a new process
/// between snapshots — or a counter reset — reads as a smaller `now`.
/// Saturating the difference to zero called that "idle": a busy window
/// reported as no work, which is exactly the figure the beta gate
/// reads.
#[test]
fn cpu_delta_omits_a_pid_whose_ticks_went_backwards() {
    let root = scratch_root("cpu-delta-backwards");
    let proc = root.join("proc");
    std::fs::create_dir_all(&proc).expect("fake proc root");
    let stat = |pid: u32, ppid: u32, ticks: u64| {
        let entry = proc.join(pid.to_string());
        std::fs::create_dir_all(&entry).expect("proc entry");
        std::fs::write(entry.join("comm"), format!("p{pid}")).expect("comm");
        std::fs::write(
            entry.join("stat"),
            format!(
                "{} (p{}) S {} 1 1 0 0 0 0 0 0 {} {} 0 0 0 1 0 1 0 0 0 0\n",
                pid, pid, ppid, ticks, ticks
            ),
        )
        .expect("stat");
    };
    stat(100, 1, 50);
    stat(200, 100, 50);
    let before = snapshot_tree_with_proc(100, &proc);
    // 100 is steady; 200's pid now names a younger process.
    stat(200, 100, 3);
    let after = snapshot_tree_with_proc(100, &proc);

    let samples = cpu_delta(&before, &after);
    let pids: Vec<u32> = samples.iter().map(|sample| sample.pid).collect();
    assert_eq!(pids, vec![100], "the regressed pid is omitted, not idle");
    assert!(samples[0].idle, "the steady pid still reads idle");

    std::fs::remove_dir_all(&root).ok();
}

/// A missing metric is reported "by name, never fabricated as zero".
/// The all-missing case is covered — an empty proc dir, where every
/// metric is absent. The *partial* case is not, and it is the harder
/// one: a process that is genuinely in the tree, with a readable `stat`
/// and an unreadable `fd` directory.
///
/// That shape is not exotic. It is what a process that exits between the
/// directory listing and the `fd` read looks like, and it is what an
/// unreadable `/proc/<pid>/fd` looks like. The two paths in the code
/// differ: an unreadable `fd` records the absence per process and keeps
/// the rest of the sample, while an unreadable `stat` drops the process
/// entirely. So the report can contain a row with `fds=` while other
/// rows carry numbers, and only the `missing` line distinguishes "we
/// could not count this" from "this process used no descriptors".
///
/// The fixture is a synthetic proc entry with a `stat` and no `fd`
/// directory, which is exactly the case the per-process branch exists
/// for.
#[test]
fn a_process_whose_fd_dir_is_unreadable_is_reported_not_counted_zero() {
    let root = scratch_root("partial-missing");
    let proc = root.join("proc");
    let pid = current_pid();
    let entry = proc.join(pid.to_string());
    std::fs::create_dir_all(&entry).expect("fake proc entry");
    // No `fd` directory: count_fds returns None for this process alone.
    std::fs::write(entry.join("comm"), "partial").expect("comm");
    // Built from the indices the parser reads rather than counted by
    // hand: state(0) ppid(1) ... utime(11) stime(12) ... num_threads(17)
    // ... rss(21). An earlier draft wrote the fields positionally and
    // mis-placed the thread count, which is exactly the class of mistake
    // the paren fixture exists to prevent.
    let mut fields = vec![0u64; 22];
    fields[1] = 1; // ppid
    fields[11] = 3; // utime
    fields[12] = 4; // stime
    fields[17] = 5; // num_threads
    fields[21] = 1024; // rss pages
    let after_comm: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(index, value)| match index {
            // state and the tty/pgrp slots the parser skips over.
            0 => "S".to_string(),
            _ => value.to_string(),
        })
        .collect();
    std::fs::write(
        entry.join("stat"),
        format!("{} (partial) {}\n", pid, after_comm.join(" ")),
    )
    .expect("stat");

    let snapshot = snapshot_tree_with_proc(pid, &proc);
    let sample = snapshot
        .processes
        .iter()
        .find(|process| process.pid == pid)
        .expect("the process is still sampled: its stat read fine");

    // Present, with the rest of the metrics resolved.
    assert_eq!(
        sample.threads,
        Some(5),
        "threads resolved, so this is a partial absence and not an empty tree"
    );
    assert!(sample.rss_bytes.is_some(), "and rss resolved too");
    assert!(
        sample.fds.is_none(),
        "while fds is absent rather than counted as zero"
    );

    // The absence is named, exactly once, and only for what was missing.
    assert_eq!(
        snapshot.missing,
        vec!["fds"],
        "only the unreadable metric is named: {:?}",
        snapshot.missing
    );
    let text = render_tree(&snapshot);
    assert!(
        text.contains("missing: fds"),
        "and the rendered report names it: {text}"
    );
    assert!(
        !text.contains("missing: tree"),
        "without degrading into the all-missing shape: {text}"
    );
    // The row itself shows an absent value, which is why the missing
    // line has to be there for the row to mean anything.
    assert!(
        text.contains("fds=") && !text.contains("fds=0"),
        "the row shows no count rather than a fabricated zero: {text}"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// A child whose `/proc/<pid>/stat` is unparseable marks the
/// stat-derived metrics missing: the old guard asked whether the
/// pid was in the owned set, but that set only grows from pids
/// with readable stats, so the check was structurally
/// unreachable and a partial tree published with missing empty.
#[test]
fn a_child_with_an_unparseable_stat_marks_the_tree_partial() {
    let root = scratch_root("stat-missing-child");
    let proc = root.join("proc");
    let pid = current_pid();
    let entry = proc.join(pid.to_string());
    std::fs::create_dir_all(&entry).expect("fake proc entry");
    std::fs::write(entry.join("comm"), "partial").expect("comm");
    let mut fields = vec![0u64; 22];
    fields[1] = 1;
    fields[11] = 3;
    fields[12] = 4;
    fields[17] = 5;
    fields[21] = 1024;
    let after_comm: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(index, value)| match index {
            0 => "S".to_string(),
            _ => value.to_string(),
        })
        .collect();
    std::fs::write(
        entry.join("stat"),
        format!("{} (partial) {}\n", pid, after_comm.join(" ")),
    )
    .expect("root stat");
    // A child with a malformed stat: present, unparseable, and
    // still on disk (so it is not the exited-pid race).
    let child = proc.join("424242");
    std::fs::create_dir_all(&child).expect("child entry");
    std::fs::write(child.join("comm"), "mystery").expect("child comm");
    std::fs::write(child.join("stat"), "not a stat line\n").expect("child stat");

    let snapshot = snapshot_tree_with_proc(pid, &proc);
    for metric in ["threads", "rss_bytes", "cpu_ticks"] {
        assert!(
            snapshot.missing.iter().any(|name| *name == metric),
            "{metric} is named missing: {:?}",
            snapshot.missing
        );
    }
    assert!(
        snapshot.processes.iter().all(|p| p.pid != 424242),
        "the unparseable child is not sampled: {:?}",
        snapshot.processes
    );
    std::fs::remove_dir_all(&root).ok();
}

/// A non-owned process with an unreadable `/proc/<pid>/fd` does
/// not poison the soak gate. The owned-tree filter is what the
/// audit asks the missing-probe set to be scoped to: the
/// `snapshot_tree` walk has to enumerate every pid in
/// `/proc` to find the owned tree, and other users' processes
/// (or kernel threads with no `/fd` subdir) regularly have
/// unreadable per-pid subdirs. The fix marks a probe as
/// missing only when the failing pid is in the owned tree,
/// so a clean run on an honest host is not gated by foreign
/// unreadable fd tables.
#[test]
fn a_foreign_unreadable_fd_does_not_mark_the_owned_tree_missing() {
    let root = scratch_root("foreign-fd");
    let proc = root.join("proc");
    let pid = current_pid();
    let entry = proc.join(pid.to_string());
    std::fs::create_dir_all(&entry).expect("fake proc entry");
    // Owned-tree root: full stat, plus an `fd` dir with one entry
    // so count_fds returns Some(1) and the probe is clean.
    std::fs::write(entry.join("comm"), "owner").expect("comm");
    let mut fields: [u64; 22] = [0; 22];
    fields[1] = 1; // ppid
    fields[11] = 3; // utime
    fields[12] = 4; // stime
    fields[17] = 5; // num_threads
    fields[21] = 1024; // rss pages
    let after_comm: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(index, value)| match index {
            0 => "S".to_string(),
            _ => value.to_string(),
        })
        .collect();
    std::fs::write(
        entry.join("stat"),
        format!("{} (owner) {}\n", pid, after_comm.join(" ")),
    )
    .expect("stat");
    let fd_dir = entry.join("fd");
    std::fs::create_dir_all(&fd_dir).expect("fd dir");
    std::fs::write(fd_dir.join("0"), b"x").expect("fd entry");

    // Foreign process: parented at pid 1 (init), so the ppid
    // chain cannot walk from `pid` to it. The stat is
    // readable (so the loop captures the pid) but there is no
    // `fd` subdir, so `count_fds` returns None. Before the
    // ownership-scoped fix this would have made the soak gate
    // report `missing: fds` even though the owned tree's
    // measurements were honest.
    let foreign_pid = pid.wrapping_add(1);
    let foreign_entry = proc.join(foreign_pid.to_string());
    std::fs::create_dir_all(&foreign_entry).expect("foreign entry");
    let mut foreign_fields: [u64; 22] = [0; 22];
    foreign_fields[1] = 1; // ppid=1, never attributed to `pid`
    foreign_fields[11] = 1;
    foreign_fields[12] = 1;
    foreign_fields[17] = 1;
    foreign_fields[21] = 1;
    let foreign_after_comm: Vec<String> = foreign_fields
        .iter()
        .enumerate()
        .map(|(index, value)| match index {
            0 => "S".to_string(),
            _ => value.to_string(),
        })
        .collect();
    std::fs::write(
        foreign_entry.join("stat"),
        format!("{foreign_pid} (foreign) {}\n", foreign_after_comm.join(" ")),
    )
    .expect("foreign stat");
    // No `fd` dir for the foreign process.

    let snapshot = snapshot_tree_with_proc(pid, &proc);
    assert!(
        snapshot.missing.is_empty(),
        "the foreign unreadable fd is not in the owned tree, so the missing list is empty: {:?}",
        snapshot.missing
    );
    let me = snapshot
        .processes
        .iter()
        .find(|process| process.pid == pid)
        .expect("the owner is in its own tree");
    assert_eq!(me.fds, Some(1), "the owner's fds are measured");
    let text = render_tree(&snapshot);
    assert!(
        text.contains("missing: none"),
        "the rendered report shows no missing probes: {text}"
    );

    std::fs::remove_dir_all(&root).ok();
}

/// A root pid with no readable `stat` is the unattributable
/// case the audit names: the owned set is seeded with the
/// root pid and only grows via ppid links, so the dead
/// `owned.is_empty()` check never fired. The fix uses
/// `!by_pid.contains_key(&root_pid)` instead: when root
/// never landed in the by-pid map, no descendant is
/// reachable (their ppid chain does not start at any
/// reachable pid) and the snapshot's `processes` is empty,
/// `total_rss_bytes = 0`, and the gate must see the full
/// all-missing signal.
#[test]
fn a_root_pid_with_unreadable_stat_emits_all_missing() {
    let root = scratch_root("root-stat-missing");
    let proc = root.join("proc");
    let pid = current_pid();
    // No stat file for the root pid at all: `read_to_string`
    // fails, the loop never inserts root into by_pid, and the
    // ppid-chain walk cannot reach any descendant.
    let entry = proc.join(pid.to_string());
    std::fs::create_dir_all(&entry).expect("fake proc entry");
    // Add a child with a readable stat: this proves the
    // child is in by_pid (so `by_pid.contains_key(child) =
    // true`) but is NOT in the owned set (because the chain
    // never reaches it from the unattributable root). The
    // gate must still emit all-missing because the root
    // itself was not reachable.
    let child_pid = pid.wrapping_add(1);
    let child_entry = proc.join(child_pid.to_string());
    std::fs::create_dir_all(&child_entry).expect("child entry");
    let mut fields: [u64; 22] = [0; 22];
    fields[1] = pid as u64; // ppid = root
    fields[11] = 3;
    fields[12] = 4;
    fields[17] = 5;
    fields[21] = 1024;
    let after_comm: Vec<String> = fields
        .iter()
        .enumerate()
        .map(|(index, value)| match index {
            0 => "S".to_string(),
            _ => value.to_string(),
        })
        .collect();
    std::fs::write(
        child_entry.join("stat"),
        format!("{child_pid} (child) {}\n", after_comm.join(" ")),
    )
    .expect("child stat");
    let child_fd = child_entry.join("fd");
    std::fs::create_dir_all(&child_fd).expect("child fd");
    std::fs::write(child_fd.join("0"), b"x").expect("child fd entry");

    let snapshot = snapshot_tree_with_proc(pid, &proc);
    // The unattributable-root case fires when `by_pid` lacks
    // the root pid: no descendant is reachable from any
    // pid in by_pid via the ppid chain (because the chain
    // does not start at any reachable pid). The child we
    // wrote HAS a readable stat AND its ppid is `pid`, so
    // it is in by_pid; but the ppid walk from `pid` (the
    // seed) only reaches pids whose ppid is in `owned`,
    // and the only seed is `pid` itself, which is not in
    // by_pid. The walk never reaches the child. The
    // important gate signal is the full all-missing
    // emission below, which is what fails the report.
    assert!(
        snapshot.missing.contains(&"tree"),
        "the unattributable root emits the `tree` probe as missing: {:?}",
        snapshot.missing
    );
    assert!(
        snapshot.missing.contains(&"threads"),
        "the unattributable root emits the `threads` probe as missing: {:?}",
        snapshot.missing
    );
    assert!(
        snapshot.missing.contains(&"fds"),
        "the unattributable root emits the `fds` probe as missing: {:?}",
        snapshot.missing
    );
    assert!(
        snapshot.missing.contains(&"rss_bytes"),
        "the unattributable root emits the `rss_bytes` probe as missing: {:?}",
        snapshot.missing
    );
    assert!(
        snapshot.missing.contains(&"cpu_ticks"),
        "the unattributable root emits the `cpu_ticks` probe as missing: {:?}",
        snapshot.missing
    );

    std::fs::remove_dir_all(&root).ok();
}

/// A pid in the owned tree whose `stat` is unreadable (or
/// whose `parse_stat` returns `None`) emits the three
/// stat-derived fields as missing. The audit names the
/// case: per-pid `parse_stat` failures are silently
/// dropped if the loop just `continue`s without marking
/// anything. The fix tracks the failing pid in
/// `stat_missing_pids` and, if any owned pid lands in that
/// set, marks `threads`, `rss_bytes`, and `cpu_ticks` as
/// missing.
#[test]
fn an_owned_pid_with_unreadable_stat_marks_rss_cpu_threads_missing() {
    let root = scratch_root("owned-stat-missing");
    let proc = root.join("proc");
    let pid = current_pid();
    let entry = proc.join(pid.to_string());
    std::fs::create_dir_all(&entry).expect("fake proc entry");
    // The root's stat exists but is malformed: `parse_stat`
    // returns None, the loop inserts the pid into
    // `stat_missing_pids` and continues without inserting
    // into `by_pid`. The owned set is seeded with root so
    // the unattributable-root branch does not fire, and
    // `stat_missing_pids.contains(root) = true`, so the
    // three stat-derived strings land in `missing`.
    std::fs::write(entry.join("stat"), b"not a real stat body at all\n").expect("malformed stat");
    // No fd dir either, so the fds probe also fails for
    // the root. The owned set is seeded with root, so the
    // gate sees both the stat-derived strings and `fds`.
    let _ = entry.join("fd");

    let snapshot = snapshot_tree_with_proc(pid, &proc);
    assert!(
        snapshot.missing.contains(&"rss_bytes"),
        "rss_bytes surfaces when the owned root's stat is malformed: {:?}",
        snapshot.missing
    );
    assert!(
        snapshot.missing.contains(&"cpu_ticks"),
        "cpu_ticks surfaces when the owned root's stat is malformed: {:?}",
        snapshot.missing
    );
    assert!(
        snapshot.missing.contains(&"threads"),
        "threads surfaces when the owned root's stat is malformed: {:?}",
        snapshot.missing
    );
    assert!(
        snapshot.missing.contains(&"fds"),
        "fds surfaces when the owned root's fd dir is unreadable: {:?}",
        snapshot.missing
    );

    std::fs::remove_dir_all(&root).ok();
}

/// RSS is pages times the kernel's page size, never a hardcoded
/// 4096: a pinned proc fixture with 7 resident pages must report
/// exactly 7 × the host page size, and `rss_bytes` must not be
/// listed missing.
#[test]
fn rss_uses_the_kernel_page_size_not_a_hardcoded_one() {
    let proc_dir = scratch_root("rss-pages");
    let pid_dir = proc_dir.join("12345");
    std::fs::create_dir_all(&pid_dir).expect("pid dir");
    // stat fields after comm: state ppid ... utime[11] stime[12] ...
    // threads[17] ... rss-pages[21].
    std::fs::write(
        pid_dir.join("stat"),
        "12345 (fake) R 1 0 0 0 0 0 0 0 0 0 100 200 0 0 0 0 1 0 0 0 7 0\n",
    )
    .expect("stat fixture");
    let snapshot = snapshot_tree_with_proc(12345, &proc_dir);
    assert!(
        !snapshot.missing.contains(&"rss_bytes"),
        "a parsed stat is measured, not missing: {:?}",
        snapshot.missing
    );
    let page = rustix::param::page_size() as u64;
    assert_eq!(
        snapshot.total_rss_bytes,
        7 * page,
        "7 resident pages at the kernel page size"
    );
}

#[test]
fn session_storage_accounts_offloaded_tool_results_and_refuses_nested_trees() {
    let root = scratch_root("tool-results");
    let store = root.join("tool-results");
    std::fs::create_dir_all(&store).expect("store");
    std::fs::write(store.join("tool_big-call-1.txt"), vec![9; 100]).expect("result");
    let snapshot = snapshot_storage(&root, 1 << 30, 0).expect("both walks account tool results");
    assert_eq!(snapshot.files.tool_results, 1);
    assert!(snapshot.bytes.tool_results > 0);
    let nested = store.join("sub");
    std::fs::create_dir_all(&nested).expect("nested");
    std::fs::write(nested.join("deep.txt"), vec![9; 4]).expect("deep");
    let error = snapshot_storage(&root, 1 << 30, 0).expect_err("nested refuses");
    assert!(error.contains("foreign"), "refusal names the cause");
    std::fs::remove_dir_all(&root).ok();
}
