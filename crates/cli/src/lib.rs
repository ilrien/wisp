//! Reusable Wisp CLI contracts.
//!
//! The binary owns terminal/process concerns; this library exposes the
//! typed command vocabulary so the argv and in-session surfaces resolve
//! the same names and report the same stable errors.

pub mod command_contrib;
pub mod command_registry;
pub mod themes;
