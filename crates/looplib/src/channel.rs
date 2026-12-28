//! Channel seam (fork carve-out, 2026-12-22): first-party
//! in-process channel modules compiled into the host implement this.
//! Contract-first: every new behavior ships with conformance coverage.
//! The trait stays host-loop-agnostic so either seam fits.
//!
//! The seam is typed the way `docs/design/channels-v0.md` states it:
//! adapters map platform events to a [`ChannelTurn`] addressed to a
//! session, to a [`ChannelDecision`] settling that session's parked
//! approval, and to a [`ChannelReply`] going back out. What consumes
//! a turn is a [`SessionSink`], implemented by the host, so an
//! adapter never learns how a session is stored or started.
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use pluginapi::registry::Disposable;

/// A messaging channel: owns its loop (reconnect, owner gate, delivery,
/// mirroring) inside the host process. `stop` is the host's shutdown
/// flag; start returns Err with the reason when it cannot run.
pub trait Channel: core::fmt::Debug + Disposable {
    fn start(&mut self, stop: Arc<AtomicBool>) -> Result<(), String>;
    fn describe(&self) -> String;
    /// Sends one reply for a conversation this adapter owns. An adapter
    /// that cannot send answers `Err` with a bounded reason; the host
    /// logs it and keeps going, because a reply is not a turn's
    /// settlement.
    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String>;
}

/// Where one inbound message goes, and what proves it arrived.
///
/// `conversation` is the adapter's own conversation key (the platform
/// identity, opaque here); `session_id` is the wisp session the
/// adapter addressed; `receipt` is the adapter-scoped event identity
/// the session's journal keeps; `prompt` is the model-facing text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelTurn {
    pub conversation: String,
    pub session_id: String,
    pub receipt: String,
    pub prompt: String,
}

/// One approval answer arriving from a platform component.
///
/// `qid` names the park the session published to its outbox — never a
/// platform token, so a stale or forged click cannot settle a later
/// question. `receipt` is the component interaction's own id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelDecision {
    pub session_id: String,
    pub qid: String,
    pub allow: bool,
    /// Free-form answer text for a parked `question` request; `None`
    /// on a consent decision (`confirm`).
    pub answer: Option<String>,
    pub receipt: String,
}

/// One outbound reply, addressed the way the platform sent it.
///
/// `conversation` is the key the turn carried (so a host can tell
/// which session spoke); `route` is the adapter's own addressing for
/// the send — a channel id, or a channel and thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelReply {
    pub conversation: String,
    pub session_id: String,
    pub route: String,
    pub text: String,
}

/// What the session side did with a turn, as far as the adapter needs
/// to know. The adapter reports this; it never decides it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryState {
    /// The turn started a fresh session turn.
    Started,
    /// The turn waits behind the session's active turn.
    Queued,
    /// The turn joined the session's running turn as a steer.
    Steered,
}

impl DeliveryState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Queued => "queued",
            Self::Steered => "steered",
        }
    }
}

/// The session side of the seam. The host implements this; adapters
/// only call it. Failures are reasons the host logs — an adapter has
/// no retry policy of its own.
pub trait SessionSink: core::fmt::Debug + Send + Sync {
    fn deliver(&self, turn: &ChannelTurn) -> Result<DeliveryState, String>;
    fn decide(&self, decision: &ChannelDecision) -> Result<(), String>;
}
