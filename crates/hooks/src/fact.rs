//! The closed hookable-fact vocabulary, event maps, and channel scopes
//! (`docs/design/hooks-v1.md`).
//!
//! Every fact a v1 event map can name is a [`FactName`]; the six v0
//! session event names are part of it and stay exact. [`EventMap`] carries
//! the named list and the `*` wildcard over the whole set.
//! [`ChannelScope`] is the optional `channel:` selector: it matches only
//! facts whose conversation key (`<adapter>:<scope>:<id>`) names that
//! adapter (and optional scope).

use corelib::ids::SessionId;
use looplib::channel::{ChannelDecision, ChannelReply, ChannelTurn};

use crate::SessionEvent;

macro_rules! fact_names {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        /// One hookable fact name. The wire `event` discriminator is
        /// `as_str()`; the vocabulary is closed and additive extensions
        /// are new variants, never renamed strings.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum FactName {
            $($variant),+
        }

        impl FactName {
            /// Every fact name, in documentation order.
            pub const ALL: &'static [FactName] = &[$(FactName::$variant),+];

            /// The exact wire name.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(FactName::$variant => $name),+
                }
            }

            /// Parses a wire name; unknown names are refused rather than
            /// guessed.
            pub fn parse(raw: &str) -> Option<Self> {
                match raw {
                    $($name => Some(FactName::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

fact_names! {
    SessionStarted => "session_started",
    TurnStarted => "turn_started",
    ToolCompleted => "tool_completed",
    TurnCompleted => "turn_completed",
    TaskCompleted => "task_completed",
    SessionFinished => "session_finished",
    SessionPhase => "session_phase",
    TurnMarker => "turn_marker",
    Message => "message",
    CallAdmitted => "call_admitted",
    CallSettled => "call_settled",
    Usage => "usage",
    UserPrompt => "user_prompt",
    SteerNote => "steer_note",
    CmdNote => "cmd_note",
    Compaction => "compaction",
    ContextCleared => "context_cleared",
    AgentToolScope => "agent_tool_scope",
    ProviderFailure => "provider_failure",
    ImageAttached => "image_attached",
    EditReceipt => "edit_receipt",
    TurnProvider => "turn_provider",
    AbandonedBranch => "abandoned_branch",
    RunFactCall => "run_fact_call",
    RunFactApproval => "run_fact_approval",
    SpendAttempt => "spend_attempt",
    SpendReservation => "spend_reservation",
    PaidReservation => "paid_reservation",
    GoalOpened => "goal_opened",
    GoalProgress => "goal_progress",
    GoalCompleted => "goal_completed",
    GoalBlocked => "goal_blocked",
    SubagentSpawned => "subagent_spawned",
    SubagentChildStarted => "subagent_child_started",
    SubagentChildCompleted => "subagent_child_completed",
    SubagentFailed => "subagent_failed",
    SubagentReviewStarted => "subagent_review_started",
    SubagentReviewCompleted => "subagent_review_completed",
    QueueRunOpened => "queue_run_opened",
    QueueItemStarted => "queue_item_started",
    QueueItemSettled => "queue_item_settled",
    QueueRunClosed => "queue_run_closed",
    ScheduleFireDue => "schedule_fire_due",
    ScheduleFireStarted => "schedule_fire_started",
    ScheduleFireSettled => "schedule_fire_settled",
    ScheduleFireDeferred => "schedule_fire_deferred",
    ScheduleFireCoalesced => "schedule_fire_coalesced",
    ChannelTurn => "channel_turn",
    ChannelDecision => "channel_decision",
    ChannelReply => "channel_reply",
}

impl FactName {
    /// The fact name a v0 [`SessionEvent`] projects to.
    pub fn from_session_event(event: &SessionEvent) -> Self {
        match event {
            SessionEvent::Started { .. } => FactName::SessionStarted,
            SessionEvent::TurnStarted { .. } => FactName::TurnStarted,
            SessionEvent::ToolCompleted { .. } => FactName::ToolCompleted,
            SessionEvent::TurnCompleted { .. } => FactName::TurnCompleted,
            SessionEvent::TaskCompleted { .. } => FactName::TaskCompleted,
            SessionEvent::Finished { .. } => FactName::SessionFinished,
        }
    }
}

/// One hook's fact subscription: a named set from the closed vocabulary
/// and/or the `*` wildcard, which matches every fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventMap {
    wildcard: bool,
    names: Vec<FactName>,
}

impl EventMap {
    /// The implicit v0 map: every hookable fact.
    pub fn any() -> Self {
        Self {
            wildcard: true,
            names: Vec::new(),
        }
    }

    /// Parses a comma-separated `events:` value. Tokens are trimmed; `*`
    /// sets the wildcard; every other token must be a fact name from
    /// [`FactName::ALL`]. Empty tokens, duplicate tokens, and unknown
    /// names are refused.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("events must name at least one hookable fact or `*`".to_string());
        }
        let mut wildcard = false;
        let mut names: Vec<FactName> = Vec::new();
        for part in trimmed.split(',') {
            let token = part.trim();
            if token.is_empty() {
                return Err("events list has an empty entry".to_string());
            }
            if token == "*" {
                if wildcard {
                    return Err("duplicate event \"*\"".to_string());
                }
                wildcard = true;
                continue;
            }
            let Some(fact) = FactName::parse(token) else {
                return Err(format!(
                    "unknown event {token:?}; expected `*` or a hookable fact name"
                ));
            };
            if names.contains(&fact) {
                return Err(format!("duplicate event {token:?}"));
            }
            names.push(fact);
        }
        if !wildcard && names.is_empty() {
            return Err("events must name at least one hookable fact or `*`".to_string());
        }
        if wildcard {
            names.clear();
        }
        Ok(Self { wildcard, names })
    }

    /// Whether the wildcard `*` is set.
    pub fn is_wildcard(&self) -> bool {
        self.wildcard
    }

    /// The named facts, in declaration order.
    pub fn names(&self) -> &[FactName] {
        &self.names
    }

    /// Whether this map subscribes to `fact`.
    pub fn matches(&self, fact: FactName) -> bool {
        self.wildcard || self.names.contains(&fact)
    }

    /// The map as display tokens (`*` first when set, then the named
    /// facts in declaration order).
    pub fn tokens(&self) -> Vec<String> {
        let mut tokens = Vec::new();
        if self.wildcard {
            tokens.push("*".to_string());
        }
        tokens.extend(self.names.iter().map(|fact| fact.as_str().to_string()));
        tokens
    }

    /// One-line form: `*` or the comma-joined names.
    pub fn describe(&self) -> String {
        self.tokens().join(",")
    }
}

impl Default for EventMap {
    fn default() -> Self {
        Self::any()
    }
}

/// The conversation scope a channel-scoped hook binds to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelScopeKind {
    Dm,
    Channel,
    Thread,
}

