//! EVE-49 observability and resource measurement harnesses.
//!
//! Two attributable snapshots, both std-only:
//!
//! * [`process`] — the full owned process tree rooted at a pid,
//!   with per-process threads, file descriptors, RSS, and CPU time.
//! * [`session`] — allocated session files by category, scratch
//!   files, and outstanding reservations from the quota ledger.
//!
//! [`report`] renders either snapshot with paths redacted to
//! `<session>` / basenames. Every metric is `Option`: a missing
//! platform source is reported in [`process::TreeSnapshot::missing`]
//! (or [`session::StorageSnapshot::missing`]) by name — never
//! fabricated as zero.

pub mod otel;
pub mod process;
pub mod report;
pub mod session;
