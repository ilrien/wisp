//! The headless stop flag: Ctrl-C ends a headless command cleanly.
//!
//! A SIGINT handler that kills the process outright is the wrong shape
//! for a command that has work to finish: a fan-out with a cancel
//! ladder, a follower with a read in flight. The handler here raises a
//! local flag and the command's own loop notices it, so the command
//! ends the way it was meant to end rather than by dying mid-step.
//!
//! Fleet and fan-out runs use it to settle workers. Headless followers
//! use it to stop polling.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How long a sleeping command sleeps between checks of the stop
/// flag. The poll interval may be long; the interrupt must not wait
/// for it.
const STOP_SLICE_MS: u64 = 25;

/// The local stop flag a SIGINT handler raises.
#[derive(Debug, Clone, Default)]
pub(crate) struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    /// A new unset flag.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Raise the flag (idempotent).
    pub(crate) fn raise(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// True once raised.
    pub(crate) fn stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// The same latch for worker loops that need to observe the signal.
    pub(crate) fn shared(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

/// Installs the SIGINT handler that raises `stop`.
///
/// The handler raises the flag instead of killing the process, so the
/// command ends at its next check and exits with the status its own
/// contract names.
pub(crate) fn install_sigint(stop: &StopFlag) {
    if let Err(error) = signal_hook::flag::register(signal_hook::consts::SIGINT, stop.shared()) {
        eprintln!(
            "wisp: cannot install SIGINT handler: {error}; Ctrl-C will exit the process instead of ending the command cleanly"
        );
    }
}

/// Sleeps between polls, in slices, so an interrupt is noticed
/// promptly even when the poll interval is long.
pub(crate) fn nap(stop: &StopFlag, interval: Duration) {
    let slice = Duration::from_millis(STOP_SLICE_MS).min(interval);
    let mut left = interval;
    while !left.is_zero() && !stop.stopped() {
        std::thread::sleep(slice.min(left));
        left = left.saturating_sub(slice);
    }
}
