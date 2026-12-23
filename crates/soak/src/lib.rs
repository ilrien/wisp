//! EVE-50 long-session soak harness (bounded short-run instance).
//!
//! Two scenarios from the M6 plan: a single-plugin baseline and a
//! multi-plugin run with a slow observer. Numeric thresholds live in
//! [`thresholds::Thresholds::DECLARED`] and are printed at the top of
//! every report **before** any measurement, so the gate cannot be
//! tuned post hoc: a run that breaches a threshold fails, and the fix
//! must change the system, never the threshold.
//!
//! Each scenario drives sustained tool calls against supervised
//! `fixture-good` plugins, appends unique noncompactable [`Custom`]
//! state, forces a snapshot oversize failure, then saturates the
//! quota: acknowledged entries must survive byte-exact and ordered,
//! rejected calls must never dispatch, and allocated bytes plus
//! reservations must never exceed Q.
//!
//! [`Custom`]: corelib::envelope::EventKind::Custom

pub mod report;
pub mod scenario;
pub mod thresholds;
