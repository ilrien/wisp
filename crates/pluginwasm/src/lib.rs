//! WASM component host (EVE-41): a second plugin host behind the
//! same public semantics as subprocess plugins.
//!
//! Authority model (see `docs/design/wasm-substrate-v0.md`):
//!
//! * **Grants first.** [`WasmHost`] carries an explicit method
//!   allowlist; anything unlisted is refused before the guest runs.
//! * **Engine budgets, not guest promises.** Every call gets fresh
//!   fuel and an epoch deadline; exhaustion and cancellation trap
//!   out of the guest into typed errors.
//! * **Byte limits both ways.** Params and results are capped;
//!   oversize never enters or leaves the sandbox.
//! * **Memory cap.** The store limiter denies linear-memory growth
//!   past the byte cap; the denial traps into a typed error.
//! * **Bounded imports.** The single host import (`host-log`) stores
//!   at most the log byte cap; oversize lines are truncated before
//!   formatting, so no unbounded host allocation exists. Transient
//!   canonical-ABI lift copies are bounded by the memory cap above.
//! * **Store ownership.** Each [`WasmGuest`] owns a fresh `Store`;
//!   dropping the guest reclaims it. No cross-guest handles exist.
//!
//! There are no blocking waits in the host: calls are bounded by
//! fuel plus an epoch deadline, cancellation is a lock-free epoch
//! bump, and every failure surfaces as a typed [`WasmError`].
//!
//! The engine runs Cranelift (single-Linux-host alpha stance) with
//! the component model enabled. Components are validated once at
//! [`WasmHost::new`]; invalid bytes never reach a store. Only the
//! imports the host defines (`host-log`) can link: components
//! importing anything else fail at [`WasmHost::spawn`].

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use looplib::{ExecutorCtx, ToolError, ToolExecutor};
use wasmtime::component::{bindgen, Component, HasSelf, Linker};
use wasmtime::{Config, Engine, ResourceLimiter, Store, Trap};

bindgen!({
    path: "wit/plugin.wit",
    world: "guest",
});

/// Per-call engine budgets and byte limits.
#[derive(Debug, Clone, Copy)]
pub struct WasmLimits {
    /// Fresh fuel per invocation; zero-fuel calls trap immediately.
    pub fuel_per_call: u64,
    /// Epoch ticks beyond the current epoch at call entry before the
    /// deadline trap fires. The only thing that advances the engine
    /// epoch is [`Canceller::cancel`] / [`WasmHost::cancel_all`],
    /// each bumping by exactly one, so this value is "how many
    /// cancels it takes to reach the deadline from a fresh entry".
    /// The default of `1` therefore makes a *single* cancel trap an
    /// in-flight guest at the next epoch-checkable point (a wasm
    /// function-call boundary or a loop back-edge). Larger values
    /// raise the cancel latency to a budget the bump can never
    /// reach in practice, which makes cancellation effectively a
    /// no-op and forces the executor to wait out `fuel_per_call`
    /// instead — the previous shipped default of `1 << 20` had
    /// exactly that defect, so a guest that entered an infinite
    /// loop burned the full fuel budget for every cancel attempt.
    pub epoch_ticks: u64,
    /// Fuel available to component start code during instantiation.
    /// This is a separate lifecycle budget because instantiation runs
    /// before a guest handle exists and therefore before cancellation
    /// can be attached.
    pub fuel_per_instantiation: u64,
    /// Epoch ticks available to component start code during
    /// instantiation. Same shape as [`Self::epoch_ticks`]: the
    /// default of `1` lets a single `cancel_all()` interrupt a
    /// long instantiation. Fuel is the unconditional bound; this
    /// is a cooperative cancellation bound only.
    pub epoch_ticks_per_instantiation: u64,
    /// Max inbound param bytes; larger calls are refused pre-entry.
    pub max_param_bytes: usize,
    /// Max outbound result bytes; larger results are refused.
    pub max_result_bytes: usize,
    /// Total bounded host-log sink bytes per guest.
    pub max_log_bytes: usize,
    /// Linear-memory growth cap bytes; growth past it traps.
    pub max_memory_bytes: usize,
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self {
            fuel_per_call: 1 << 24,
            // See [`Self::epoch_ticks`]. A single cancel bumps the
            // engine epoch by one, so a budget larger than one is
            // unreachable in practice and turns cancellation into a
            // fuel-budget wait. `1` makes one cancel = one trap.
            epoch_ticks: 1,
            fuel_per_instantiation: 1 << 24,
            epoch_ticks_per_instantiation: 1,
            max_param_bytes: 1 << 16,
            max_result_bytes: 1 << 16,
            max_log_bytes: 1 << 14,
            max_memory_bytes: 64 << 20,
        }
    }
}

