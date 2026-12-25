//! Provider-over-subprocess driver: [`SubprocessProvider`]
//! implements [`looplib::Provider`] over the public plugin
//! paths only — [`Supervisor::call`],
//! [`Supervisor::control_for`], [`Registry::provider_owner`],
//! [`ChildControl::try_notify`]. No provider-specific branch
//! exists in `core`, `supervise`, `pluginapi`, or
//! `loop`.

use std::fmt;
use std::time::{Duration, Instant};

use corelib::ids::PluginId;
use looplib::{Provider, ProviderEvent};
use pluginapi::registry::Registry;
use supervise::Supervisor;

use crate::wire::{FinishReason, WireEvent};

pub mod wire;

/// `provider/poll` round-trip deadline.
pub const DEFAULT_POLL_DEADLINE: Duration = Duration::from_secs(10);
/// `provider/cancel` fire-and-forget deadline.
pub const DEFAULT_CANCEL_DEADLINE: Duration = Duration::from_secs(2);
/// Idle re-poll budget before the turn is declared stalled.
pub const DEFAULT_MAX_IDLE_POLLS: u32 = 1000;
/// Wall-clock bound on one `poll()` call's idle spin before the
/// turn is declared stalled. Companions `DEFAULT_MAX_IDLE_POLLS`:
/// the count budget binds fast-idling plugins, this binds
/// slow-round-trip ones — 1000 polls at the full 10 s deadline
/// would otherwise hold the turn ~2.7 h.
pub const DEFAULT_MAX_IDLE_WALL: Duration = Duration::from_secs(60);
/// Latched error strings are diagnostic heads, never payloads.
pub const MAX_ERROR_CHARS: usize = 300;
/// The code a plugin refusal carries: the plugin took the request or
/// it did not, and the refusal is named so a caller can tell it from
/// a plugin that failed.
pub const REQUEST_REFUSED_CODE: i32 = -32000;

/// Poll shaping knobs (all bounded; zero `max_idle_polls` means
/// the first idle already stalls — useful in tests, loud in
/// production).
#[derive(Debug, Clone, Copy)]
pub struct PollConfig {
    /// Deadline per `provider/poll` round-trip.
    pub poll_deadline: Duration,
    /// Deadline for the best-effort `provider/cancel` call.
    pub cancel_deadline: Duration,
    /// Consecutive `idle`/empty-text events before `Stalled`.
    /// Productive frames (`text`, `tool_call`, `usage`) reset the
    /// count, so only a truly quiet plugin burns the budget.
    pub max_idle_polls: u32,
    /// Wall-clock bound on one `poll()` call's idle spin before
    /// `Stalled`, checked alongside `max_idle_polls`: whichever
    /// burns first ends the turn. Productive frames reset this
    /// too, so only a truly quiet plugin burns either budget.
    pub max_idle_wall: Duration,
}

impl Default for PollConfig {
    fn default() -> Self {
        PollConfig {
            poll_deadline: DEFAULT_POLL_DEADLINE,
            cancel_deadline: DEFAULT_CANCEL_DEADLINE,
            max_idle_polls: DEFAULT_MAX_IDLE_POLLS,
            max_idle_wall: DEFAULT_MAX_IDLE_WALL,
        }
    }
}

/// Accumulated usage counters (saturating; missing frames count 0).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsageCounters {
    /// Prompt tokens consumed.
    pub prompt: u64,
    /// Completion tokens generated.
    pub completion: u64,
    /// Provider-reported total.
    pub total: u64,
    /// Cached-input tokens re-read cheaply.
    pub cache_read: u64,
    /// Cached-input tokens written into cache.
    pub cache_write: u64,
}

/// Turn completion from the host's point of view. `Unknown` means
/// no finish arrived (transport death, plugin error, stall,
/// oversize refusal) — the turn's provider-side outcome is
/// unknowable, never a phantom success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    /// No terminal state yet.
    Pending,
    /// A `finish` arrived (any reason, including `cancelled`
    /// sent by the provider itself).
    Complete,
    /// The driver's own `cancel()` ran.
    Cancelled,
    /// No finish will ever arrive; see `take_error()`.
    Unknown,
}

