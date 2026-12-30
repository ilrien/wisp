//! Host side of the channel seam: the `SessionSink` implementation, the
//! headless turn runner, receipt accounting, and the reply queue
//! (`docs/design/channels-host-v0.md`).
//!
//! `crates/cli` owns session policy, so this module is the only place a
//! channel turn becomes a session turn, a channel decision becomes a UI
//! answer file line, and a settled turn becomes a `ChannelReply`. The
//! adapter crate stays free of `corelib` and never learns which sink it
//! has.

use crate::channel_delivery::{self, DeliveryRecord};
use channels::address;
use corelib::inbox::{self, SteerMessage};
use corelib::{EventKind, SessionId};
use looplib::channel::{ChannelDecision, ChannelReply, ChannelTurn, DeliveryState, SessionSink};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// One operator-facing log line; a credential value is never passed in.
pub(crate) type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

/// The largest prompt a channel turn may carry, matching the adapters.
pub(crate) const MAX_PROMPT_BYTES: usize = 8192;
/// The largest reply text the host forwards in one message.
pub(crate) const MAX_REPLY_BYTES: usize = 16 * 1024;
/// The bounded final-result read from one turn child.
const RESULT_LIMIT_BYTES: u64 = 2 * 1024 * 1024;
const TRUNCATED_MARKER: &str = "\n…[truncated]";

/// What one headless turn child is asked to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnRequest {
    pub(crate) root: PathBuf,
    pub(crate) session_id: String,
    pub(crate) prompt: String,
    pub(crate) demo: bool,
    pub(crate) conversation: String,
}

/// What one settled turn child produced as reply text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnOutcome {
    pub(crate) reply: Option<String>,
}

/// One running turn child as the host holds it.
pub(crate) trait TurnHandle: Send {
    fn wait(self: Box<Self>) -> TurnOutcome;
}

/// The injected process seam: production spawns `wisp exec`; tests use a
/// scripted gate.
pub(crate) trait TurnRunner: Send + Sync {
    fn spawn(&self, request: &TurnRequest) -> Result<Box<dyn TurnHandle>, String>;
}

/// The production runner: one `wisp exec --format final-json` child per
/// session turn.
pub(crate) struct ExecRunner {
    executable: PathBuf,
}

impl ExecRunner {
    pub(crate) fn new() -> Result<Self, String> {
        let executable =
            std::env::current_exe().map_err(|error| format!("cannot locate wisp: {error}"))?;
        Ok(Self { executable })
    }
}

impl TurnRunner for ExecRunner {
    fn spawn(&self, request: &TurnRequest) -> Result<Box<dyn TurnHandle>, String> {
        let mut command = Command::new(&self.executable);
        command
            .args(["exec", "--format", "final-json", "--session-root"])
            .arg(&request.root);
        if request.demo {
            command.arg("--demo");
        }
        command.arg("--").arg(&request.prompt);
        command.env("WISP_SESSION_ID", &request.session_id);
        command.env("WISP_CHANNEL_CONVERSATION", &request.conversation);
        // Park an approval on the UI outbox/answer file instead of failing
        // headless: the host's `decide` settles the same file `wisp answer`
        // writes.
        command.env("WISP_WEB_UI_APPROVAL", "1");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot start wisp exec: {error}"))?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("piped exec result missing".to_string());
        };
        Ok(Box::new(ExecHandle {
            child: Some(child),
            stdout: Some(stdout),
        }))
    }
}

struct ExecHandle {
    child: Option<Child>,
    stdout: Option<std::process::ChildStdout>,
}

impl Drop for ExecHandle {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl TurnHandle for ExecHandle {
    fn wait(self: Box<Self>) -> TurnOutcome {
        let mut handle = *self;
        let raw = handle
            .stdout
            .take()
            .map(read_result_bytes)
            .unwrap_or_default();
        if let Some(mut child) = handle.child.take() {
            let _ = child.wait();
        }
        parse_final_result(&raw)
    }
}

fn read_result_bytes(mut reader: impl Read) -> Vec<u8> {
    const LIMIT: u64 = RESULT_LIMIT_BYTES;
    let mut bytes = Vec::new();
    match reader.by_ref().take(LIMIT + 1).read_to_end(&mut bytes) {
        Ok(_) if bytes.len() as u64 <= LIMIT => bytes,
        _ => Vec::new(),
    }
}

/// Reads one `eve/final-result-v0` object into the reply text the host
/// sends back to the platform.
fn parse_final_result(raw: &[u8]) -> TurnOutcome {
    let Ok(doc) = provider::parse_json(raw) else {
        return TurnOutcome {
            reply: Some("wisp: turn failed (no final result)".to_string()),
        };
    };
    let field = |key: &str| doc.get(key).and_then(provider::JVal::as_str);
    if field("schema") != Some("eve/final-result-v0") {
        return TurnOutcome {
            reply: Some("wisp: turn failed (no final result)".to_string()),
        };
    }
    TurnOutcome {
        reply: reply_text_for_result(field("outcome"), field("reply"), field("error")),
    }
}

fn reply_text_for_result(
    outcome: Option<&str>,
    reply: Option<&str>,
    error: Option<&str>,
) -> Option<String> {
    match outcome {
        Some("completed") | Some("partial") => reply
            .map(str::to_string)
            .filter(|text| !text.trim().is_empty()),
        Some(outcome @ ("failed" | "cancelled")) => Some(match error {
            Some(text) if !text.trim().is_empty() => format!("wisp: {}", text.trim()),
            _ => format!("wisp: turn {outcome}"),
        }),
        _ => Some("wisp: turn failed (no final result)".to_string()),
    }
}

/// Bounds outbound text on a UTF-8 boundary, with the host's marker.
pub(crate) fn bound_reply_text(text: String) -> String {
    if text.len() <= MAX_REPLY_BYTES {
        return text;
    }
    let mut end = MAX_REPLY_BYTES - TRUNCATED_MARKER.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut bounded = text[..end].to_string();
    bounded.push_str(TRUNCATED_MARKER);
    bounded
}

fn validate_session_component(session: &str) -> Result<SessionId, String> {
    let id = SessionId::new(session)
        .map_err(|error| format!("invalid session id {session:?}: {error}"))?;
    if session.is_empty()
        || session.len() > corelib::MAX_ID_LEN
        || !session
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(format!(
            "session id {session:?} is not a safe channel path component"
        ));
    }
    Ok(id)
}

fn validate_prompt(prompt: &str) -> Result<String, String> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() {
        return Err("prompt is empty".to_string());
    }
    if trimmed.len() > MAX_PROMPT_BYTES {
        return Err(format!("prompt exceeds {MAX_PROMPT_BYTES} bytes"));
    }
    if trimmed.contains('\0') {
        return Err("prompt contains a NUL byte".to_string());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('!') {
        return Err(
            "prompt starts with '/' or '!': a channel message is a prompt, not a session command"
                .to_string(),
        );
    }
    Ok(trimmed.to_string())
}

fn validate_receipt(receipt: &str) -> Result<(), String> {
    if receipt.is_empty()
        || receipt.len() > 128
        || receipt.chars().any(char::is_whitespace)
        || receipt.contains('\0')
    {
        return Err(format!(
            "receipt {receipt:?} is not a usable delivery token"
        ));
    }
    Ok(())
}