/// Why a WASM call did not produce output. Every variant is a
/// bounded, typed refusal — never a hang, never a silent downgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WasmError {
    /// Component bytes failed validation at load.
    BadComponent(String),
    /// Method is not in the host's grant allowlist; the guest never ran.
    DeniedCapability { method: String },
    /// Params exceed the inbound byte limit; the guest never ran.
    ParamTooLarge { len: usize, max: usize },
    /// Result exceeds the outbound byte limit.
    OutputTooLarge { len: usize, max: usize },
    /// The guest ran and refused: its own error string.
    GuestError(String),
    /// Fuel hit zero inside the guest.
    FuelExhausted,
    /// Linear-memory (or table) growth past the cap was denied.
    /// Units are bytes (table elements are estimated at 8 bytes).
    OutOfMemory { requested: usize, cap: usize },
    /// `cancel` fired during the call (epoch deadline trap).
    Cancelled,
    /// Any other guest trap, with the engine message.
    Trap(String),
}

impl std::fmt::Display for WasmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadComponent(detail) => write!(f, "bad component: {detail}"),
            Self::DeniedCapability { method } => {
                write!(f, "method {method:?} is not granted")
            }
            Self::ParamTooLarge { len, max } => {
                write!(f, "params {len} bytes exceed limit {max}")
            }
            Self::OutputTooLarge { len, max } => {
                write!(f, "result {len} bytes exceed limit {max}")
            }
            Self::GuestError(detail) => write!(f, "guest refused: {detail}"),
            Self::FuelExhausted => write!(f, "fuel exhausted"),
            Self::OutOfMemory { requested, cap } => {
                write!(
                    f,
                    "guest memory growth to {requested} bytes denied (cap {cap})"
                )
            }
            Self::Cancelled => write!(f, "call cancelled"),
            Self::Trap(detail) => write!(f, "guest trapped: {detail}"),
        }
    }
}

impl std::error::Error for WasmError {}

/// Per-guest host state: the bounded log sink plus the memory cap
/// and the pending growth-denial record the limiter leaves behind.
#[derive(Debug)]
struct GuestState {
    log: Vec<String>,
    log_bytes: usize,
    log_cap: usize,
    memory_cap: usize,
    table_cap: usize,
    oom: Option<(usize, usize)>,
}

/// Max table elements any guest may grow to (host estimates 8 bytes
/// each when reporting a denial).
const MAX_TABLE_ELEMENTS: usize = 1024;

impl ResourceLimiter for GuestState {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory_cap {
            self.oom = Some((desired, self.memory_cap));
            return Err(wasmtime::Error::msg("guest memory growth denied"));
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.table_cap {
            self.oom = Some((desired * 8, self.table_cap * 8));
            return Err(wasmtime::Error::msg("guest table growth denied"));
        }
        Ok(true)
    }
}

impl eve::plugin::host_log::Host for GuestState {
    fn log(&mut self, level: u32, text: String) {
        // Truncate BEFORE formatting: the stored sink never exceeds
        // the cap and no oversize host allocation is built first.
        let prefix = format!("{level}: ");
        let budget = self
            .log_cap
            .saturating_sub(self.log_bytes)
            .saturating_sub(prefix.len());
        if budget == 0 {
            return;
        }
        let mut entry = prefix;
        let end = text.floor_char_boundary(budget.min(text.len()));
        entry.push_str(&text[..end]);
        self.log_bytes += entry.len();
        self.log.push(entry);
    }
}

/// Sizes an epoch deadline delta so `current + delta` cannot
/// overflow: caps absurd requests at half the remaining range.
/// Racing cancellers can advance the epoch by millions of ticks at
/// most against half a u64 of headroom — overflow is impossible.
fn safe_deadline(mirror_epoch: u64, requested: u64) -> u64 {
    requested.min((u64::MAX - mirror_epoch) / 2).max(1)
}