/// Latched poll failure (diagnostic head only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriverError {
    /// `SuperviseError` (transport death, timeouts, output
    /// budget) or an uninterpretable plugin payload.
    Transport(String),
    /// Ordinary plugin error response (`CallFailure`): the child
    /// stays registered, but this turn has no finish.
    Plugin {
        /// Plugin error code.
        code: i32,
        /// Plugin error message.
        message: String,
    },
    /// Idle budget burned without a finish.
    Stalled,
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DriverError::Transport(head) => write!(f, "provider transport: {head}"),
            DriverError::Plugin { code, message } => {
                write!(f, "provider plugin error {code}: {message}")
            }
            DriverError::Stalled => write!(f, "provider stalled on idle"),
        }
    }
}

/// Failure to bind a provider name to a supervised plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// No `Provider` contribution under that name.
    UnknownProvider(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::UnknownProvider(name) => {
                write!(f, "unknown provider contribution: {name}")
            }
        }
    }
}

impl std::error::Error for ResolveError {}

fn head(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len() >= MAX_ERROR_CHARS {
            break;
        }
        match ch {
            c if c.is_ascii_graphic() || c == ' ' => out.push(c),
            _ => out.push(' '),
        }
    }
    out
}

/// A provider plugin driven through the public supervision paths.
/// One driver serves one turn sequence; construct a fresh driver
/// per run.
pub struct SubprocessProvider<'a> {
    supervisor: &'a mut Supervisor,
    plugin: PluginId,
    config: PollConfig,
    cancelled: bool,
    /// Stream over: `run_end` seen or a failure latched. A bare
    /// `finish` ends one turn but leaves the stream open for the
    /// next turn's events.
    finished: bool,
    outcome: TurnOutcome,
    /// A finished turn was delivered while the stream stayed
    /// open: the next `poll` starts a new turn and resets the
    /// outcome to `Pending` (per-turn diagnostics).
    turn_ended: bool,
    usage: UsageCounters,
    last_finish: Option<FinishReason>,
    error: Option<DriverError>,
}

impl<'a> SubprocessProvider<'a> {
    /// Binds `provider_name` through the registry: the owner must
    /// hold a committed `Provider` contribution, otherwise this
    /// refuses before any spawn or call.
    pub fn new(
        supervisor: &'a mut Supervisor,
        registry: &Registry,
        provider_name: &str,
        config: PollConfig,
    ) -> Result<Self, ResolveError> {
        let plugin = registry
            .provider_owner(provider_name)
            .cloned()
            .ok_or_else(|| ResolveError::UnknownProvider(provider_name.to_string()))?;
        Ok(SubprocessProvider::for_plugin(supervisor, plugin, config))
    }

    /// Binds to a plugin that is already known, without the registry.
    ///
    /// The registry answers "which plugin provides this name". A
    /// caller that already answered that — the session, which picked
    /// the provider the operator named — must not answer it again on
    /// every turn, and must not keep the registry borrowed for as
    /// long as the provider lives.
    pub fn for_plugin(
        supervisor: &'a mut Supervisor,
        plugin: PluginId,
        config: PollConfig,
    ) -> Self {
        SubprocessProvider {
            supervisor,
            plugin,
            config,
            cancelled: false,
            finished: false,
            outcome: TurnOutcome::Pending,
            turn_ended: false,
            usage: UsageCounters::default(),
            last_finish: None,
            error: None,
        }
    }

    /// One `provider/poll` round trip, without the driver's own idle
    /// budget.
    ///
    /// `Ok(None)` means the plugin had nothing to say: the turn is
    /// still live, and how long to wait for the next event is the
    /// caller's decision. The [`Provider`] implementation below keeps
    /// the budget for the loop, which has nobody else to ask; a
    /// caller that drives the turn itself — the session, which has to
    /// repaint and read the keyboard between events — asks here
    /// instead, and holds its own patience.
    ///
    /// A usage frame is a fact about the turn, not an event in it: it
    /// is accumulated in [`Self::usage`] and reported at the end.
    pub fn poll_event(&mut self, now_ms: u64) -> Result<Option<ProviderEvent>, DriverError> {
        // Drained states never touch the plugin again: our own
        // cancel, a seen `run_end`, or a latched failure. `poll`
        // applies the same rule, and a caller that drives the turn
        // itself must not be able to keep talking to a plugin that
        // was told to cancel or whose run is over.
        if self.cancelled || self.finished {
            if let Some(error) = &self.error {
                return Ok(Some(ProviderEvent::TurnFailed(error.to_string())));
            }
            return Ok(Some(ProviderEvent::TurnEnd));
        }
        // A delivered finish with an open stream: this poll starts
        // the next turn, so the outcome resets. Without the reset the
        // previous turn's `Complete` masks the next turn's failure —
        // the thing the per-turn outcome exists to prevent.
        if self.turn_ended {
            self.turn_ended = false;
            self.outcome = TurnOutcome::Pending;
        }
        match self.poll_once(now_ms)? {
            PollStep::Yield(event) => Ok(Some(event)),
            PollStep::Progress | PollStep::Idle => Ok(None),
        }
    }