/// Derives the adapter's outbound route from the conversation key:
/// `<adapter>:<scope>:<id>`, with Slack and Telegram threads
/// `slack:thread:<channel>.<thread_ts>` / `telegram:thread:<chat>.<topic>`
/// becoming `<channel>:<thread_ts>` / `<chat>:<topic>`.
pub(crate) fn route_for_conversation(conversation: &str) -> Result<String, String> {
    let mut parts = conversation.splitn(3, ':');
    let Some(adapter) = parts.next() else {
        return Err(format!("conversation {conversation:?} has no adapter"));
    };
    let Some(scope) = parts.next() else {
        return Err(format!("conversation {conversation:?} has no scope"));
    };
    let Some(id) = parts.next() else {
        return Err(format!("conversation {conversation:?} has no id"));
    };
    if !matches!(
        adapter,
        "discord"
            | "slack"
            | "telegram"
            | "github"
            | "linear"
            | "twilio"
            | "teams"
            | "chatsdk"
            | "imessage"
            | "board"
            | "recall"
    ) {
        return Err(format!(
            "conversation {conversation:?} names no known adapter"
        ));
    }
    let valid_id = |value: &str| {
        !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|byte| (0x21..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
    };
    match scope {
        "dm" | "channel" if adapter == "board" || adapter == "recall" => Err(format!(
            "conversation {conversation:?} names no dm or channel for adapter {adapter}"
        )),
        "dm" | "channel" => {
            // Teams conversation ids carry colons (`19:...@thread.tacv2`,
            // `a:1...`); the split is already bounded at three parts, so a
            // Teams id is kept whole.
            if !valid_id(id) || (adapter != "teams" && id.contains(':')) {
                return Err(format!("conversation {conversation:?} has an unusable id"));
            }
            Ok(id.to_string())
        }
        "thread" if matches!(adapter, "slack" | "telegram") => {
            let Some((channel, marker)) = id.split_once('.') else {
                return Err(format!(
                    "conversation {conversation:?} names no thread marker"
                ));
            };
            if !valid_id(channel)
                || !valid_id(marker)
                || channel.contains(':')
                || marker.contains(':')
            {
                return Err(format!(
                    "conversation {conversation:?} has an unusable thread"
                ));
            }
            Ok(format!("{channel}:{marker}"))
        }
        "thread" if matches!(adapter, "discord" | "board") => {
            if !valid_id(id) || id.contains(':') {
                return Err(format!("conversation {conversation:?} has an unusable id"));
            }
            Ok(id.to_string())
        }
        "thread" => Err(format!(
            "conversation {conversation:?} names no thread for adapter {adapter}"
        )),
        "meeting" if adapter == "recall" => {
            if !valid_id(id) || id.contains(':') {
                return Err(format!("conversation {conversation:?} has an unusable id"));
            }
            Ok(id.to_string())
        }
        other => Err(format!(
            "conversation {conversation:?} names unknown scope {other:?}"
        )),
    }
}

fn scan_journal_steer_receipts(
    root: &Path,
    session: &SessionId,
) -> Result<BTreeSet<String>, String> {
    let segments = root.join("segments");
    if !segments.is_dir() {
        return Ok(BTreeSet::new());
    }
    let mut tokens = BTreeSet::new();
    let prefix = looplib::STEER_NOTE_SCHEMA.as_bytes();
    corelib::segments::replay_session_dir(&segments, session, |item| {
        match item {
            corelib::journal::ReplayItem::Record(record) => {
                if let Some(token) = steer_receipt_from_event(record.event(), prefix) {
                    tokens.insert(token);
                }
            }
            corelib::journal::ReplayItem::RecoveredTail(_) => {}
        }
        true
    })
    .map_err(|error| error.to_string())?;
    Ok(tokens)
}

fn steer_receipt_from_event(event: &corelib::EventEnvelope, prefix: &[u8]) -> Option<String> {
    if event.kind != EventKind::Custom {
        return None;
    }
    let rest = event
        .payload
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix(b"\n"))?;
    let end = rest
        .iter()
        .position(|byte| *byte == b'\n')
        .unwrap_or(rest.len());
    let token = std::str::from_utf8(&rest[..end]).ok()?;
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

#[derive(Debug, Default)]
struct SessionState {
    active: bool,
    receipts: BTreeMap<String, DeliveryState>,
    delivery_receipts: BTreeMap<String, DeliveryState>,
    decisions: BTreeSet<String>,
    journal_receipts: BTreeSet<String>,
    journal_loaded: bool,
}

#[derive(Debug, Default)]
struct HostState {
    sessions: BTreeMap<String, SessionState>,
}

struct HostInner {
    dir: PathBuf,
    demo: bool,
    runner: Arc<dyn TurnRunner>,
    replies: Mutex<Sender<ChannelReply>>,
    log: LogFn,
    state: Mutex<HostState>,
}

impl HostInner {
    fn log_line(&self, line: &str) {
        let log = &self.log;
        log(line);
    }
}

/// The host `SessionSink` for one `wisp channels serve` process.
#[derive(Clone)]
pub(crate) struct ChannelHost {
    inner: Arc<HostInner>,
}

impl core::fmt::Debug for ChannelHost {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ChannelHost")
            .field("dir", &self.inner.dir)
            .field("demo", &self.inner.demo)
            .finish_non_exhaustive()
    }
}

impl ChannelHost {
    pub(crate) fn new(
        dir: PathBuf,
        demo: bool,
        runner: Arc<dyn TurnRunner>,
        replies: Sender<ChannelReply>,
        log: LogFn,
    ) -> Self {
        Self {
            inner: Arc::new(HostInner {
                dir,
                demo,
                runner,
                replies: Mutex::new(replies),
                log,
                state: Mutex::new(HostState::default()),
            }),
        }
    }
}