/// Validated component plus explicit grants and limits. Cheap to
/// share; spawning a guest takes a fresh store.
///
/// No `Debug`: `Engine`/`Component` internals are not printable;
/// use [`WasmHost::grants`] and [`WasmHost::limits`] to inspect.
pub struct WasmHost {
    engine: Engine,
    component: Component,
    limits: WasmLimits,
    grants: HashSet<String>,
    /// Mirrors the engine epoch: every increment in this host goes
    /// through [`Canceller::cancel`] or [`WasmHost::cancel_all`],
    /// both of which bump this alongside the engine. Lets `spawn`
    /// and `call` size epoch deadlines without overflowing.
    epoch: Arc<AtomicU64>,
    /// Single-flight gate: at most one guest is past its
    /// epoch-deadline arming (inside `call`, or inside `spawn`
    /// instantiation) at a time. Paired with the per-guest
    /// in-flight flag, this is what makes [`Canceller`] a
    /// per-guest handle on a host-wide engine epoch: a bump can
    /// only trap the owner's call, never a sibling guest's.
    /// `cancel`/`cancel_all` never take this lock — a supervisor
    /// cancelling a hung guest must not block behind it.
    call_gate: Mutex<()>,
}

impl std::fmt::Debug for WasmHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmHost")
            .field("limits", &self.limits)
            .field("grants", &self.grants)
            .finish_non_exhaustive()
    }
}

impl WasmHost {
    /// Validates `component_bytes` once and records grants/limits.
    /// Invalid bytes fail here — never inside a call.
    pub fn new(
        component_bytes: &[u8],
        limits: WasmLimits,
        grants: HashSet<String>,
    ) -> Result<Self, WasmError> {
        let mut config = Config::new();
        config.consume_fuel(true).epoch_interruption(true);
        let engine = Engine::new(&config).map_err(|e| WasmError::BadComponent(e.to_string()))?;
        let component = Component::new(&engine, component_bytes)
            .map_err(|e| WasmError::BadComponent(e.to_string()))?;
        Ok(Self {
            engine,
            component,
            limits,
            grants,
            epoch: Arc::new(AtomicU64::new(0)),
            call_gate: Mutex::new(()),
        })
    }

    /// Grants for this host (the allowlist `call` enforces).
    pub fn grants(&self) -> &HashSet<String> {
        &self.grants
    }

    /// Limits for this host.
    pub fn limits(&self) -> WasmLimits {
        self.limits
    }

    /// Fires cancellation across all live guests: bumps the engine
    /// epoch so in-flight calls trap with [`Trap::Interrupt`], which
    /// [`WasmGuest::call`] classifies as [`WasmError::Cancelled`].
    /// Teardown broadcast; [`Canceller`] is the per-guest handle.
    pub fn cancel_all(&self) {
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.engine.increment_epoch();
    }

    /// Instantiates the component in a fresh owned store. Each guest
    /// is independent: fuel, epoch deadline, memory cap, and log sink
    /// start over. Components importing anything but `host-log` fail
    /// here: the linker only defines what the host provides.
    pub fn spawn(&self) -> Result<WasmGuest<'_>, WasmError> {
        let mut linker = Linker::new(&self.engine);
        Guest::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
            .map_err(|e| WasmError::BadComponent(e.to_string()))?;
        let mut store = Store::new(
            &self.engine,
            GuestState {
                log: Vec::new(),
                log_bytes: 0,
                log_cap: self.limits.max_log_bytes,
                memory_cap: self.limits.max_memory_bytes,
                table_cap: MAX_TABLE_ELEMENTS,
                oom: None,
            },
        );
        store.limiter(|state| state);
        // Instantiation executes component start code before a guest
        // handle exists. Give it a finite, explicit lifecycle budget;
        // otherwise a start-section loop can consume CPU forever.
        store
            .set_fuel(self.limits.fuel_per_instantiation)
            .map_err(|e| WasmError::BadComponent(e.to_string()))?;
        let epoch = self.epoch.load(Ordering::SeqCst);
        store.set_epoch_deadline(safe_deadline(
            epoch,
            self.limits.epoch_ticks_per_instantiation,
        ));
        // Instantiate under the single-flight gate: start code arms
        // an epoch deadline too, so an unrelated guest's cancel
        // must not be able to trap it into a spurious refusal.
        // `cancel_all` deliberately stays outside this gate —
        // teardown broadcast still interrupts a long instantiation.
        let _gate = self
            .call_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let guest = Guest::instantiate(&mut store, &self.component, &linker)
            .map_err(|error| self.classify_spawn_error(&mut store, error))?;
        Ok(WasmGuest {
            host: self,
            store,
            guest,
            inflight: Arc::new(AtomicBool::new(false)),
        })
    }

    fn classify_spawn_error(
        &self,
        store: &mut Store<GuestState>,
        error: wasmtime::Error,
    ) -> WasmError {
        if error.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel)
            || store.get_fuel().is_ok_and(|left| left == 0)
        {
            return WasmError::FuelExhausted;
        }
        if error.downcast_ref::<Trap>() == Some(&Trap::Interrupt) {
            return WasmError::Cancelled;
        }
        if let Some((requested, cap)) = store.data().oom {
            return WasmError::OutOfMemory { requested, cap };
        }
        WasmError::BadComponent(error.to_string())
    }
}