impl ChannelScopeKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dm => "dm",
            Self::Channel => "channel",
            Self::Thread => "thread",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "dm" => Some(Self::Dm),
            "channel" => Some(Self::Channel),
            "thread" => Some(Self::Thread),
            _ => None,
        }
    }
}

/// A hook declaration's optional `channel:` selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelScope {
    /// No selector: every fact, including channel-less ones.
    Any,
    /// One adapter, any of its conversation scopes.
    Adapter { adapter: String },
    /// One adapter and one conversation scope.
    AdapterScope {
        adapter: String,
        scope: ChannelScopeKind,
    },
}

impl ChannelScope {
    /// Parses `*`, `<adapter>`, or `<adapter>:<scope>`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("channel must be `*`, `<adapter>`, or `<adapter>:<scope>`".to_string());
        }
        if trimmed == "*" {
            return Ok(Self::Any);
        }
        let mut parts = trimmed.split(':');
        let adapter = match parts.next() {
            Some(adapter) => adapter,
            None => {
                return Err("channel must be `*`, `<adapter>`, or `<adapter>:<scope>`".to_string())
            }
        };
        if !valid_adapter(adapter) {
            return Err(format!(
                "channel adapter {adapter:?} must be 1..=32 bytes of [a-z0-9][a-z0-9._-]*"
            ));
        }
        let scope = match parts.next() {
            None => None,
            Some(word) => match ChannelScopeKind::parse(word) {
                Some(scope) => Some(scope),
                None => {
                    return Err(format!(
                        "channel scope {word:?} must be dm, channel, or thread"
                    ))
                }
            },
        };
        if parts.next().is_some() {
            return Err("channel must be `*`, `<adapter>`, or `<adapter>:<scope>`".to_string());
        }
        Ok(match scope {
            None => Self::Adapter {
                adapter: adapter.to_string(),
            },
            Some(scope) => Self::AdapterScope {
                adapter: adapter.to_string(),
                scope,
            },
        })
    }

    /// Whether a fact carrying `conversation` (the `<adapter>:<scope>:<id>`
    /// key) belongs to this scope. `Any` matches facts with no channel key
    /// too; every scoped selector fails closed on a missing or malformed
    /// key.
    pub fn matches_conversation(&self, conversation: Option<&str>) -> bool {
        match self {
            Self::Any => true,
            Self::Adapter { adapter } => conversation
                .and_then(parse_conversation)
                .is_some_and(|(key_adapter, _)| key_adapter == adapter),
            Self::AdapterScope { adapter, scope } => conversation
                .and_then(parse_conversation)
                .is_some_and(|(key_adapter, key_scope)| {
                    key_adapter == adapter && key_scope == *scope
                }),
        }
    }

    /// One-line form for listings.
    pub fn describe(&self) -> String {
        match self {
            Self::Any => "*".to_string(),
            Self::Adapter { adapter } => adapter.clone(),
            Self::AdapterScope { adapter, scope } => format!("{adapter}:{}", scope.as_str()),
        }
    }
}

