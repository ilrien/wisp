//! Wisp core: the trusted kernel (event spine, journal, agent loop contracts).
//!
//! Boundary invariant (see docs/design/wisp-architecture.md): no
//! provider-specific or frontend/UI types may appear here.
//!
//! Domain contracts (EVE-04) live in focused modules:
//!
//! * [`ids`]: opaque typed identifiers with validated syntax.
//! * [`versioning`]: sequence numbers and schema-version compatibility.
//! * [`errors`]: stable error categories, outcomes and bounded error records.
//! * [`envelope`]: the canonical versioned event envelope codec.
//! * [`segments`]: lossless segment rollover with incremental bounded replay.
//! * [`quota`]: all-files session budget accounting.
//! * [`context`]: bounded model-context budgeting over replayed facts.
//! * [`session_state`]: durable per-session UI state (approval posture,
//!   model selection) beside the journal.

pub mod context;
pub mod copy_seam;
pub mod envelope;
pub mod errors;
pub mod export;
pub mod ids;
pub mod inbox;
pub mod journal;
pub mod lock;
pub mod quota;
pub mod resync;
pub mod segments;
pub mod session_state;
pub mod snapshots;
pub mod spine;
pub mod versioning;
pub mod writer;

/// Version of the core contract surface, exported for handshake diagnostics.
pub const CORE_CONTRACT_VERSION: &str = "0.1.0";

pub use envelope::{
    b64_encode, decode_envelope, encode_envelope, write_json_string, DecodeError, EventEnvelope,
    EventKind,
};
pub use errors::{
    CoreError, ErrorCategory, Outcome, CODE_STORAGE_QUOTA_EXCEEDED, MAX_ERROR_FIELD_LEN,
};
pub use ids::{BranchId, CallId, IdError, PluginId, SessionId, MAX_ID_LEN};
pub use spine::{
    Control, ControlLimits, Spine, SpineError, SpineEvent, SpineLimits, Subscriber,
    SubscriberLimits,
};
pub use versioning::{SchemaVersion, Sequence, SequenceError, SEQUENCE_RESERVED};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_compares_by_value() {
        assert_eq!(
            SessionId::new("s-1").expect("valid"),
            SessionId::new("s-1").expect("valid")
        );
        assert_ne!(
            SessionId::new("s-1").expect("valid"),
            SessionId::new("s-2").expect("valid")
        );
    }

    #[test]
    fn core_contract_version_is_reported() {
        assert!(!CORE_CONTRACT_VERSION.is_empty());
    }
}