/// One live instantiation: an owned store plus typed accessors.
/// Dropping the guest reclaims the store; nothing leaks across guests.
///
/// No `Debug`: generated bindings are not printable.
pub struct WasmGuest<'host> {
    host: &'host WasmHost,
    store: Store<GuestState>,
    guest: Guest,
    /// Armed while this guest holds the host's single-flight gate
    /// inside `call`: the flag [`Canceller::cancel`] reads before
    /// bumping the engine epoch.
    inflight: Arc<AtomicBool>,
}

impl std::fmt::Debug for WasmGuest<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WasmGuest")
            .field("host", &self.host)
            .field("log", &self.log())
            .finish_non_exhaustive()
    }
}

/// Cloneable cancellation handle for one guest: `Send + Sync`, so a
/// supervisor thread can fire it while the guest runs elsewhere.
/// Each `cancel` bumps the engine epoch — but only while its owner
/// holds the host's single-flight gate (i.e. has a call past its
/// epoch-deadline arming). A cancel for a guest with no in-flight
/// call does not touch the engine epoch at all, so firing one
/// guest's handle can never trap a sibling guest's call: the
/// host-wide epoch stays a per-guest cancellation mechanism.
/// An in-flight call traps with [`Trap::Interrupt`], which
/// classifies as [`WasmError::Cancelled`]. No call can mistake a
/// guest bug for a cancel: the epoch only advances through this
/// handle (or [`WasmHost::cancel_all`]), never through guest code.
#[derive(Debug, Clone)]
pub struct Canceller {
    engine: Engine,
    epoch: Arc<AtomicU64>,
    inflight: Arc<AtomicBool>,
}

/// Clears the owner's in-flight flag when the armed region exits,
/// including by unwind: a stale flag would let a later cancel bump
/// the epoch with no call armed.
struct InflightGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

impl Canceller {
    /// Fires cancellation for the guest's in-flight call, if any.
    /// With no in-flight call it is a pure no-op — unlike the
    /// pre-scoping shape, it does not even advance the epoch — so
    /// a later call starts a fresh generation and sibling guests
    /// are never disturbed. Lock-free: one atomic load, so a
    /// supervisor never blocks behind the guest it cancels.
    pub fn cancel(&self) {
        let _ = self.try_cancel();
    }

    /// Fires cancellation only if the guest currently has an
    /// in-flight call, returning whether the epoch was advanced.
    /// A `true` result confirms the request was sent; the guest
    /// observes it at its next epoch-checkable point.
    pub fn try_cancel(&self) -> bool {
        if self.inflight.load(Ordering::SeqCst) {
            self.epoch.fetch_add(1, Ordering::SeqCst);
            self.engine.increment_epoch();
            true
        } else {
            false
        }
    }
}