impl Default for ChannelScope {
    fn default() -> Self {
        Self::Any
    }
}

fn valid_adapter(adapter: &str) -> bool {
    let mut bytes = adapter.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) || adapter.len() > 32 {
        return false;
    }
    bytes.all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'-' | b'_')
    })
}

fn parse_conversation(key: &str) -> Option<(&str, ChannelScopeKind)> {
    let mut parts = key.splitn(3, ':');
    let adapter = parts.next()?;
    let scope = parts.next()?;
    let id = parts.next()?;
    if adapter.is_empty() || id.is_empty() {
        return None;
    }
    let scope = ChannelScopeKind::parse(scope)?;
    Some((adapter, scope))
}

/// One fact handed to the hook dispatcher. `channel` is the conversation
/// key (`<adapter>:<scope>:<id>`) when the fact belongs to a channel
/// conversation; `fields` are bounded flat string fields encoded after
/// `event`, `session`, and optional `channel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookFact {
    pub event: FactName,
    pub session: SessionId,
    pub channel: Option<String>,
    pub fields: Vec<(String, String)>,
}

impl HookFact {
    pub fn new(event: FactName, session: SessionId) -> Self {
        Self {
            event,
            session,
            channel: None,
            fields: Vec::new(),
        }
    }

    pub fn with_channel(mut self, conversation: impl Into<String>) -> Self {
        self.channel = Some(conversation.into());
        self
    }

    pub fn with_field(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.fields.push((key.into(), value.into()));
        self
    }

    /// The inbound channel turn fact. The prompt text is deliberately not
    /// copied; the receipt is the bounded metadata hook frames carry.
    pub fn channel_turn(turn: &ChannelTurn) -> Result<Self, String> {
        let session = SessionId::new(&turn.session_id).map_err(|_| {
            format!(
                "channel turn session {:?} is not a session id",
                turn.session_id
            )
        })?;
        Ok(Self::new(FactName::ChannelTurn, session)
            .with_channel(turn.conversation.clone())
            .with_field("receipt", turn.receipt.clone()))
    }

