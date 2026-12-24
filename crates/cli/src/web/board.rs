//! Opt-in per-chat journal. The parent directory lock serializes transitions;
//! a separate project lease spans exec and settlement, never a persisted PID.
use super::*;
use corelib::journal::ReplayItem;
use provider::{parse_json, JVal};
use std::fs::{File, OpenOptions};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

const BAD: Failure = (400, "Invalid board action");
const STALE: Failure = (409, "Board task changed or action unavailable");
const IO: Failure = (500, "Board journal unavailable or corrupt");
const LOG: &str = "board-v1.jsonl";
const LIMIT: u64 = 4 * 1024 * 1024;

pub(super) struct Binding {
    pub parent: PathBuf,
    pub key: String,
    id: u64,
    attempt: u64,
    _lease: File,
}

#[derive(Default)]
struct Task {
    id: u64,
    revision: u64,
    attempt: u64,
    turn: u64,
    brief: String,
    criteria: String,
    gate: String,
    state: String,
    key: String,
    start: u64,
    end: u64,
    evidence: u64,
    reason: String,
    rationale: String,
    history: Vec<String>,
}
fn text<'a>(v: &'a JVal, key: &str) -> Result<&'a str, Failure> {
    v.get(key).and_then(JVal::as_str).ok_or(BAD)
}
fn number(v: &JVal, key: &str) -> Result<u64, Failure> {
    v.get(key).and_then(JVal::as_u64).ok_or(BAD)
}
fn input<'a>(v: &'a JVal, key: &str) -> Result<&'a str, Failure> {
    let s = text(v, key)?.trim();
    if s.is_empty() || s.len() > 3000 || s.contains('\0') {
        return Err(BAD);
    }
    Ok(s)
}
impl Task {
    fn prompt(&self) -> String {
        format!(
            "Board task {} attempt {}. {}\n{}\nAcceptance criteria: {}\nReview gate: {}",
            self.id,
            self.attempt,
            if self.attempt > 1 {
                "Check prior progress before continuing."
            } else {
                ""
            },
            self.brief,
            self.criteria,
            self.gate
        )
    }
    fn row(&self) -> String {
        format!(
            r#"{{"id":{},"revision":{},"attempt":{},"turn":{},"brief":{},"criteria":{},"gate":{},"state":{},"child_key":{},"child_session":"chat","event_start":{},"event_end":{},"evidence":{},"reason":{},"rationale":{}}}"#,
            self.id,
            self.revision,
            self.attempt,
            self.turn,
            json_string(&self.brief),
            json_string(&self.criteria),
            json_string(&self.gate),
            json_string(&self.state),
            json_string(&self.key),
            self.start,
            self.end,
            self.evidence,
            json_string(&self.reason),
            json_string(&self.rationale)
        )
    }
    fn decode(v: &JVal) -> Result<Self, Failure> {
        let key = text(v, "child_key")?;
        if !key.is_empty()
            && !key
                .strip_prefix(".wisp-chat-board-")
                .is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(IO);
        }
        Ok(Self {
            id: number(v, "id")?,
            revision: number(v, "revision")?,
            attempt: number(v, "attempt")?,
            turn: number(v, "turn")?,
            brief: input(v, "brief")?.into(),
            criteria: input(v, "criteria")?.into(),
            gate: text(v, "gate")?.into(),
            state: text(v, "state")?.into(),
            key: key.into(),
            start: number(v, "event_start")?,
            end: number(v, "event_end")?,
            evidence: number(v, "evidence")?,
            reason: text(v, "reason")?.into(),
            rationale: text(v, "rationale")?.into(),
            history: vec![],
        })
    }
    fn active(&self) -> bool {
        matches!(self.state.as_str(), "running" | "stopping")
    }
    fn save(&mut self, parent: &Path) -> Result<(), Failure> {
        self.revision += 1;
        let mut f = open_log(parent, true).map_err(|_| IO)?;
        let row = format!("{}\n", self.row());
        if f.metadata().map_err(|_| IO)?.len() + row.len() as u64 > LIMIT {
            return Err((409, "Board journal full"));
        }
        f.write_all(row.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|_| IO)?;
        #[cfg(unix)]
        File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| IO)?;
        let _ = parent;
        Ok(())
    }
}
fn open_log(parent: &Path, write: bool) -> std::io::Result<File> {
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut options = OpenOptions::new();
    options.read(true).append(write).create(write);
    #[cfg(unix)]
    options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let f = options.open(parent.join(LOG))?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err(std::io::Error::other("invalid board"));
    }
    #[cfg(unix)]
    if meta.nlink() != 1 {
        return Err(std::io::Error::other("invalid board"));
    }
    Ok(f)
}
/// Opens the lock target the board coordinates on: the directory itself
/// on Unix (a kernel advisory lock on the directory handle); a sibling
/// lock file on hosts where a directory cannot be opened as a file.
#[cfg(unix)]
fn open_lock_target(parent: &Path) -> std::io::Result<File> {
    File::open(parent)
}
#[cfg(not(unix))]
fn open_lock_target(parent: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .open(parent.join(".board.lock"))
}
fn load(parent: &Path) -> Result<(File, BTreeMap<u64, Task>), Failure> {
    let lock = open_lock_target(parent).map_err(|_| IO)?;
    // Bound contention with the reaper: readers should normally see either
    // side of a transition, not an intermittent 409 during settlement.
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(_) => return Err((409, "Board busy")),
        }
    }
    let mut tasks = BTreeMap::<u64, Task>::new();
    let mut data = String::new();
    match open_log(parent, false) {
        Ok(f) => {
            f.take(LIMIT + 1)
                .read_to_string(&mut data)
                .map_err(|_| IO)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((lock, tasks)),
        _ => return Err(IO),
    }
    if !data.ends_with('\n') || data.len() as u64 > LIMIT {
        return Err(IO);
    }
    for line in data.lines() {
        let mut task =
            Task::decode(&parse_json(line.as_bytes()).map_err(|_| IO)?).map_err(|_| IO)?;
        if let Some(old) = tasks.remove(&task.id) {
            if task.revision != old.revision + 1
                || task.turn != old.turn
                || task.brief != old.brief
                || task.criteria != old.criteria
                || task.gate != old.gate
            {
                return Err(IO);
            }
            task.history = old.history;
        } else if task.revision != 1 || task.id != tasks.len() as u64 + 1 {
            return Err(IO);
        }
        task.history.push(task.row());
        tasks.insert(task.id, task);
    }
    // Only a live monitor owns the project lease. If it disappeared,
    // a surviving exec may still hold its own writer lock. Never infer
    // success from journal text alone or signal a persisted process id.
    if tasks.values().any(Task::active) {
        let project = parent.parent().ok_or(IO)?;
        if let Ok(_lease) = lease(project) {
            for t in tasks.values_mut().filter(|t| t.active()) {
                let path = project.join(&t.key);
                t.reason = "Lost worker supervision".into();
                if writer_available(&path) {
                    t.state = "interrupted".into();
                    t.save(parent)?;
                    t.history.push(t.row());
                } else {
                    t.state = "recovery-required".into();
                }
            }
        }
    }
    Ok((lock, tasks))
}

