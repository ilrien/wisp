//! Schedules: cron files that fire messages into a session, durably
//! (`docs/design/schedules-v0.md`).
//!
//! What this crate is:
//!
//! * a *declaration* contract. A schedule is a markdown file under
//!   `.wisp-chat/schedules/` whose frontmatter names it and gives its
//!   cron expression; the body is the message every fire sends.
//! * a *durable* contract. Every fire journals start and exactly one
//!   terminal through a locked segment writer, the same shape the queue
//!   run uses, so a crash mid-fire surfaces as an unresolved fire on
//!   restart — never a silent loss, never a double-run claim.
//! * a *host-driven* contract. The per-fire turn is the host's
//!   [`FireHandler`]; this crate never opens a session, never dials a
//!   provider, and never invents an agent runtime.
//!
//! What it is not: a scheduler you leave unattended. `wisp schedules run`
//! is a foreground process; stop it and nothing fires. See the contract's
//! non-goals for the rest.
//!
//! # The clock
//!
//! The runner never reads the wall clock directly. [`Clock`] is the seam
//! a test drives with [`ManualClock`], and the shipped clock is the
//! system one.

pub mod cron;
pub mod dynamic;
pub mod file;
pub mod journal;
pub mod payload;
pub mod runner;

pub use cron::{Cron, CronError};
pub use dynamic::{
    CreatorAccess, DynamicError, DynamicPatch, DynamicRecord, DynamicSchedule, DynamicState,
    DynamicTiming, JournalScheduleProvider, NewDynamicSchedule, ScheduleProvider, TrustCheck,
    TrustVerdict,
};
pub use file::{DiscoverError, Schedule, ScheduleSet};
pub use journal::{FireError, FireJournal, FireOutcome, FireRecord};
pub use runner::{
    format_minute, parse_minute, Clock, FireDone, FireHandler, ManualClock, Runner, UtcMinute,
};