    /// Accumulated usage counters.
    pub fn usage(&self) -> UsageCounters {
        self.usage
    }

    /// Last terminal reason seen, if any.
    pub fn last_finish(&self) -> Option<FinishReason> {
        self.last_finish
    }

    /// Takes the latched failure, if any.
    pub fn take_error(&mut self) -> Option<DriverError> {
        self.error.take()
    }

    /// Hands the plugin the request it is to answer.
    ///
    /// The plugin writes the request in its own shape and puts it on
    /// its own wire: the host says what the model is asked, not how the
    /// bytes are laid out. That is what makes a contributed provider
    /// possible — a provider whose endpoint wants its own request
    /// shape would otherwise need a change to `crates/provider`.
    ///
    /// The request is refused, not swallowed: a plugin that cannot
    /// take it says so, and the caller learns that before the turn
    /// starts rather than after it produced nothing.
    pub fn send_request(&mut self, request: &wire::Request) -> Result<(), DriverError> {
        let body = wire::encode_request(request);
        let bytes = match self.supervisor.call(
            &self.plugin,
            "provider/request",
            &body,
            self.config.poll_deadline,
        ) {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(failure)) => {
                return Err(DriverError::Plugin {
                    code: failure.code,
                    message: head(&failure.message),
                });
            }
            Err(error) => {
                return Err(DriverError::Transport(head(&format!(
                    "{} ({})",
                    error,
                    error.variant()
                ))));
            }
        };
        match wire::parse_request_ack(&bytes) {
            Ok(true) => Ok(()),
            Ok(false) => Err(DriverError::Plugin {
                code: REQUEST_REFUSED_CODE,
                message: "the provider refused the request".to_string(),
            }),
            Err(error) => Err(DriverError::Transport(head(&error))),
        }
    }

    /// Current turn outcome. Per-turn: when a finished turn's
    /// stream stays open, the next turn's first poll resets this
    /// to `Pending`, so a later turn's failure is never masked by
    /// an earlier turn's `Complete`. (A latched error always ends
    /// the stream via `fail()`, so no error survives a boundary.)
    pub fn turn_outcome(&self) -> TurnOutcome {
        self.outcome
    }

    /// Owning plugin id (for supervisor health checks in tests).
    pub fn plugin(&self) -> &PluginId {
        &self.plugin
    }

    fn fail(&mut self, error: DriverError) -> ProviderEvent {
        if self.error.is_none() {
            self.error = Some(error.clone());
        }
        // Only the driver's own cancel() sets Cancelled; every
        // other terminal path without a finish is Unknown.
        if self.outcome == TurnOutcome::Pending {
            self.outcome = TurnOutcome::Unknown;
        }
        self.finished = true;
        // The loop-facing contract has no error channel, so the
        // failure rides `ProviderEvent::TurnFailed` and journals
        // the turn (and run) `Failed` — never a fake `TurnEnd`
        // that would be journaled `Completed`, turn after empty
        // turn, until `max_turns`.
        ProviderEvent::TurnFailed(error.to_string())
    }

    fn poll_once(&mut self, now_ms: u64) -> Result<PollStep, DriverError> {
        let params = format!("{{\"now_ms\":{now_ms}}}");
        let bytes = match self.supervisor.call(
            &self.plugin,
            "provider/poll",
            params.as_bytes(),
            self.config.poll_deadline,
        ) {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(failure)) => {
                return Err(DriverError::Plugin {
                    code: failure.code,
                    message: head(&failure.message),
                });
            }
            Err(error) => {
                return Err(DriverError::Transport(head(&format!(
                    "{} ({})",
                    error,
                    error.variant()
                ))));
            }
        };
        let event =
            wire::parse_event(&bytes).map_err(|error| DriverError::Transport(head(&error)))?;
        match event {
            WireEvent::Text(bytes) if bytes.is_empty() => Ok(PollStep::Idle),
            WireEvent::Text(bytes) => Ok(PollStep::Yield(ProviderEvent::TextChunk(bytes))),
            WireEvent::ToolCall { id, name, args } => {
                Ok(PollStep::Yield(ProviderEvent::ToolCall { id, name, args }))
            }
            WireEvent::Finish(reason) => {
                self.last_finish = Some(reason);
                if self.outcome == TurnOutcome::Pending {
                    self.outcome = TurnOutcome::Complete;
                }
                // The turn ended but the stream stays open: arm
                // the per-turn reset for the next poll.
                self.turn_ended = true;
                Ok(PollStep::Yield(ProviderEvent::TurnEnd))
            }
            WireEvent::Usage {
                prompt,
                completion,
                total,
                cache_read,
                cache_write,
            } => {
                self.usage.prompt = self.usage.prompt.saturating_add(prompt);
                self.usage.completion = self.usage.completion.saturating_add(completion);
                self.usage.total = self.usage.total.saturating_add(total);
                self.usage.cache_read = self.usage.cache_read.saturating_add(cache_read);
                self.usage.cache_write = self.usage.cache_write.saturating_add(cache_write);
                // Productive: resets the idle budget.
                Ok(PollStep::Progress)
            }
            WireEvent::Idle => Ok(PollStep::Idle),
            WireEvent::RunEnd => {
                self.finished = true;
                if self.outcome == TurnOutcome::Pending {
                    self.outcome = TurnOutcome::Complete;
                }
                Ok(PollStep::Yield(ProviderEvent::RunEnd))
            }
        }
    }
}

