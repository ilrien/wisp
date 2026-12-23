//! Compatibility test target for the original verification-contract name.
//!
//! The implementation lives in `live_provider.rs`; this target keeps
//! `cargo test --test live_provider_smoke` working without maintaining a
//! second live request or a second network fixture.

#[path = "live_provider.rs"]
mod live_provider_smoke;