impl SessionSink for ChannelHost {
    fn deliver(&self, turn: &ChannelTurn) -> Result<DeliveryState, String> {
        let session = validate_session_component(&turn.session_id)?;
        let prompt = validate_prompt(&turn.prompt)?;
        validate_receipt(&turn.receipt)?;
        let route = route_for_conversation(&turn.conversation)?;
        let root = self.inner.dir.join(&turn.session_id);

        let mut state = self.inner.state.lock().expect("channel host state lock");
        let session_state = state.sessions.entry(turn.session_id.clone()).or_default();
        if let Some(recorded) = session_state.receipts.get(&turn.receipt) {
            return Ok(*recorded);
        }
        let delivery_dir = root.join(channel_delivery::DELIVERY_DIR);
        if !session_state.journal_loaded {
            let scanned = scan_journal_steer_receipts(&root, &session).unwrap_or_default();
            let recorded = channel_delivery::read_records(&delivery_dir, &session)
                .map_err(|error| format!("cannot read channel deliveries: {error}"))?;
            session_state.journal_receipts.extend(scanned);
            for record in recorded {
                session_state
                    .delivery_receipts
                    .insert(record.receipt, record.state);
            }
            session_state.journal_loaded = true;
        }
        if let Some(recorded) = session_state.delivery_receipts.get(&turn.receipt) {
            session_state
                .receipts
                .insert(turn.receipt.clone(), *recorded);
            return Ok(*recorded);
        }
        if session_state.journal_receipts.contains(&turn.receipt) {
            session_state
                .receipts
                .insert(turn.receipt.clone(), DeliveryState::Steered);
            return Ok(DeliveryState::Steered);
        }
        if session_state.active {
            std::fs::create_dir_all(&root)
                .map_err(|error| format!("cannot prepare {}: {error}", root.display()))?;
            channel_delivery::append_record(
                &delivery_dir,
                &session,
                &DeliveryRecord {
                    session: turn.session_id.clone(),
                    receipt: turn.receipt.clone(),
                    state: DeliveryState::Steered,
                },
            )
            .map_err(|error| format!("cannot record channel delivery: {error}"))?;
            session_state
                .receipts
                .insert(turn.receipt.clone(), DeliveryState::Steered);
            session_state
                .delivery_receipts
                .insert(turn.receipt.clone(), DeliveryState::Steered);
            let path = inbox::inbox_path(&root);
            inbox::append(
                &path,
                &SteerMessage {
                    token: turn.receipt.clone(),
                    session: turn.session_id.clone(),
                    text: prompt,
                },
            )
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
            return Ok(DeliveryState::Steered);
        }

        std::fs::create_dir_all(&root)
            .map_err(|error| format!("cannot prepare {}: {error}", root.display()))?;
        channel_delivery::append_record(
            &delivery_dir,
            &session,
            &DeliveryRecord {
                session: turn.session_id.clone(),
                receipt: turn.receipt.clone(),
                state: DeliveryState::Started,
            },
        )
        .map_err(|error| format!("cannot record channel delivery: {error}"))?;
        session_state
            .receipts
            .insert(turn.receipt.clone(), DeliveryState::Started);
        session_state
            .delivery_receipts
            .insert(turn.receipt.clone(), DeliveryState::Started);
        let request = TurnRequest {
            root: root.clone(),
            session_id: turn.session_id.clone(),
            prompt,
            demo: self.inner.demo,
            conversation: turn.conversation.clone(),
        };
        let handle = self.inner.runner.spawn(&request)?;
        let thread_route = route;
        session_state.active = true;

        let inner = Arc::clone(&self.inner);
        let thread_session = turn.session_id.clone();
        let thread_conversation = turn.conversation.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("wisp-channel-turn".to_string())
            .spawn(move || {
                let outcome = handle.wait();
                let mut state = inner.state.lock().expect("channel host state lock");
                if let Some(text) = outcome.reply.filter(|text| !text.trim().is_empty()) {
                    let reply = ChannelReply {
                        conversation: thread_conversation,
                        session_id: thread_session.clone(),
                        route: thread_route,
                        text: bound_reply_text(text),
                    };
                    let sent = inner
                        .replies
                        .lock()
                        .expect("channel reply queue lock")
                        .send(reply);
                    if sent.is_err() {
                        inner.log_line("outbound reply dropped: the reply queue is closed");
                    }
                }
                if let Some(session_state) = state.sessions.get_mut(&thread_session) {
                    session_state.active = false;
                }
            })
        {
            session_state.active = false;
            return Err(format!("cannot start turn monitor: {error}"));
        }
        Ok(DeliveryState::Started)
    }

    fn decide(&self, decision: &ChannelDecision) -> Result<(), String> {
        let _session = validate_session_component(&decision.session_id)?;
        if !address::is_qid(&decision.qid) {
            return Err(format!(
                "decision refused: qid {:?} is not a question id",
                decision.qid
            ));
        }
        validate_receipt(&decision.receipt)?;
        let root = self.inner.dir.join(&decision.session_id);

        let mut state = self.inner.state.lock().expect("channel host state lock");
        let session_state = state
            .sessions
            .entry(decision.session_id.clone())
            .or_default();
        if session_state.decisions.contains(&decision.receipt) {
            return Ok(());
        }

        let input = match crate::answer::park_kind(&root, &decision.session_id, &decision.qid)
            .map_err(|error| format!("decision refused: {error}"))?
        {
            Some(crate::answer::ParkKind::Confirm) => {
                if decision.answer.is_some() {
                    return Err(format!(
                        "decision refused: question {} is a confirmation, not an answer prompt",
                        decision.qid
                    ));
                }
                crate::answer::AnswerKind::Consent(decision.allow)
            }
            Some(crate::answer::ParkKind::Question) => {
                let text = decision
                    .answer
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default();
                if text.is_empty() {
                    return Err(format!(
                        "decision refused: question {} requires an answer text",
                        decision.qid
                    ));
                }
                crate::answer::AnswerKind::Text(text.to_string())
            }
            None => {
                return Err(format!(
                    "decision refused: question {} is not a park in session {}",
                    decision.qid, decision.session_id
                ))
            }
        };
        crate::answer::submit_answer(&root, &decision.session_id, &decision.qid, &input)
            .map_err(|error| format!("decision refused: {error}"))?;
        session_state.decisions.insert(decision.receipt.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use channels::address::{Adapter, ConversationKey, Scope};
    use corelib::inbox::InboxMessage;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::sync::Condvar;
    use std::time::Duration;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "wisp-channel-host-{tag}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Debug, Default)]
    struct FakeGate {
        released: Mutex<Option<TurnOutcome>>,
        cond: Condvar,
    }

    impl FakeGate {
        fn release(&self, outcome: TurnOutcome) {
            let mut released = self.released.lock().expect("gate lock");
            *released = Some(outcome);
            self.cond.notify_all();
        }
    }

    #[derive(Debug, Default)]
    struct FakeRunner {
        spawned: Mutex<Vec<TurnRequest>>,
        gates: Mutex<Vec<Arc<FakeGate>>>,
    }

    impl FakeRunner {
        fn spawned(&self) -> Vec<TurnRequest> {
            self.spawned.lock().expect("spawned lock").clone()
        }

        fn gate(&self, index: usize) -> Arc<FakeGate> {
            self.gates
                .lock()
                .expect("gates lock")
                .get(index)
                .expect("gate exists")
                .clone()
        }
    }

    impl TurnRunner for FakeRunner {
        fn spawn(&self, request: &TurnRequest) -> Result<Box<dyn TurnHandle>, String> {
            self.spawned
                .lock()
                .expect("spawned lock")
                .push(request.clone());
            let gate = Arc::new(FakeGate::default());
            self.gates
                .lock()
                .expect("gates lock")
                .push(Arc::clone(&gate));
            Ok(Box::new(FakeHandle { gate }))
        }
    }

    struct FakeHandle {
        gate: Arc<FakeGate>,
    }

    impl TurnHandle for FakeHandle {
        fn wait(self: Box<Self>) -> TurnOutcome {
            let mut released = self.gate.released.lock().expect("gate lock");
            while released.is_none() {
                released = self.gate.cond.wait(released).expect("gate wait");
            }
            released.clone().expect("released outcome")
        }
    }

    struct Fixture {
        scratch: Scratch,
        host: ChannelHost,
        runner: Arc<FakeRunner>,
        replies: Receiver<ChannelReply>,
        logs: Arc<Mutex<Vec<String>>>,
    }

    fn fixture(tag: &str) -> Fixture {
        let scratch = Scratch::new(tag);
        let runner = Arc::new(FakeRunner::default());
        let (tx, rx) = mpsc::channel();
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&logs);
        let log: LogFn = Arc::new(move |line: &str| {
            sink.lock().expect("logs lock").push(line.to_string());
        });
        let runner_dyn: Arc<dyn TurnRunner> = Arc::clone(&runner) as Arc<dyn TurnRunner>;
        let host = ChannelHost::new(scratch.path().to_path_buf(), true, runner_dyn, tx, log);
        Fixture {
            scratch,
            host,
            runner,
            replies: rx,
            logs,
        }
    }

    fn slack_key(channel: &str) -> ConversationKey {
        ConversationKey::new(Adapter::Slack, Scope::Channel, channel).expect("slack key")
    }

    fn slack_turn(channel: &str, receipt: &str, prompt: &str) -> ChannelTurn {
        let key = slack_key(channel);
        ChannelTurn {
            conversation: key.key().to_string(),
            session_id: key.session_id().to_string(),
            receipt: receipt.to_string(),
            prompt: prompt.to_string(),
        }
    }

    fn decision(session_id: &str, qid: &str, allow: bool, receipt: &str) -> ChannelDecision {
        ChannelDecision {
            session_id: session_id.to_string(),
            qid: qid.to_string(),
            allow,
            answer: None,
            receipt: receipt.to_string(),
        }
    }

    #[test]
    fn deliver_starts_an_idle_session_and_steers_a_busy_one_into_the_inbox() {
        let f = fixture("deliver");
        let first = slack_turn("C1", "slack:Ev1", "first prompt");
        let session_id = first.session_id.clone();
        let key = slack_key("C1");
        let root = f.scratch.path().join(&session_id);

        assert_eq!(
            f.host.deliver(&first).expect("idle starts"),
            DeliveryState::Started
        );
        let spawned = f.runner.spawned();
        assert_eq!(spawned.len(), 1, "{spawned:?}");
        assert_eq!(spawned[0].session_id, session_id);
        assert_eq!(spawned[0].prompt, "first prompt");
        assert_eq!(spawned[0].root, root);
        assert!(root.is_dir(), "the session root is created");

        let second = ChannelTurn {
            conversation: key.key().to_string(),
            session_id: session_id.clone(),
            receipt: "slack:Ev2".to_string(),
            prompt: "second prompt".to_string(),
        };
        assert_eq!(
            f.host.deliver(&second).expect("busy steers"),
            DeliveryState::Steered
        );
        let inbox_path = root.join(inbox::INBOX_FILE);
        let (messages, _) = inbox::read_from(&inbox_path, 0).expect("inbox reads");
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].token, "slack:Ev2");
        assert_eq!(messages[0].session, session_id);
        assert_eq!(messages[0].text, "second prompt");
        assert_eq!(f.runner.spawned().len(), 1, "no second turn child");