    /// The channel approval-decision fact. `ChannelDecision` in the v0
    /// seam carries no conversation field, so the scope is present only
    /// when the host supplies the adapter's conversation key.
    pub fn channel_decision(
        decision: &ChannelDecision,
        conversation: Option<&str>,
    ) -> Result<Self, String> {
        let session = SessionId::new(&decision.session_id).map_err(|_| {
            format!(
                "channel decision session {:?} is not a session id",
                decision.session_id
            )
        })?;
        let mut fact = Self::new(FactName::ChannelDecision, session)
            .with_field("qid", decision.qid.clone())
            .with_field("allow", if decision.allow { "1" } else { "0" })
            .with_field("receipt", decision.receipt.clone());
        if let Some(conversation) = conversation {
            fact = fact.with_channel(conversation);
        }
        Ok(fact)
    }

    /// The outbound channel reply fact.
    pub fn channel_reply(reply: &ChannelReply) -> Result<Self, String> {
        let session = SessionId::new(&reply.session_id).map_err(|_| {
            format!(
                "channel reply session {:?} is not a session id",
                reply.session_id
            )
        })?;
        Ok(Self::new(FactName::ChannelReply, session)
            .with_channel(reply.conversation.clone())
            .with_field("route", reply.route.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vocabulary_is_closed_unique_and_round_trips() {
        assert_eq!(FactName::ALL.len(), 50);
        let mut names = std::collections::BTreeSet::new();
        for fact in FactName::ALL {
            let name = fact.as_str();
            assert!(!name.is_empty());
            assert!(
                name.bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'),
                "{name} is snake_case"
            );
            assert!(names.insert(name), "{name} listed twice");
            assert_eq!(FactName::parse(name), Some(*fact), "{name} round-trips");
        }
        assert_eq!(FactName::parse("turn_*"), None);
        assert_eq!(FactName::parse(""), None);
    }

    #[test]
    fn the_six_v0_session_events_map_to_their_frozen_names() {
        let session = SessionId::new("s").expect("session id");
        assert_eq!(
            FactName::from_session_event(&SessionEvent::Started {
                session: session.clone()
            }),
            FactName::SessionStarted
        );
        assert_eq!(
            FactName::from_session_event(&SessionEvent::TurnStarted {
                session: session.clone(),
                turn: 1
            }),
            FactName::TurnStarted
        );
        assert_eq!(
            FactName::from_session_event(&SessionEvent::ToolCompleted {
                session: session.clone(),
                tool: "fs_read".to_string(),
                ok: true
            }),
            FactName::ToolCompleted
        );
        assert_eq!(
            FactName::from_session_event(&SessionEvent::TurnCompleted {
                session: session.clone(),
                turn: 1,
                outcome: "done".to_string()
            }),
            FactName::TurnCompleted
        );
        assert_eq!(
            FactName::from_session_event(&SessionEvent::TaskCompleted {
                session: session.clone(),
                task: tasks::TaskId::new("task-1").expect("task id"),
                label: "job".to_string(),
                status: tasks::TaskStatus::Succeeded,
                output_bytes: 1,
                error: None
            }),
            FactName::TaskCompleted
        );
        assert_eq!(
            FactName::from_session_event(&SessionEvent::Finished {
                session,
                outcome: "done".to_string()
            }),
            FactName::SessionFinished
        );
    }

    #[test]
    fn event_maps_match_named_and_wildcard_facts_and_refuse_typos() {
        let named = EventMap::parse("session_started, turn_completed").expect("named map");
        assert!(named.matches(FactName::SessionStarted));
        assert!(named.matches(FactName::TurnCompleted));
        assert!(!named.matches(FactName::ToolCompleted));
        assert!(!named.is_wildcard());
        assert_eq!(named.describe(), "session_started,turn_completed");

        let wildcard = EventMap::parse("*").expect("wildcard map");
        assert!(wildcard.is_wildcard());
        for fact in FactName::ALL {
            assert!(
                wildcard.matches(*fact),
                "wildcard matches {}",
                fact.as_str()
            );
        }
        assert_eq!(wildcard.describe(), "*");

        assert!(EventMap::parse("").is_err());
        assert!(EventMap::parse("session_started,").is_err());
        assert!(EventMap::parse("session_started, session_started").is_err());
        assert!(EventMap::parse("turn_*").is_err());
        assert!(EventMap::parse("session_started, nope").is_err());
        assert!(EventMap::parse("*, *").is_err());
        let mixed = EventMap::parse("*, session_started").expect("wildcard plus a name");
        assert!(mixed.is_wildcard());
        assert_eq!(mixed.describe(), "*");
        assert!(mixed.names().is_empty());
        assert!(EventMap::parse("*, nope").is_err());
        assert!(EventMap::any().matches(FactName::ChannelTurn));
    }

    #[test]
    fn channel_scopes_parse_and_match_only_their_conversation() {
        let any = ChannelScope::parse("*").expect("any");
        assert_eq!(any, ChannelScope::Any);
        assert!(any.matches_conversation(None));

        let slack = ChannelScope::parse("slack").expect("adapter");
        assert_eq!(slack.describe(), "slack");
        assert!(slack.matches_conversation(Some("slack:dm:C1")));
        assert!(slack.matches_conversation(Some("slack:thread:C1.123")));
        assert!(!slack.matches_conversation(Some("discord:dm:42")));
        assert!(!slack.matches_conversation(None));
        assert!(!slack.matches_conversation(Some("slack")));
        assert!(!slack.matches_conversation(Some("slack:dm:")));

        let thread = ChannelScope::parse("slack:thread").expect("scoped");
        assert_eq!(thread.describe(), "slack:thread");
        assert!(thread.matches_conversation(Some("slack:thread:C1.123")));
        assert!(!thread.matches_conversation(Some("slack:channel:C1")));
        assert!(!thread.matches_conversation(Some("discord:thread:9")));
        assert!(!thread.matches_conversation(None));

        for bad in ["", "Slack", "slack:room", "slack:dm:extra", "-slack"] {
            assert!(ChannelScope::parse(bad).is_err(), "refuses {bad:?}");
        }
    }

    #[test]
    fn channel_fact_builders_carry_scope_and_bounded_metadata() {
        let turn = ChannelTurn {
            conversation: "slack:dm:C1".to_string(),
            session_id: "s".to_string(),
            receipt: "slack:Ev1".to_string(),
            prompt: "secret prompt text".to_string(),
        };
        let fact = HookFact::channel_turn(&turn).expect("turn fact");
        assert_eq!(fact.event, FactName::ChannelTurn);
        assert_eq!(fact.channel.as_deref(), Some("slack:dm:C1"));
        assert_eq!(
            fact.fields,
            vec![("receipt".to_string(), "slack:Ev1".to_string())]
        );
        assert!(
            !fact
                .fields
                .iter()
                .any(|(_, value)| value.contains("secret prompt")),
            "the prompt text is not copied into a hook fact"
        );

        let decision = ChannelDecision {
            session_id: "s".to_string(),
            qid: "q-1".to_string(),
            allow: true,
            receipt: "slack:T1".to_string(),
        };
        let unscoped = HookFact::channel_decision(&decision, None).expect("decision fact");
        assert_eq!(unscoped.channel, None);
        assert_eq!(
            unscoped.fields,
            vec![
                ("qid".to_string(), "q-1".to_string()),
                ("allow".to_string(), "1".to_string()),
                ("receipt".to_string(), "slack:T1".to_string()),
            ]
        );
        let scoped =
            HookFact::channel_decision(&decision, Some("discord:dm:42")).expect("scoped decision");
        assert_eq!(scoped.channel.as_deref(), Some("discord:dm:42"));

        let reply = ChannelReply {
            conversation: "slack:thread:C1.9".to_string(),
            session_id: "s".to_string(),
            route: "C1:9".to_string(),
            text: "reply text".to_string(),
        };
        let reply_fact = HookFact::channel_reply(&reply).expect("reply fact");
        assert_eq!(reply_fact.event, FactName::ChannelReply);
        assert_eq!(reply_fact.channel.as_deref(), Some("slack:thread:C1.9"));
        assert_eq!(
            reply_fact.fields,
            vec![("route".to_string(), "C1:9".to_string())]
        );

        let bad = ChannelTurn {
            conversation: "slack:dm:C1".to_string(),
            session_id: "bad\"session".to_string(),
            receipt: "r".to_string(),
            prompt: String::new(),
        };
        assert!(HookFact::channel_turn(&bad).is_err());
    }
}
