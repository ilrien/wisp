//! The address contract both adapters share
//! (`docs/design/channels-v0.md`): one conversation key per platform
//! conversation, one session id derived from it, one receipt grammar,
//! one approval `custom_id` grammar.
//!
//! Nothing here knows Discord or Slack shapes; the adapters decide
//! which scope and id a platform event names and this module does the
//! rest, so a third adapter inherits the contract by calling it.

/// The adapter name a key carries. It is also the session prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adapter {
    Discord,
    Slack,
    Telegram,
    Github,
    Linear,
    Twilio,
    Teams,
    ChatSdk,
    Imessage,
    Board,
    Recall,
}

impl Adapter {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Telegram => "telegram",
            Self::Github => "github",
            Self::Linear => "linear",
            Self::Twilio => "twilio",
            Self::Teams => "teams",
            Self::ChatSdk => "chatsdk",
            Self::Imessage => "imessage",
            Self::Board => "board",
            Self::Recall => "recall",
        }
    }
}

/// The kind of conversation a key addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// A direct message: addressed to the bot by construction.
    Dm,
    /// A shared channel or guild conversation.
    Channel,
    /// A thread hanging off a channel conversation.
    Thread,
    /// One meeting (a Recall bot's meeting).
    Meeting,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dm => "dm",
            Self::Channel => "channel",
            Self::Thread => "thread",
            Self::Meeting => "meeting",
        }
    }
}

/// Why an address was refused. Every variant is a drop: the adapter
/// reports nothing to the platform and journals nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddressError {
    /// The platform id is empty.
    Empty,
    /// The platform id would need escaping to be a key or a session id.
    Unsyntaxable { id: String },
    /// The derived key or session id exceeds the identifier cap.
    TooLong { len: usize },
}

impl core::fmt::Display for AddressError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Empty => write!(f, "platform id must not be empty"),
            Self::Unsyntaxable { id } => {
                write!(f, "platform id {id:?} carries bytes a key cannot hold")
            }
            Self::TooLong { len } => write!(f, "derived identifier length {len} exceeds 128"),
        }
    }
}

/// The identifier syntax `corelib::ids` enforces, restated here and
/// tightened by one byte so the channels crate keeps no dependency on the
/// session crate: non-empty, at most 128 bytes, printable ASCII minus
/// space, quote, and backslash. A platform id never legitimately carries
/// whitespace, and a key with one would be ambiguous to read back.
fn is_valid_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && b != b'"' && b != b'\\')
}

/// One adapter conversation identity: `<adapter>:<scope>:<id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationKey {
    adapter: Adapter,
    scope: Scope,
    id: String,
    key: String,
    session_id: String,
    route: String,
}

impl ConversationKey {
    /// Builds a key for one platform conversation. An id that fails
    /// identifier syntax is refused rather than escaped: a key that
    /// needed quoting would carry a delimiter ambiguity into the
    /// session id, and the session id is the address that must survive
    /// a restart unchanged.
    pub fn new(adapter: Adapter, scope: Scope, id: &str) -> Result<Self, AddressError> {
        if id.is_empty() {
            return Err(AddressError::Empty);
        }
        if !is_valid_id(id) {
            return Err(AddressError::Unsyntaxable { id: id.to_string() });
        }
        let key = format!("{}:{}:{id}", adapter.as_str(), scope.as_str());
        if key.len() > 128 {
            return Err(AddressError::TooLong { len: key.len() });
        }
        let session_id = derive_session_id(adapter, scope, &key);
        Ok(Self {
            adapter,
            scope,
            id: id.to_string(),
            key,
            session_id,
            route: id.to_string(),
        })
    }