/// One `provider/poll` round-trip, classified for the idle
/// budget: `Yield` delivers to the loop, `Progress` is a
/// productive frame that resets the budget, `Idle` burns one
/// unit of it.
enum PollStep {
    Yield(ProviderEvent),
    Progress,
    Idle,
}

impl Provider for SubprocessProvider<'_> {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        // Drained states never touch the plugin again: our own
        // cancel, a seen `run_end`, or a latched failure. After a
        // failure the answer stays the failure (never a fake
        // `TurnEnd` journals as `Completed`); a cleanly drained
        // stream still ends its turns the old way.
        if self.cancelled || self.finished {
            if let Some(error) = &self.error {
                return ProviderEvent::TurnFailed(error.to_string());
            }
            return ProviderEvent::TurnEnd;
        }
        // A delivered finish with an open stream: this poll
        // starts the next turn, so the outcome resets.
        if self.turn_ended {
            self.turn_ended = false;
            self.outcome = TurnOutcome::Pending;
        }
        let mut idles = 0u32;
        // Wall-clock companion to the count budget: every
        // iteration can block for a full `poll_deadline`, so the
        // count alone cannot bound how long one `poll()` holds
        // the turn. The caller's `now_ms` is fixed for the whole
        // inner loop, so only a real clock observes it.
        let mut started = Instant::now();
        loop {
            match self.poll_once(_now_ms) {
                Ok(PollStep::Yield(event)) => return event,
                Ok(PollStep::Progress) => {
                    idles = 0;
                    started = Instant::now();
                }
                Ok(PollStep::Idle) => {
                    idles += 1;
                    if idles > self.config.max_idle_polls
                        || started.elapsed() >= self.config.max_idle_wall
                    {
                        return self.fail(DriverError::Stalled);
                    }
                }
                Err(error) => return self.fail(error),
            }
        }
    }

    fn cancel(&mut self) {
        if self.cancelled {
            return;
        }
        self.cancelled = true;
        if self.outcome == TurnOutcome::Pending {
            self.outcome = TurnOutcome::Cancelled;
        }
        // Best-effort notify first (shares the stdin pipe with the
        // call below, so FIFO order proves receipt ordering), then
        // the deterministic cancel call. Both may fail; the latch
        // already records the outcome.
        if let Some(control) = self.supervisor.control_for(&self.plugin) {
            let _ = control.try_notify("eve/cancel", b"{}");
        }
        let _ = self.supervisor.call(
            &self.plugin,
            "provider/cancel",
            b"{}",
            self.config.cancel_deadline,
        );
    }
}

impl fmt::Debug for SubprocessProvider<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubprocessProvider")
            .field("plugin", &self.plugin)
            .field("config", &self.config)
            .field("cancelled", &self.cancelled)
            .field("finished", &self.finished)
            .field("outcome", &self.outcome)
            .field("turn_ended", &self.turn_ended)
            .field("usage", &self.usage)
            .field("last_finish", &self.last_finish)
            .field("error", &self.error)
            .finish()
    }
}
