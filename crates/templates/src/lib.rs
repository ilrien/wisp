//! EVE-47 starter-template verification.
//!
//! The templates themselves live in `templates/` at the workspace root
//! (plain directories authors copy; no publication). This crate owns the
//! automated gate: each test copies one template to a clean temporary
//! directory, builds it offline where a build exists (Rust), and runs
//! the same applicable conformance suite (protocol, lifecycle, one tool
//! case, one provider walk) the author scripts invoke by hand.