impl WasmGuest<'_> {
    /// Cancellation handle sharing this guest's engine.
    pub fn canceller(&self) -> Canceller {
        Canceller {
            engine: self.host.engine.clone(),
            epoch: Arc::clone(&self.host.epoch),
            inflight: Arc::clone(&self.inflight),
        }
    }

    /// Cancels the in-flight call, if any (see [`Canceller`]).
    pub fn cancel(&self) {
        self.canceller().cancel();
    }

    /// Calls a granted method with fresh fuel and a fresh epoch
    /// deadline. Unlisted methods and oversize params are refused
    /// before the guest runs.
    pub fn call(&mut self, method: &str, params: &[u8]) -> Result<Vec<u8>, WasmError> {
        if !self.host.grants.contains(method) {
            return Err(WasmError::DeniedCapability {
                method: method.to_string(),
            });
        }
        if params.len() > self.host.limits.max_param_bytes {
            return Err(WasmError::ParamTooLarge {
                len: params.len(),
                max: self.host.limits.max_param_bytes,
            });
        }
        // The limiter denials recorded into `GuestState::oom` by
        // `memory_growing` / `table_growing` are a *this-call* signal.
        // A guest that bumped the cap on call 1 must not have that
        // stale `(requested, cap)` poison the classification of
        // call 2 when call 2 traps for an unrelated reason — a real
        // `Trap::Unreachable` from a guest bug, a fuel-backup trap
        // after a successful allocation, anything that reaches the
        // oom check without being OutOfFuel or Interrupt. Resetting
        // here makes the field mean "denial during this call",
        // matching the module doc's claim that "exhaustion and
        // cancellation trap out of the guest into typed errors"
        // rather than hiding every later failure behind the first
        // call's memory message.
        self.store.data_mut().oom = None;
        self.store
            .set_fuel(self.host.limits.fuel_per_call)
            .map_err(|e| WasmError::Trap(e.to_string()))?;
        let epoch = self.host.epoch.load(Ordering::SeqCst);
        // Armed region: hold the single-flight gate from deadline
        // arming through invoke return, with the owner flag set, so
        // this guest's `Canceller` is the only handle whose bump can
        // trap this call — a sibling guest's cancel stays a no-op.
        // The flag clears before the gate releases, so a racing
        // cancel sees no in-flight call instead of bumping an
        // already-returned epoch.
        let _gate = self
            .host
            .call_gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.store
            .set_epoch_deadline(safe_deadline(epoch, self.host.limits.epoch_ticks));
        self.inflight.store(true, Ordering::SeqCst);
        let _armed = InflightGuard {
            flag: Arc::clone(&self.inflight),
        };
        let outcome =
            self.guest
                .eve_plugin_invocation()
                .call_invoke(&mut self.store, method, params);
        drop(_armed);
        drop(_gate);
        match outcome {
            Ok(Ok(bytes)) => {
                if bytes.len() > self.host.limits.max_result_bytes {
                    return Err(WasmError::OutputTooLarge {
                        len: bytes.len(),
                        max: self.host.limits.max_result_bytes,
                    });
                }
                Ok(bytes)
            }
            Ok(Err(detail)) => Err(WasmError::GuestError(detail)),
            Err(error) => {
                if error.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel) {
                    return Err(WasmError::FuelExhausted);
                }
                // Epoch only advances through cancellation, so an
                // interrupt trap is always a cancel — including
                // `cancel_all` broadcasts. Guest bugs trap distinctly.
                if error.downcast_ref::<Trap>() == Some(&Trap::Interrupt) {
                    return Err(WasmError::Cancelled);
                }
                // Limiter denials record the request in guest state
                // whether they surface as traps or plain errors.
                if let Some((requested, cap)) = self.store.data().oom {
                    return Err(WasmError::OutOfMemory { requested, cap });
                }
                // Fuel accounting backup: a failed call that consumed
                // the whole budget is exhaustion even if the trap
                // surfaced wrapped.
                if self.store.get_fuel().is_ok_and(|left| left == 0) {
                    return Err(WasmError::FuelExhausted);
                }
                Err(WasmError::Trap(error.to_string()))
            }
        }
    }

    /// Bounded host-log lines captured so far.
    pub fn log(&self) -> &[String] {
        &self.store.data().log
    }
}

/// Catalog name for a WASM tool: `wasm/<plugin>/<method>`, mirroring
/// the `mcp/<server>/<tool>` mapping (EVE-66) so two plugins
/// exporting the same method never collide in one catalog. Dispatch
/// strips to the bare trailing method; grants stay bare method names.
pub fn mapped_name(plugin: &str, method: &str) -> String {
    format!("wasm/{plugin}/{method}")
}

impl ToolExecutor for WasmGuest<'_> {
    /// The guest behind loop dispatch: the catalog name strips to its
    /// bare method, the method allowlist is the grant check, denied
    /// methods are unavailable, guest reports are failures with their
    /// bytes preserved.
    fn execute(
        &mut self,
        ctx: &ExecutorCtx,
        name: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        if ctx.cancelled() {
            return Err(ToolError::Unavailable("loop cancelled"));
        }
        // Guest method names never contain `/` (WIT identifiers), so
        // the trailing segment is the method and bare names pass
        // through unchanged.
        let method = name.rsplit('/').next().unwrap_or(name);
        match self.call(method, args) {
            Ok(bytes) => Ok(bytes),
            Err(WasmError::DeniedCapability { .. }) => {
                Err(ToolError::Unavailable("wasm method not granted"))
            }
            Err(other) => Err(ToolError::Failed(other.to_string().into_bytes())),
        }
    }
}