fn random_worker_key() -> Result<String, Failure> {
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    {
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(|_| IO)?;
    }
    #[cfg(not(unix))]
    {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|span| span.as_nanos())
            .unwrap_or(0);
        let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut state = nanos
            .wrapping_add(u128::from(std::process::id()) << 64)
            .wrapping_add(u128::from(seq));
        for slot in &mut bytes {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            *slot = (state >> 96) as u8;
        }
    }
    Ok(format!(
        ".wisp-chat-board-{:032x}",
        u128::from_le_bytes(bytes)
    ))
}

fn writer_available(path: &Path) -> bool {
    let lock = corelib::segments::LockedSegmentWriter::lock_path(&path.join("segments"));
    directory(path)
        && lock.symlink_metadata().is_ok_and(|m| m.is_file())
        && corelib::lock::SessionLock::check_available(&lock).is_ok()
}

pub(super) fn read(parent: &Path) -> Result<String, Failure> {
    let (_lock, tasks) = load(parent)?;
    Ok(tasks
        .into_values()
        .map(|t| {
            let mut row = t.row();
            row.pop();
            format!(r#"{row},"history":[{}]}}"#, t.history.join(","))
        })
        .collect::<Vec<_>>()
        .join(","))
}
fn lease(project: &Path) -> Result<File, Failure> {
    let file = open_lock_target(project).map_err(|_| IO)?;
    file.try_lock()
        .map_err(|_| (409, "Project worker active"))?;
    Ok(file)
}

fn tagged(event: &corelib::EventEnvelope) -> Option<(&str, &str)> {
    if event.kind != corelib::EventKind::Custom
        || event.plugin.as_ref()?.as_str() != looplib::LOOP_PLUGIN
    {
        return None;
    }
    std::str::from_utf8(&event.payload).ok()?.split_once('\n')
}
fn parent_turn(path: &Path, id: &SessionId, turn: u64) -> bool {
    let mut found = false;
    corelib::segments::replay_session_dir(&path.join("segments"), id, |item| {
        let ReplayItem::Record(r) = item else {
            return false;
        };
        if r.event().sequence.get() == turn {
            found = matches!(tagged(r.event()), Some((looplib::USER_NOTE_SCHEMA, _)));
            return false;
        }
        true
    })
    .is_ok()
        && found
}

// Only exact test invocations count; no substring matches, shell chains,
// build-only flags or self-reported test results.
fn test_command(args: &str) -> bool {
    parse_json(args.as_bytes())
        .ok()
        .and_then(|v| {
            Some(matches!(
                v.get("command")?.as_str()?,
                "cargo test"
                    | "cargo test --locked --offline"
                    | "cargo test --offline --locked"
                    | "pytest"
                    | "python -m pytest"
                    | "python3 -m unittest"
                    | "npm test"
                    | "go test ./..."
            ))
        })
        .unwrap_or(false)
}
fn evidence(path: &Path, task: &Task) -> Option<u64> {
    use corelib::{
        segments::{terminal_outcome, CallOutcome},
        EventKind,
    };
    use looplib::{RunFact, SessionPhase};
    if !writer_available(path) {
        return None;
    }
    let id = journal(path)?;
    if id.as_str() != "chat" || task.end <= task.start {
        return None;
    }
    let mut high = task.start;
    let mut valid = true;
    let mut prompt = false;
    let mut done = None;
    let mut calls = BTreeMap::new();
    let mut settled = BTreeSet::new();
    let mut facts = BTreeSet::new();
    let mut grants = BTreeMap::<String, usize>::new();
    let mut tests = None;
    let mut edit = None;
    corelib::segments::replay_session_dir(&path.join("segments"), &id, |item| {
        let ReplayItem::Record(r) = item else {
            valid = false;
            return false;
        };
        let e = r.event();
        let seq = e.sequence.get();
        if seq <= task.start {
            return true;
        }
        if seq != high + 1 || seq > task.end {
            valid = false;
            return false;
        }
        high = seq;
        let mut check = || -> Option<()> {
            match e.kind {
                EventKind::CallAdmitted => {
                    let raw = std::str::from_utf8(&e.payload)
                        .ok()?
                        .strip_prefix("tool=")?;
                    let (tool, args) = raw.split_once('\n').unwrap_or((raw, ""));
                    let call = e.call.as_ref()?.as_str().to_owned();
                    if !prompt
                        || calls
                            .insert(
                                call,
                                (
                                    tool.to_owned(),
                                    matches!(tool, "bash/run" | "tool/shell") && test_command(args),
                                ),
                            )
                            .is_some()
                    {
                        return None;
                    }
                }
                EventKind::CallSettled => {
                    let call = e.call.as_ref()?.as_str();
                    if terminal_outcome(r.raw_bytes()).ok()? != CallOutcome::Settled
                        || !calls.contains_key(call)
                        || !settled.insert(call.to_owned())
                    {
                        return None;
                    }
                }
                EventKind::Custom
                    if e.plugin
                        .as_ref()
                        .is_some_and(|p| p.as_str() == looplib::LOOP_PLUGIN) =>
                {
                    let (schema, body) = tagged(e)?;
                    match schema {
                        looplib::USER_NOTE_SCHEMA => {
                            if prompt || body != task.prompt() {
                                return None;
                            }
                            prompt = true;
                        }
                        looplib::SESSION_PHASE_SCHEMA => {
                            if done.is_some() {
                                return None;
                            }
                            match SessionPhase::parse_payload(&e.payload)? {
                                SessionPhase::Failed => return None,
                                SessionPhase::Done if prompt => done = Some(seq),
                                SessionPhase::Done => return None,
                                _ => {}
                            }
                        }
                        looplib::RUN_FACT_SCHEMA => match RunFact::parse(body)? {
                            RunFact::Approval { tool, decision, .. } => {
                                *grants.entry(tool).or_default() += 1;
                                if !matches!(
                                    decision.as_str(),
                                    "AllowedByPolicy" | "AllowedBySession" | "AllowedByAsk"
                                ) {
                                    return None;
                                }
                            }
                            RunFact::Call {
                                call, tool, status, ..
                            } => {
                                let (name, test) = calls.get(&call)?;
                                if status != "done"
                                    || name != &tool
                                    || !settled.contains(&call)
                                    || !facts.insert(call)
                                {
                                    return None;
                                }
                                if *test {
                                    tests = Some(seq)
                                }
                            }
                        },
                        looplib::EDIT_RECEIPT_SCHEMA => {
                            let receipt = crate::recovery::EditReceipt::decode(body.as_bytes())?;
                            if receipt.before == receipt.after
                                || !matches!(
                                    calls.get(&receipt.call)?.0.as_str(),
                                    "tool/edit" | "fs/edit"
                                )
                            {
                                return None;
                            }
                            edit = Some(seq);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            Some(())
        };
        valid = check().is_some();
        valid
    })
    .ok()?;
    if !valid || high != task.end || calls.len() != settled.len() || facts != settled {
        return None;
    }
    // Approval facts lack a call id. Require enough grants for each
    // tool, without asserting an individual call-to-approval association.
    for (tool, _) in calls.values() {
        let count = grants.get_mut(tool)?;
        *count = count.checked_sub(1)?;
    }
    let terminal = done?;
    match task.gate.as_str() {
        "none" | "human" => Some(terminal),
        "tests" => tests,
        "diff" => edit,
        _ => None,
    }
}

pub(super) fn action(host: &Host, params: &Params, body: &str) -> Result<String, Failure> {
    let v = parse_json(body.as_bytes()).map_err(|_| BAD)?;
    let p = selected(host, params)?;
    let (parent, sid) = session(&p, params)?;
    if sid.as_str() != "chat"
        || p.sessions.contains_key(".")
        || params["key"].starts_with(".wisp-chat-board-")
    {
        return Err((409, "Select a regular chat"));
    }
    let (lock, mut tasks) = load(&parent)?;
    let action = text(&v, "action")?;
    if action == "create" {
        let turn = number(&v, "turn")?;
        let gate = text(&v, "gate")?;
        if !matches!(gate, "none" | "human" | "tests" | "diff") || !parent_turn(&parent, sid, turn)
        {
            return Err(BAD);
        }
        let mut task = Task {
            id: tasks.len() as u64 + 1,
            turn,
            brief: input(&v, "brief")?.into(),
            criteria: input(&v, "criteria")?.into(),
            gate: gate.into(),
            state: "queued".into(),
            ..Task::default()
        };
        task.save(&parent)?;
    } else {
        let t = tasks.get_mut(&number(&v, "id")?).ok_or(STALE)?;
        if number(&v, "revision")? != t.revision || number(&v, "attempt")? != t.attempt {
            return Err(STALE);
        }
        match action {
            "start" if t.state == "queued" => start(host, params, &p, &parent, t, false)?,
            "retry"
                if matches!(
                    t.state.as_str(),
                    "failed" | "interrupted" | "blocked" | "rejected" | "partial"
                ) =>
            {
                start(host, params, &p, &parent, t, false)?
            }
            "resume" if t.state == "interrupted" => start(host, params, &p, &parent, t, true)?,
            "stop" if t.state == "running" => {
                let mut runs = host.runs.lock().expect("run table");
                let run = runs
                    .entries
                    .get_mut(&(p.id.clone(), t.key.clone()))
                    .filter(|r| {
                        r.board.as_ref().is_some_and(|b| {
                            b.parent == parent && b.id == t.id && b.attempt == t.attempt
                        })
                    })
                    .ok_or(STALE)?;
                run.interrupt()?;
                drop(runs);
                t.state = "stopping".into();
                t.save(&parent)?;
            }
            "review" if t.state == "review" => {
                t.rationale = input(&v, "rationale")?.into();
                t.state = match text(&v, "verdict")? {
                    "approve"
                        if evidence(&p.dir.join(&t.key), t) == Some(t.evidence)
                            && t.evidence > 0
                            && parent_turn(&parent, sid, t.turn) =>
                    {
                        "accepted"
                    }
                    "approve" => return Err((409, "Evidence unavailable")),
                    "reject" => "rejected",
                    _ => return Err(BAD),
                }
                .into();
                t.save(&parent)?;
            }
            "start" | "stop" | "resume" | "retry" | "review" => return Err(STALE),
            _ => return Err(BAD),
        }
    }
    drop(lock);
    board_route(host, params)
}
fn start(
    host: &Host,
    params: &Params,
    p: &Project,
    parent: &Path,
    t: &mut Task,
    resume: bool,
) -> Result<(), Failure> {
    let project_lock = lease(&p.dir)?;
    if children(&p.dir)
        .filter(|k| k.starts_with(".wisp-chat-board-"))
        .any(|k| {
            let path = p.dir.join(k);
            path.join("segments.lock").exists() && !writer_available(&path)
        })
    {
        return Err((409, "Worker writer unavailable"));
    }
    if !parent_turn(parent, &p.sessions[&params["key"]], t.turn) {
        return Err(STALE);
    }
    if !resume {
        t.key = random_worker_key()?;
        std::fs::create_dir(p.dir.join(&t.key)).map_err(|_| IO)?;
    } else if t.key.is_empty()
        || !directory(&p.dir.join(&t.key))
        || (p.dir.join(&t.key).join("segments").exists()
            && !p.sessions.get(&t.key).is_some_and(|s| s.as_str() == "chat"))
    {
        return Err(STALE);
    }
    save_session_policy(&p.dir.join(&t.key), stored_policy(parent)).map_err(|_| IO)?;
    t.attempt += 1;
    t.state = "running".into();
    t.start = 0;
    t.end = 0;
    t.evidence = 0;
    t.reason.clear();
    t.rationale.clear();
    t.save(parent)?;
    let binding = Binding {
        parent: parent.into(),
        key: t.key.clone(),
        attempt: t.attempt,
        id: t.id,
        _lease: project_lock,
    };
    if let Err(e) = launch(host, params, &t.prompt(), Some(Arc::new(binding))) {
        t.state = "failed".into();
        t.reason = e.1.into();
        t.save(parent)?;
        return Err(e);
    }
    Ok(())
}

pub(super) fn settle(host: &Host) {
    let pending = host
        .runs
        .lock()
        .expect("run table")
        .entries
        .iter()
        .filter(|(_, r)| r.child.is_none())
        .filter_map(|(key, r)| {
            Some((
                key.clone(),
                r.board.clone()?,
                r.state,
                r.outcome.clone(),
                r.session_dir.clone(),
            ))
        })
        .collect::<Vec<_>>();
    for (key, b, state, outcome, path) in pending {
        let Ok((_lock, mut tasks)) = load(&b.parent) else {
            continue;
        };
        let Some(t) = tasks.get_mut(&b.id) else {
            continue;
        };
        if t.active() && t.attempt == b.attempt && t.key == b.key {
            t.start = outcome.start.unwrap_or(0);
            t.end = outcome.end.unwrap_or(0);
            if t.state == "stopping" {
                t.state = "interrupted".into()
            } else if state == "completed" {
                let verified = evidence(&path, t).filter(|_| {
                    journal(&b.parent).is_some_and(|id| {
                        id.as_str() == "chat" && parent_turn(&b.parent, &id, t.turn)
                    })
                });
                if let Some(seq) = verified {
                    t.state = if t.gate == "none" {
                        "accepted"
                    } else {
                        "review"
                    }
                    .into();
                    t.evidence = seq;
                } else {
                    t.state = "blocked".into();
                    t.reason = "Missing or unsuccessful completion or gate evidence".into();
                }
            } else {
                t.state = state.into();
                t.reason = outcome
                    .category
                    .or(outcome.outcome)
                    .unwrap_or("Missing final result")
                    .into();
            }
            if t.save(&b.parent).is_err() {
                continue;
            }
        }
        if let Some(r) = host.runs.lock().expect("run table").entries.get_mut(&key) {
            r.board = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn board_tests_reject_shell_chains_and_build_only() {
        assert!(test_command(
            r#"{"command":"cargo test --locked --offline"}"#
        ));
        for cmd in ["echo pytest", "pytest || true", "cargo test --no-run", ""] {
            assert!(!test_command(&format!(r#"{{"command":"{cmd}"}}"#)));
        }
    }
    #[test]
    fn board_replay_rejects_child_path_escape() {
        let task = Task {
            brief: "work".into(),
            criteria: "verify".into(),
            key: "../other".into(),
            ..Task::default()
        };
        assert!(Task::decode(&parse_json(task.row().as_bytes()).unwrap()).is_err());
    }
}
