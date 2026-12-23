//! Offline deterministic fixtures. Depend on this crate only from tests.
//! No provider integration, wall-clock scheduling, or persistence guarantee.

pub mod binaries;
pub mod clock;
pub mod model;
pub mod persistence;
pub mod process;
pub mod scratch;