        assert_eq!(
            f.host.deliver(&second).expect("duplicate steers"),
            DeliveryState::Steered
        );
        let (messages, _) = inbox::read_from(&inbox_path, 0).expect("inbox reads");
        assert_eq!(messages.len(), 1, "a duplicate receipt appends nothing");
        assert_eq!(f.runner.spawned().len(), 1);

        f.runner.gate(0).release(TurnOutcome {
            reply: Some("ANSWER".to_string()),
        });
        let reply = f
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("reply queued");
        assert_eq!(reply.conversation, key.key());
        assert_eq!(reply.session_id, session_id);
        assert_eq!(reply.route, "C1");
        assert_eq!(reply.text, "ANSWER");
        assert!(f.logs.lock().expect("logs").is_empty());

        let third = ChannelTurn {
            conversation: key.key().to_string(),
            session_id: session_id.clone(),
            receipt: "slack:Ev3".to_string(),
            prompt: "third prompt".to_string(),
        };
        assert_eq!(
            f.host
                .deliver(&third)
                .expect("settled session starts again"),
            DeliveryState::Started
        );
        assert_eq!(f.runner.spawned().len(), 2);
        f.runner.gate(1).release(TurnOutcome {
            reply: Some("THIRD".to_string()),
        });
        let _ = f.replies.recv_timeout(Duration::from_secs(5));
    }

    #[test]
    fn a_duplicate_receipt_returns_the_recorded_state_without_applying_twice() {
        let f = fixture("duplicate");
        let turn = slack_turn("C1", "slack:EvDup", "hello");
        assert_eq!(
            f.host.deliver(&turn).expect("first starts"),
            DeliveryState::Started
        );
        assert_eq!(
            f.host.deliver(&turn).expect("duplicate reports started"),
            DeliveryState::Started
        );
        assert_eq!(f.runner.spawned().len(), 1, "only one turn child");
        f.runner.gate(0).release(TurnOutcome { reply: None });
    }

    #[test]
    fn a_journaled_steer_receipt_is_not_applied_again_after_a_restart() {
        let f = fixture("journal");
        let turn = slack_turn("C1", "slack:EvJournal", "old prompt");
        let root = f.scratch.path().join(&turn.session_id);
        plant_steer_note(&root, &turn.session_id, "slack:EvJournal");

        assert_eq!(
            f.host.deliver(&turn).expect("journal dedupe"),
            DeliveryState::Steered
        );
        assert!(
            f.runner.spawned().is_empty(),
            "a journaled receipt starts no child"
        );
        assert!(
            !root.join(inbox::INBOX_FILE).exists(),
            "a journaled receipt appends no inbox line"
        );
    }

    #[test]
    fn decide_writes_the_answer_file_and_refuses_unknown_foreign_or_notice_qids() {
        let f = fixture("decide");
        let turn = slack_turn("C1", "slack:EvDecide", "hello");
        let session_id = turn.session_id;
        let root = f.scratch.path().join(&session_id);
        std::fs::create_dir_all(&root).expect("session root");
        let outbox = root.join(inbox::UI_FILE);
        for (token, session, text) in [
            ("q-1", session_id.as_str(), "confirm\nrun `cargo test`?"),
            ("q-2", session_id.as_str(), "confirm\nrun `cargo fmt`?"),
            ("q-notify", session_id.as_str(), "notify\njust a notice"),
            ("q-foreign", "other-session", "confirm\nforeign question"),
        ] {
            inbox::append_ui(
                &outbox,
                &InboxMessage {
                    token: token.to_string(),
                    session: session.to_string(),
                    text: text.to_string(),
                },
            )
            .expect("outbox append");
        }

        let approve = decision(&session_id, "q-1", true, "slack:i1");
        f.host.decide(&approve).expect("known park answers");
        let answers_path = root.join(inbox::UI_ANSWER_FILE);
        let (answers, _) = inbox::read_ui_answers_from(&answers_path, 0).expect("answers read");
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0].token, "q-1");
        assert_eq!(answers[0].session, session_id);
        assert_eq!(answers[0].text, "y");

        f.host
            .decide(&approve)
            .expect("duplicate decision is idempotent");
        let (answers, _) = inbox::read_ui_answers_from(&answers_path, 0).expect("answers read");
        assert_eq!(answers.len(), 1, "no duplicate answer line");

        let unknown = decision(&session_id, "q-unknown", true, "slack:i2");
        let error = f.host.decide(&unknown).expect_err("unknown qid refused");
        assert!(error.contains("not a park"), "{error}");
        let foreign = decision(&session_id, "q-foreign", true, "slack:i3");
        assert!(f.host.decide(&foreign).is_err(), "foreign session qid");
        let notice = decision(&session_id, "q-notify", true, "slack:i4");
        assert!(f.host.decide(&notice).is_err(), "notice is not a park");
        let bad_qid = decision(&session_id, "q bad", true, "slack:i5");
        assert!(f.host.decide(&bad_qid).is_err(), "ill-formed qid");
        let (answers, _) = inbox::read_ui_answers_from(&answers_path, 0).expect("answers read");
        assert_eq!(answers.len(), 1, "refusals wrote nothing");

        let deny = decision(&session_id, "q-2", false, "slack:i6");
        f.host.decide(&deny).expect("deny writes");
        let (answers, _) = inbox::read_ui_answers_from(&answers_path, 0).expect("answers read");
        assert_eq!(answers.len(), 2, "{answers:?}");
        assert_eq!(answers[1].token, "q-2");
        assert_eq!(answers[1].text, "n");
    }

    #[test]
    fn decide_settles_a_question_park_with_answer_text_and_refuses_missing_answer() {
        let f = fixture("decide-question");
        let turn = slack_turn("C1", "slack:EvDecideQuestion", "hello");
        let session_id = turn.session_id;
        let root = f.scratch.path().join(&session_id);
        std::fs::create_dir_all(&root).expect("session root");
        let outbox = root.join(inbox::UI_FILE);
        for (token, text) in [
            ("q-c", "confirm\nrun `cargo test`?"),
            ("q-q", "question\nPick one\n- A — first\n- B — second"),
        ] {
            inbox::append_ui(
                &outbox,
                &InboxMessage {
                    token: token.to_string(),
                    session: session_id.clone(),
                    text: text.to_string(),
                },
            )
            .expect("outbox append");
        }

        let missing = decision(&session_id, "q-q", false, "slack:i1");
        let error = f
            .host
            .decide(&missing)
            .expect_err("a question needs an answer text");
        assert!(error.contains("requires an answer text"), "{error}");

        let mut confirm_with_text = decision(&session_id, "q-c", true, "slack:i2");
        confirm_with_text.answer = Some("not a consent word".to_string());
        let error = f
            .host
            .decide(&confirm_with_text)
            .expect_err("a confirm takes allow, not answer text");
        assert!(error.contains("confirmation"), "{error}");

        let mut answer = decision(&session_id, "q-q", false, "slack:i3");
        answer.answer = Some("  Beta  ".to_string());
        f.host
            .decide(&answer)
            .expect("a question answer writes the answer file");
        let answers_path = root.join(inbox::UI_ANSWER_FILE);
        let (answers, _) = inbox::read_ui_answers_from(&answers_path, 0).expect("answers read");
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0].token, "q-q");
        assert_eq!(answers[0].session, session_id);
        assert_eq!(answers[0].text, "Beta");

        let mut duplicate = decision(&session_id, "q-q", false, "slack:i4");
        duplicate.answer = Some("Other".to_string());
        f.host
            .decide(&duplicate)
            .expect("the already-answered question is idempotent");
        let (answers, _) = inbox::read_ui_answers_from(&answers_path, 0).expect("answers read");
        assert_eq!(answers.len(), 1, "no duplicate question answer line");
    }

    #[test]
    fn invalid_prompts_sessions_receipts_and_conversations_write_nothing() {
        let f = fixture("validate");
        let base = slack_turn("C1", "slack:EvVal", "hello");
        let root = f.scratch.path().join(&base.session_id);

        let oversized = "x".repeat(8193);
        for prompt in [
            "",
            "   ",
            "/clear",
            " !rm -rf .",
            "a\0b",
            oversized.as_str(),
        ] {
            let mut turn = base.clone();
            turn.receipt = format!("slack:EvP{}", prompt.len());
            turn.prompt = prompt.to_string();
            assert!(f.host.deliver(&turn).is_err(), "prompt {prompt:?} refused");
        }
        let mut bad_session = base.clone();
        bad_session.session_id = "../escape".to_string();
        assert!(f.host.deliver(&bad_session).is_err());
        let mut bad_receipt = base.clone();
        bad_receipt.receipt = "slack:Ev R".to_string();
        assert!(f.host.deliver(&bad_receipt).is_err());
        let mut bad_conversation = base.clone();
        bad_conversation.conversation = "slack:dm".to_string();
        assert!(f.host.deliver(&bad_conversation).is_err());

        assert!(f.runner.spawned().is_empty());
        assert!(!root.exists(), "a refused turn creates no root");
        assert!(f
            .host
            .decide(&decision("other-session", "q-1", true, "slack:i1"))
            .is_err());
    }

    #[test]
    fn route_derivation_round_trips_every_conversation_key_shape() {
        let cases = [
            (
                ConversationKey::new(Adapter::Discord, Scope::Dm, "d1").expect("key"),
                "d1",
            ),
            (
                ConversationKey::new(Adapter::Discord, Scope::Channel, "c1").expect("key"),
                "c1",
            ),
            (
                ConversationKey::new(Adapter::Discord, Scope::Thread, "t1").expect("key"),
                "t1",
            ),
            (
                ConversationKey::new(Adapter::Slack, Scope::Dm, "D1").expect("key"),
                "D1",
            ),
            (
                ConversationKey::new(Adapter::Slack, Scope::Channel, "C1").expect("key"),
                "C1",
            ),
            (
                ConversationKey::new_thread(Adapter::Slack, "C1", "1700000000.000100")
                    .expect("thread key"),
                "C1:1700000000.000100",
            ),
            (
                ConversationKey::new(Adapter::Telegram, Scope::Dm, "12345").expect("key"),
                "12345",
            ),
            (
                ConversationKey::new(Adapter::Telegram, Scope::Channel, "-100123").expect("key"),
                "-100123",
            ),
            (
                ConversationKey::new_thread(Adapter::Telegram, "-100123", "77")
                    .expect("thread key"),
                "-100123:77",
            ),
            (
                ConversationKey::new(Adapter::Github, Scope::Channel, "owner/wisp#42")
                    .expect("key"),
                "owner/wisp#42",
            ),
            (
                ConversationKey::new(
                    Adapter::Linear,
                    Scope::Channel,
                    "ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9",
                )
                .expect("key"),
                "ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9",
            ),
            (
                ConversationKey::new(Adapter::Twilio, Scope::Dm, "+15550001111.+15552223333")
                    .expect("key"),
                "+15550001111.+15552223333",
            ),
            (
                ConversationKey::new(Adapter::ChatSdk, Scope::Dm, "chat-1").expect("key"),
                "chat-1",
            ),
            (
                ConversationKey::new(Adapter::ChatSdk, Scope::Channel, "room-1").expect("key"),
                "room-1",
            ),
            (
                ConversationKey::new(
                    Adapter::Imessage,
                    Scope::Dm,
                    "32432477-2d2f-4f0a-9a10-3c7f1b3c9a20",
                )
                .expect("key"),
                "32432477-2d2f-4f0a-9a10-3c7f1b3c9a20",
            ),
            (
                ConversationKey::new(Adapter::Imessage, Scope::Channel, "chat-group-1")
                    .expect("key"),
                "chat-group-1",
            ),
            (
                ConversationKey::new(Adapter::Board, Scope::Thread, "msg-root-1").expect("key"),
                "msg-root-1",
            ),
            (
                ConversationKey::new(Adapter::Recall, Scope::Meeting, "bot-1").expect("key"),
                "bot-1",
            ),
        ];
        for (key, route) in cases {
            assert_eq!(
                route_for_conversation(key.key()).expect("route derives"),
                route
            );
            assert_eq!(
                route_for_conversation(key.key()).expect("route derives"),
                key.route(),
                "the host's inverse agrees with the address contract"
            );
        }
        for bad in [
            "",
            "slack",
            "slack:channel",
            "slack:unknown:C1",
            "slack:thread:C1",
            "telegram:thread:-100123",
            "github:thread:owner/wisp#42",
            "linear:thread:ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9",
            "twilio:thread:+15550001111.+15552223333",
            "discord:channel:a:b",
            "chatsdk:channel:a:b",
            "chatsdk:channel:",
            "imessage:channel:a:b",
            "imessage:channel:",
            "board:thread:",
            "board:thread:a:b",
            "board:channel:msg-root-1",
            "recall:meeting:",
            "recall:meeting:a:b",
            "recall:dm:bot-1",
            "recall:channel:bot-1",
            "recall:thread:bot-1",
            "bogus:dm:C1",
            "slack:channel:C 1",
        ] {
            assert!(route_for_conversation(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn telegram_and_github_turns_start_sessions_and_queue_their_routes() {
        let f = fixture("v1-adapters");
        let telegram_key =
            ConversationKey::new_thread(Adapter::Telegram, "-100123", "77").expect("key");
        let telegram_turn = ChannelTurn {
            conversation: "telegram:thread:-100123.77".to_string(),
            session_id: telegram_key.session_id().to_string(),
            receipt: "telegram:9001".to_string(),
            prompt: "telegram prompt".to_string(),
        };
        assert_eq!(
            f.host.deliver(&telegram_turn).expect("telegram starts"),
            DeliveryState::Started
        );
        f.runner.gate(0).release(TurnOutcome {
            reply: Some("TELEGRAM".to_string()),
        });
        let reply = f
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("telegram reply queued");
        assert_eq!(reply.route, "-100123:77");
        assert_eq!(reply.conversation, "telegram:thread:-100123.77");
        assert_eq!(reply.text, "TELEGRAM");

        let github_key =
            ConversationKey::new(Adapter::Github, Scope::Channel, "owner/wisp#42").expect("key");
        let github_turn = ChannelTurn {
            conversation: "github:channel:owner/wisp#42".to_string(),
            session_id: github_key.session_id().to_string(),
            receipt: "github:delivery-1".to_string(),
            prompt: "github prompt".to_string(),
        };
        assert_eq!(
            f.host.deliver(&github_turn).expect("github starts"),
            DeliveryState::Started
        );
        f.runner.gate(1).release(TurnOutcome {
            reply: Some("GITHUB".to_string()),
        });
        let reply = f
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("github reply queued");
        assert_eq!(reply.route, "owner/wisp#42");
        assert_eq!(reply.session_id, github_key.session_id());
        assert_eq!(reply.text, "GITHUB");
        assert!(f.scratch.path().join(&telegram_turn.session_id).is_dir());
        assert!(f.scratch.path().join(&github_turn.session_id).is_dir());
    }

    #[test]
    fn linear_and_twilio_turns_start_sessions_and_queue_their_routes() {
        let f = fixture("v2-adapters");
        let linear_key = ConversationKey::new(
            Adapter::Linear,
            Scope::Channel,
            "ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9",
        )
        .expect("linear key");
        let linear_turn = ChannelTurn {
            conversation: "linear:channel:ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9".to_string(),
            session_id: linear_key.session_id().to_string(),
            receipt: "linear:delivery-1".to_string(),
            prompt: "linear prompt".to_string(),
        };
        assert_eq!(
            f.host.deliver(&linear_turn).expect("linear starts"),
            DeliveryState::Started
        );
        f.runner.gate(0).release(TurnOutcome {
            reply: Some("LINEAR".to_string()),
        });
        let reply = f
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("linear reply queued");
        assert_eq!(reply.route, "ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9");
        assert_eq!(
            reply.conversation,
            "linear:channel:ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9"
        );
        assert_eq!(reply.session_id, linear_key.session_id());
        assert_eq!(reply.text, "LINEAR");

        let twilio_key =
            ConversationKey::new(Adapter::Twilio, Scope::Dm, "+15550001111.+15552223333")
                .expect("twilio key");
        let twilio_turn = ChannelTurn {
            conversation: "twilio:dm:+15550001111.+15552223333".to_string(),
            session_id: twilio_key.session_id().to_string(),
            receipt: "twilio:SM0123456789abcdef0123456789abcdef".to_string(),
            prompt: "sms prompt".to_string(),
        };
        assert_eq!(
            f.host.deliver(&twilio_turn).expect("twilio starts"),
            DeliveryState::Started
        );
        f.runner.gate(1).release(TurnOutcome {
            reply: Some("TWILIO".to_string()),
        });
        let reply = f
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("twilio reply queued");
        assert_eq!(reply.route, "+15550001111.+15552223333");
        assert_eq!(reply.session_id, twilio_key.session_id());
        assert_eq!(reply.text, "TWILIO");
        assert!(f.scratch.path().join(&linear_turn.session_id).is_dir());
        assert!(f.scratch.path().join(&twilio_turn.session_id).is_dir());
    }

    #[test]
    fn teams_turns_start_sessions_and_queue_their_routes() {
        let f = fixture("v3-teams");
        let conversation = "19:abc@thread.tacv2";
        let teams_key =
            ConversationKey::new(Adapter::Teams, Scope::Channel, conversation).expect("teams key");
        let teams_turn = ChannelTurn {
            conversation: format!("teams:channel:{conversation}"),
            session_id: teams_key.session_id().to_string(),
            receipt: "teams:activity-1".to_string(),
            prompt: "teams prompt".to_string(),
        };
        assert_eq!(
            f.host.deliver(&teams_turn).expect("teams starts"),
            DeliveryState::Started
        );
        f.runner.gate(0).release(TurnOutcome {
            reply: Some("TEAMS".to_string()),
        });
        let reply = f
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("teams reply queued");
        assert_eq!(reply.route, conversation);
        assert_eq!(reply.conversation, format!("teams:channel:{conversation}"));
        assert_eq!(reply.session_id, teams_key.session_id());
        assert_eq!(reply.text, "TEAMS");
        assert!(f.scratch.path().join(&teams_turn.session_id).is_dir());
    }

    #[test]
    fn chatsdk_turns_start_sessions_and_queue_their_routes() {
        let f = fixture("v4-chatsdk");
        let conversation = "room-1";
        let key =
            ConversationKey::new(Adapter::ChatSdk, Scope::Channel, conversation).expect("key");
        let turn = ChannelTurn {
            conversation: format!("chatsdk:channel:{conversation}"),
            session_id: key.session_id().to_string(),
            receipt: "chatsdk:msg-1".to_string(),
            prompt: "chatsdk prompt".to_string(),
        };
        assert_eq!(
            f.host.deliver(&turn).expect("chatsdk starts"),
            DeliveryState::Started
        );
        f.runner.gate(0).release(TurnOutcome {
            reply: Some("CHATSDK".to_string()),
        });
        let reply = f
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("chatsdk reply queued");
        assert_eq!(reply.route, conversation);
        assert_eq!(
            reply.conversation,
            format!("chatsdk:channel:{conversation}")
        );
        assert_eq!(reply.session_id, key.session_id());
        assert_eq!(reply.text, "CHATSDK");
        assert!(f.scratch.path().join(&turn.session_id).is_dir());
    }

    #[test]
    fn board_turns_start_sessions_and_queue_their_routes() {
        let f = fixture("v6-board");
        let root = "msg-root-1";
        let key = ConversationKey::new(Adapter::Board, Scope::Thread, root).expect("key");
        let turn = ChannelTurn {
            conversation: format!("board:thread:{root}"),
            session_id: key.session_id().to_string(),
            receipt: "board:msg-reply-1".to_string(),
            prompt: "board prompt".to_string(),
        };
        assert_eq!(
            f.host.deliver(&turn).expect("board starts"),
            DeliveryState::Started
        );
        f.runner.gate(0).release(TurnOutcome {
            reply: Some("BOARD".to_string()),
        });
        let reply = f
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("board reply queued");
        assert_eq!(reply.route, root);
        assert_eq!(reply.conversation, format!("board:thread:{root}"));
        assert_eq!(reply.session_id, key.session_id());
        assert_eq!(reply.text, "BOARD");
        assert!(f.scratch.path().join(&turn.session_id).is_dir());
    }

    #[test]
    fn recall_turns_start_sessions_and_queue_their_routes() {
        let f = fixture("v7-recall");
        let bot = "bot-1";
        let key = ConversationKey::new(Adapter::Recall, Scope::Meeting, bot).expect("key");
        let turn = ChannelTurn {
            conversation: format!("recall:meeting:{bot}"),
            session_id: key.session_id().to_string(),
            receipt: "recall:seg-0000000000000000".to_string(),
            prompt: "recall prompt".to_string(),
        };
        assert_eq!(
            f.host.deliver(&turn).expect("recall starts"),
            DeliveryState::Started
        );
        f.runner.gate(0).release(TurnOutcome {
            reply: Some("RECALL".to_string()),
        });
        let reply = f
            .replies
            .recv_timeout(Duration::from_secs(5))
            .expect("recall reply queued");
        assert_eq!(reply.route, bot);
        assert_eq!(reply.conversation, format!("recall:meeting:{bot}"));
        assert_eq!(reply.session_id, key.session_id());
        assert_eq!(reply.text, "RECALL");
        assert!(f.scratch.path().join(&turn.session_id).is_dir());
    }

    #[test]
    fn final_result_text_selection_and_bounded_reply_work() {
        let cases: &[(&str, Option<&str>)] = &[
            (
                r#"{"schema":"eve/final-result-v0","outcome":"completed","reply":"hello","error":null}"#,
                Some("hello"),
            ),
            (
                r#"{"schema":"eve/final-result-v0","outcome":"partial","reply":"part","error":null}"#,
                Some("part"),
            ),
            (
                r#"{"schema":"eve/final-result-v0","outcome":"completed","reply":"","error":null}"#,
                None,
            ),
            (
                r#"{"schema":"eve/final-result-v0","outcome":"failed","reply":null,"error":"boom"}"#,
                Some("wisp: boom"),
            ),
            (
                r#"{"schema":"eve/final-result-v0","outcome":"cancelled","reply":null,"error":null}"#,
                Some("wisp: turn cancelled"),
            ),
            ("not json", Some("wisp: turn failed (no final result)")),
            (
                r#"{"schema":"other","outcome":"completed","reply":"x"}"#,
                Some("wisp: turn failed (no final result)"),
            ),
        ];
        for (raw, expected) in cases {
            assert_eq!(
                parse_final_result(raw.as_bytes()).reply.as_deref(),
                *expected,
                "{raw}"
            );
        }
        let long = "a".repeat(MAX_REPLY_BYTES + 100);
        let bounded = bound_reply_text(long);
        assert!(bounded.len() <= MAX_REPLY_BYTES, "{}", bounded.len());
        assert!(bounded.ends_with(TRUNCATED_MARKER));
        let multi = "é".repeat(MAX_REPLY_BYTES);
        let bounded = bound_reply_text(multi);
        assert!(bounded.ends_with(TRUNCATED_MARKER));
        assert!(bounded.len() <= MAX_REPLY_BYTES);
    }

    fn host_over(
        dir: &Path,
        runner: Arc<FakeRunner>,
    ) -> (ChannelHost, Receiver<ChannelReply>, Arc<Mutex<Vec<String>>>) {
        let (tx, rx) = mpsc::channel();
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&logs);
        let log: LogFn = Arc::new(move |line: &str| {
            sink.lock().expect("logs lock").push(line.to_string());
        });
        let runner_dyn: Arc<dyn TurnRunner> = Arc::clone(&runner) as Arc<dyn TurnRunner>;
        let host = ChannelHost::new(dir.to_path_buf(), true, runner_dyn, tx, log);
        (host, rx, logs)
    }

    #[derive(Debug, Default)]
    struct JournalCheckingRunner {
        spawned: Mutex<Vec<TurnRequest>>,
        seen_at_spawn: Mutex<Vec<Vec<DeliveryRecord>>>,
        gates: Mutex<Vec<Arc<FakeGate>>>,
    }

    impl TurnRunner for JournalCheckingRunner {
        fn spawn(&self, request: &TurnRequest) -> Result<Box<dyn TurnHandle>, String> {
            let session = SessionId::new(request.session_id.clone()).expect("session id");
            let records = channel_delivery::read_records(
                &request.root.join(channel_delivery::DELIVERY_DIR),
                &session,
            )?;
            self.seen_at_spawn.lock().expect("seen lock").push(records);
            self.spawned
                .lock()
                .expect("spawned lock")
                .push(request.clone());
            let gate = Arc::new(FakeGate::default());
            self.gates
                .lock()
                .expect("gates lock")
                .push(Arc::clone(&gate));
            Ok(Box::new(FakeHandle { gate }))
        }
    }

    #[test]
    fn a_started_turn_records_its_delivery_before_the_child_spawns() {
        let scratch = Scratch::new("write-ahead");
        let runner = Arc::new(JournalCheckingRunner::default());
        let (tx, _rx) = mpsc::channel();
        let log: LogFn = Arc::new(|_: &str| {});
        let runner_dyn: Arc<dyn TurnRunner> = Arc::clone(&runner) as Arc<dyn TurnRunner>;
        let host = ChannelHost::new(scratch.path().to_path_buf(), true, runner_dyn, tx, log);
        let turn = slack_turn("C1", "slack:EvBefore", "hello");
        assert_eq!(
            host.deliver(&turn).expect("the idle turn starts"),
            DeliveryState::Started
        );
        let seen = runner.seen_at_spawn.lock().expect("seen lock");
        assert_eq!(seen.len(), 1, "one child spawned");
        assert_eq!(
            seen[0],
            vec![DeliveryRecord {
                session: turn.session_id.clone(),
                receipt: turn.receipt.clone(),
                state: DeliveryState::Started,
            }],
            "the started record is already journaled when the child spawns"
        );
        drop(seen);
        let gate = runner.gates.lock().expect("gates lock")[0].clone();
        gate.release(TurnOutcome { reply: None });
    }

    #[test]
    fn a_started_delivery_receipt_survives_a_fresh_host_without_a_second_turn() {
        let f = fixture("restart-started");
        let turn = slack_turn("C1", "slack:EvRestart", "hello");
        assert_eq!(
            f.host.deliver(&turn).expect("first starts"),
            DeliveryState::Started
        );
        f.runner.gate(0).release(TurnOutcome { reply: None });

        let runner2 = Arc::new(FakeRunner::default());
        let (host2, _rx2, _logs2) = host_over(f.scratch.path(), Arc::clone(&runner2));
        assert_eq!(
            host2.deliver(&turn).expect("redelivery after restart"),
            DeliveryState::Started
        );
        assert!(
            runner2.spawned().is_empty(),
            "a fresh host starts no second turn for the recorded receipt"
        );
        let session = SessionId::new(turn.session_id.clone()).expect("session");
        let records = channel_delivery::read_records(
            &f.scratch
                .path()
                .join(&turn.session_id)
                .join(channel_delivery::DELIVERY_DIR),
            &session,
        )
        .expect("journal reads");
        assert_eq!(records.len(), 1, "no second record is appended");
        assert_eq!(records[0].state, DeliveryState::Started);
    }

    #[test]
    fn a_steered_delivery_receipt_survives_a_fresh_host_without_a_second_steer() {
        let f = fixture("restart-steered");
        let first = slack_turn("C1", "slack:EvStart", "first");
        let session_id = first.session_id.clone();
        assert_eq!(
            f.host.deliver(&first).expect("starts"),
            DeliveryState::Started
        );
        let second = ChannelTurn {
            conversation: first.conversation.clone(),
            session_id: session_id.clone(),
            receipt: "slack:EvSteer".to_string(),
            prompt: "second".to_string(),
        };
        assert_eq!(
            f.host.deliver(&second).expect("busy steers"),
            DeliveryState::Steered
        );
        let root = f.scratch.path().join(&session_id);

        let runner2 = Arc::new(FakeRunner::default());
        let (host2, _rx2, _logs2) = host_over(f.scratch.path(), Arc::clone(&runner2));
        assert_eq!(
            host2.deliver(&second).expect("redelivery after restart"),
            DeliveryState::Steered
        );
        assert!(runner2.spawned().is_empty());
        let (messages, _) =
            inbox::read_from(&root.join(inbox::INBOX_FILE), 0).expect("inbox reads");
        assert_eq!(messages.len(), 1, "a restart appends no second steer line");
        f.runner.gate(0).release(TurnOutcome { reply: None });
    }

    #[test]
    fn a_delivery_journal_failure_refuses_the_turn_and_starts_nothing() {
        let f = fixture("journal-fail");
        let turn = slack_turn("C1", "slack:EvFail", "hello");
        let root = f.scratch.path().join(&turn.session_id);
        std::fs::create_dir_all(&root).expect("session root");
        std::fs::write(root.join(channel_delivery::DELIVERY_DIR), b"blocker")
            .expect("blocker file");
        let error = f.host.deliver(&turn).expect_err("journal failure refuses");
        assert!(error.contains("channel delivery"), "{error}");
        assert!(f.runner.spawned().is_empty(), "nothing started");
        assert!(!root.join(inbox::INBOX_FILE).exists(), "nothing steered");
    }

    #[test]
    fn an_inbox_failure_returns_err_without_starting_a_second_turn() {
        let f = fixture("inbox-fail");
        let first = slack_turn("C1", "slack:EvOne", "first");
        let session_id = first.session_id.clone();
        assert_eq!(
            f.host.deliver(&first).expect("starts"),
            DeliveryState::Started
        );
        let root = f.scratch.path().join(&session_id);
        std::fs::create_dir_all(root.join(inbox::INBOX_FILE)).expect("blocked inbox path");
        let second = ChannelTurn {
            conversation: first.conversation.clone(),
            session_id: session_id.clone(),
            receipt: "slack:EvBlocked".to_string(),
            prompt: "second".to_string(),
        };
        let error = f
            .host
            .deliver(&second)
            .expect_err("inbox failure is returned");
        assert!(error.contains("cannot write"), "{error}");
        assert_eq!(f.runner.spawned().len(), 1, "no second turn child");
        assert_eq!(
            f.host
                .deliver(&second)
                .expect("the record was consumed before the inbox failure"),
            DeliveryState::Steered
        );
        f.runner.gate(0).release(TurnOutcome { reply: None });
    }

    #[test]
    fn an_unreadable_delivery_journal_fails_closed() {
        let f = fixture("journal-corrupt");
        let turn = slack_turn("C1", "slack:EvCorrupt", "hello");
        let session = SessionId::new(turn.session_id.clone()).expect("session");
        let dir = f
            .scratch
            .path()
            .join(&turn.session_id)
            .join(channel_delivery::DELIVERY_DIR);
        channel_delivery::append_record(
            &dir,
            &session,
            &DeliveryRecord {
                session: turn.session_id.clone(),
                receipt: "slack:Older".to_string(),
                state: DeliveryState::Started,
            },
        )
        .expect("seed record");
        let mut corrupted = false;
        for entry in std::fs::read_dir(&dir).expect("journal dir") {
            let path = entry.expect("entry").path();
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("seg-"))
            {
                std::fs::write(&path, b"corrupt").expect("corrupt segment");
                corrupted = true;
            }
        }
        assert!(corrupted, "found a segment to corrupt");
        let error = f
            .host
            .deliver(&turn)
            .expect_err("an unreadable journal fails closed");
        assert!(error.contains("cannot read channel deliveries"), "{error}");
        assert!(f.runner.spawned().is_empty(), "nothing started");
    }

    fn plant_steer_note(root: &Path, session: &str, receipt: &str) {
        std::fs::create_dir_all(root).expect("session root");
        let session_id = SessionId::new(session.to_string()).expect("session id");
        let (mut writer, _) = corelib::segments::LockedSegmentWriter::create_or_recover(
            &root.join("segments"),
            session_id.clone(),
            corelib::writer::WriteMode::Strict,
            corelib::segments::SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
        )
        .expect("journal opens");
        let event = corelib::EventEnvelope {
            session: session_id,
            branch: corelib::BranchId::new("b").expect("branch"),
            sequence: corelib::Sequence::FIRST,
            parent: None,
            kind: EventKind::Custom,
            call: None,
            plugin: Some(corelib::PluginId::new("loop").expect("plugin")),
            schema: corelib::SchemaVersion::V0,
            payload: format!("{}\n{receipt}\nold prompt", looplib::STEER_NOTE_SCHEMA).into_bytes(),
        };
        writer
            .append(corelib::encode_envelope(&event).as_bytes())
            .expect("journal append");
        writer.commit().expect("journal commit");
        drop(writer);
    }
}