    /// Builds a thread key from the channel id and the thread's parent
    /// marker. Slack names a thread by its channel plus the parent
    /// timestamp; Discord names one by its own thread id, which the
    /// caller passes as `parent` only when it has no thread id.
    pub fn new_thread(
        adapter: Adapter,
        channel_id: &str,
        thread_marker: &str,
    ) -> Result<Self, AddressError> {
        if channel_id.is_empty() || thread_marker.is_empty() {
            return Err(AddressError::Empty);
        }
        if !is_valid_id(channel_id) {
            return Err(AddressError::Unsyntaxable {
                id: channel_id.to_string(),
            });
        }
        if !is_valid_id(thread_marker) {
            return Err(AddressError::Unsyntaxable {
                id: thread_marker.to_string(),
            });
        }
        let id = format!("{channel_id}.{thread_marker}");
        if !is_valid_id(&id) {
            return Err(AddressError::Unsyntaxable { id });
        }
        let mut key = Self::new(adapter, Scope::Thread, &id)?;
        key.route = format!("{channel_id}:{thread_marker}");
        Ok(key)
    }

    pub fn adapter(&self) -> Adapter {
        self.adapter
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    /// The platform conversation id the key was built from (for a
    /// thread, `<channel>.<marker>`).
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The full key: `<adapter>:<scope>:<id>`.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The wisp session id this conversation addresses.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// How an outbound reply to this conversation is addressed on the
    /// platform: the bare conversation id, or for a thread the channel
    /// followed by the thread's marker (`<channel>:<marker>`).
    pub fn route(&self) -> &str {
        &self.route
    }
}

/// The session id for a key: `<adapter>-<scope>-<32 hex characters>`.
///
/// The prefix is diagnostic and the digest is the identity, so two
/// conversations whose readable halves agree still land in different
/// sessions. The digest is FNV-1a-128 over the key (`digest_hex`): it is
/// in-crate, deterministic on every target, and adds no dependency to a
/// locked offline build. It is an identity, not a credential — a collision
/// would address one conversation's session from another and nothing here
/// defends against a deliberate one.
fn derive_session_id(adapter: Adapter, scope: Scope, key: &str) -> String {
    format!(
        "{}-{}-{}",
        adapter.as_str(),
        scope.as_str(),
        digest_hex(key)
    )
}

/// FNV-1a-128 of a conversation key, as 32 lowercase hex characters.
///
/// FNV is chosen because it is a few lines with no crate, and the
/// contract only needs stability and spread — not cryptographic strength.
pub fn digest_hex(key: &str) -> String {
    const OFFSET: u128 = 0x6c62272e07bb014262b821756295c58d;
    const PRIME: u128 = 0x0000000001000000000000000000013b;
    let mut hash = OFFSET;
    for byte in key.as_bytes() {
        hash ^= u128::from(*byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:032x}")
}

/// The receipt token an inbound turn carries: `<adapter>:<event id>`.
pub fn receipt(adapter: Adapter, event_id: &str) -> Option<String> {
    if event_id.is_empty() || !is_valid_id(event_id) {
        return None;
    }
    let token = format!("{}:{event_id}", adapter.as_str());
    if token.len() > 128 {
        return None;
    }
    Some(token)
}

/// The longest park id an approval component may name.
pub const MAX_QID_LEN: usize = 64;

/// Whether a string is a park id: 1..=64 bytes of printable ASCII with
/// no whitespace, colon, or NUL.
pub fn is_qid(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_QID_LEN
        && raw.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b':')
}

/// The component id grammar an approval click must carry.
pub const APPROVE_PREFIX: &str = "wisp-approve:";
pub const DENY_PREFIX: &str = "wisp-deny:";

/// Reads an approval decision out of a component `custom_id`.
///
/// Outside this grammar there is no answer: a foreign button, a
/// slash-command payload, or a malformed id reads as `None` rather than
/// as consent the adapter inferred.
pub fn decision_from_custom_id(custom_id: &str) -> Option<bool> {
    if let Some(qid) = custom_id.strip_prefix(APPROVE_PREFIX) {
        return is_qid(qid).then_some(true);
    }
    if let Some(qid) = custom_id.strip_prefix(DENY_PREFIX) {
        return is_qid(qid).then_some(false);
    }
    None
}

/// The `custom_id` an approval component carries. The host and the
/// adapters both use this, so a component the host offered is one the
/// adapter can read back.
pub fn approval_custom_id(qid: &str, allow: bool) -> Option<String> {
    if !is_qid(qid) {
        return None;
    }
    let prefix = if allow { APPROVE_PREFIX } else { DENY_PREFIX };
    Some(format!("{prefix}{qid}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversation_key_carries_adapter_scope_and_id() {
        let key = ConversationKey::new(Adapter::Discord, Scope::Dm, "123456789012345678")
            .expect("a numeric channel id is a key id");
        assert_eq!(key.key(), "discord:dm:123456789012345678");
        assert_eq!(key.adapter(), Adapter::Discord);
        assert_eq!(key.scope(), Scope::Dm);
        assert_eq!(key.id(), "123456789012345678");
    }

    #[test]
    fn session_id_is_stable_and_bounded() {
        let a = ConversationKey::new(Adapter::Slack, Scope::Channel, "C0123456789").expect("key");
        let b = ConversationKey::new(Adapter::Slack, Scope::Channel, "C0123456789").expect("key");
        assert_eq!(a.session_id(), b.session_id());
        assert!(a.session_id().starts_with("slack-channel-"));
        assert_eq!(a.session_id().len(), "slack-channel-".len() + 32);
        assert!(is_valid_id(a.session_id()));
    }

    #[test]
    fn adapters_derive_the_same_shape_of_session_id() {
        let discord = ConversationKey::new(Adapter::Discord, Scope::Channel, "c1").expect("key");
        let slack = ConversationKey::new(Adapter::Slack, Scope::Channel, "c1").expect("key");
        assert_ne!(discord.session_id(), slack.session_id());
        let discord_digest = discord
            .session_id()
            .strip_prefix("discord-channel-")
            .expect("the discord prefix");
        let slack_digest = slack
            .session_id()
            .strip_prefix("slack-channel-")
            .expect("the slack prefix");
        assert_eq!(discord_digest.len(), 32);
        assert_eq!(slack_digest.len(), 32);
        assert_ne!(discord_digest, slack_digest, "the key is in the digest");
    }

    #[test]
    fn every_adapter_builds_its_own_prefix_and_the_same_digest_width() {
        for (adapter, name) in [
            (Adapter::Discord, "discord"),
            (Adapter::Slack, "slack"),
            (Adapter::Telegram, "telegram"),
            (Adapter::Github, "github"),
            (Adapter::Linear, "linear"),
            (Adapter::Twilio, "twilio"),
            (Adapter::Teams, "teams"),
            (Adapter::ChatSdk, "chatsdk"),
            (Adapter::Imessage, "imessage"),
            (Adapter::Board, "board"),
            (Adapter::Recall, "recall"),
        ] {
            let key = ConversationKey::new(adapter, Scope::Channel, "same").expect("key");
            assert_eq!(key.key(), format!("{name}:channel:same"));
            let prefix = format!("{name}-channel-");
            let digest = key
                .session_id()
                .strip_prefix(&prefix)
                .expect("the adapter prefix");
            assert_eq!(digest.len(), 32);
            assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
            let expected_receipt = format!("{name}:ev-1");
            assert_eq!(
                receipt(adapter, "ev-1").as_deref(),
                Some(expected_receipt.as_str())
            );
        }
    }

    #[test]
    fn a_forum_topic_and_a_group_are_mutually_exclusive_keys() {
        let group = ConversationKey::new(Adapter::Telegram, Scope::Channel, "-1001").expect("key");
        let topic =
            ConversationKey::new_thread(Adapter::Telegram, "-1001", "77").expect("thread key");
        assert_eq!(group.key(), "telegram:channel:-1001");
        assert_eq!(topic.key(), "telegram:thread:-1001.77");
        assert_eq!(topic.route(), "-1001:77");
        let issue = ConversationKey::new(Adapter::Github, Scope::Channel, "owner/wisp#42")
            .expect("issue key");
        assert_eq!(issue.key(), "github:channel:owner/wisp#42");
        assert_eq!(issue.route(), "owner/wisp#42");
        let linear = ConversationKey::new(
            Adapter::Linear,
            Scope::Channel,
            "ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9",
        )
        .expect("linear issue key");
        assert_eq!(
            linear.key(),
            "linear:channel:ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9"
        );
        assert_eq!(linear.route(), "ENG/2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9");
        let twilio = ConversationKey::new(Adapter::Twilio, Scope::Dm, "+15550001111.+15552223333")
            .expect("twilio dm key");
        assert_eq!(twilio.key(), "twilio:dm:+15550001111.+15552223333");
        assert_eq!(twilio.route(), "+15550001111.+15552223333");
    }

    #[test]
    fn an_id_that_needs_escaping_is_refused_not_quoted() {
        for bad in ["", "a\\b", "a\"b", "a\u{7f}", "a\tb", "café"] {
            assert!(
                ConversationKey::new(Adapter::Slack, Scope::Channel, bad).is_err(),
                "{bad:?} must not become a key"
            );
        }
        let long = "a".repeat(129);
        assert!(matches!(
            ConversationKey::new(Adapter::Slack, Scope::Channel, &long),
            Err(AddressError::Unsyntaxable { .. } | AddressError::TooLong { .. })
        ));
    }

    #[test]
    fn thread_keys_name_the_channel_and_the_marker() {
        let key = ConversationKey::new_thread(Adapter::Slack, "C1", "1700000000.000100")
            .expect("a timestamp marker is a valid id");
        assert_eq!(key.key(), "slack:thread:C1.1700000000.000100");
        assert_eq!(key.scope(), Scope::Thread);
        assert_eq!(key.id(), "C1.1700000000.000100");
        assert!(ConversationKey::new_thread(Adapter::Slack, "C1", "").is_err());
    }

    #[test]
    fn receipt_grammar_is_adapter_scoped_and_bounded() {
        assert_eq!(
            receipt(Adapter::Discord, "111").as_deref(),
            Some("discord:111")
        );
        assert_eq!(
            receipt(Adapter::Slack, "Ev123").as_deref(),
            Some("slack:Ev123")
        );
        assert_eq!(
            receipt(Adapter::Linear, "234d1a4e-b617-4388-90fe-adc3633d6b72").as_deref(),
            Some("linear:234d1a4e-b617-4388-90fe-adc3633d6b72")
        );
        assert_eq!(
            receipt(Adapter::Twilio, "SM0123456789abcdef0123456789abcdef").as_deref(),
            Some("twilio:SM0123456789abcdef0123456789abcdef")
        );
        assert_eq!(receipt(Adapter::Slack, ""), None);
        assert_eq!(receipt(Adapter::Slack, "a b"), None);
        let long = "a".repeat(128);
        assert_eq!(receipt(Adapter::Slack, &long), None);
    }

    #[test]
    fn qids_hold_their_byte_window() {
        assert!(is_qid("q-1"));
        assert!(is_qid(&"a".repeat(MAX_QID_LEN)));
        assert!(!is_qid(&"a".repeat(MAX_QID_LEN + 1)));
        assert!(!is_qid(""));
        assert!(!is_qid("a b"));
        assert!(!is_qid("a:b"));
    }

    #[test]
    fn the_custom_id_grammar_round_trips_and_reads_nothing_else() {
        let id = approval_custom_id("q-1", true).expect("a qid makes a component id");
        assert_eq!(id, "wisp-approve:q-1");
        assert_eq!(decision_from_custom_id(&id), Some(true));
        let id = approval_custom_id("q-1", false).expect("a qid makes a component id");
        assert_eq!(id, "wisp-deny:q-1");
        assert_eq!(decision_from_custom_id(&id), Some(false));
        assert_eq!(approval_custom_id("a b", true), None);
        for foreign in [
            "",
            "btn",
            "wisp-approve:",
            "wisp-approve:a b",
            "wisp-approve:a:b",
            "wisp-yes:q-1",
            "approve:q-1",
        ] {
            assert_eq!(decision_from_custom_id(foreign), None, "{foreign:?}");
        }
    }
}
