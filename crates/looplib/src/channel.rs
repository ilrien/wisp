//! Channel seam (fork carve-out, 2026-12-22): first-party
//! in-process channel modules compiled into the host implement this.
//! Contract-first: every new behavior ships with conformance coverage.
//! The push-intake decision recommends the poll/journal-cursor
//! slice first; the trait stays host-loop-agnostic so either seam fits.
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use pluginapi::registry::Disposable;

/// A messaging channel: owns its loop (reconnect, owner gate, delivery,
/// mirroring) inside the host process. `stop` is the host's shutdown
/// flag; start returns Err with the reason when it cannot run.
pub trait Channel: core::fmt::Debug + Disposable {
    fn start(&mut self, stop: Arc<AtomicBool>) -> Result<(), String>;
    fn describe(&self) -> String;
}
