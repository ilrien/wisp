//! Structured error categories shared by the core, plugins and frontends.
//!
//! Category semantics (normative, see `docs/design/core-contracts.md`):
//!
//! * [`ErrorCategory`] classifies *what kind* of failure occurred so frontends
//!   and policy can react without parsing message strings.
//! * `Outcome` is the representable result space for an admitted call,
//!   including the explicit outcome-unknown state required after crashes or
//!   forced termination.
//! * Every error carries a stable machine `code` and a human-readable detail
//!   string; the category, not the text, is the contract.

/// Coarse, stable failure categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCategory {
    /// Input failed validation before any side effect.
    InvalidInput,
    /// A configured finite capacity (bytes, records, quota Q) was exceeded.
    CapacityExceeded,
    /// The durable store could not confirm the requested persistence level.
    StorageFailure,
    /// A participant did not answer within its declared bound.
    Timeout,
    /// The operation was cancelled before completion.
    Cancelled,
    /// The peer speaks an incompatible protocol or schema version.
    VersionMismatch,
    /// Admission or execution refused by policy (approval, allow/deny).
    PolicyDenied,
    /// Anything not covered by a stable category above; never swallow details.
    Internal,
}

impl ErrorCategory {
    /// Stable machine tag used in serialized records and logs.
    pub const fn tag(self) -> &'static str {
        match self {
            ErrorCategory::InvalidInput => "invalid_input",
            ErrorCategory::CapacityExceeded => "capacity_exceeded",
            ErrorCategory::StorageFailure => "storage_failure",
            ErrorCategory::Timeout => "timeout",
            ErrorCategory::Cancelled => "cancelled",
            ErrorCategory::VersionMismatch => "version_mismatch",
            ErrorCategory::PolicyDenied => "policy_refused",
            ErrorCategory::Internal => "internal",
        }
    }

    /// Parses the canonical tag; unknown tags return `None`.
    pub fn from_tag(tag: &str) -> Option<Self> {
        Some(match tag {
            "invalid_input" => ErrorCategory::InvalidInput,
            "capacity_exceeded" => ErrorCategory::CapacityExceeded,
            "storage_failure" => ErrorCategory::StorageFailure,
            "timeout" => ErrorCategory::Timeout,
            "cancelled" => ErrorCategory::Cancelled,
            "version_mismatch" => ErrorCategory::VersionMismatch,
            "policy_refused" => ErrorCategory::PolicyDenied,
            "internal" => ErrorCategory::Internal,
            _ => return None,
        })
    }
}

/// Terminal outcome of an admitted call or settlement attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Outcome {
    /// The operation reports success; this value alone proves no durability.
    Succeeded,
    /// The operation failed; partial effects are possible. No automatic retry.
    Failed,
    /// The operation confirmed cancellation; partial effects remain possible.
    Cancelled,
    /// The effect may or may not have happened (crash, kill, lost ack);
    /// never automatically retried. Durability is a journal responsibility.
    OutcomeUnknown,
}

impl Outcome {
    /// Stable machine tag for journal records.
    pub const fn tag(self) -> &'static str {
        match self {
            Outcome::Succeeded => "succeeded",
            Outcome::Failed => "failed",
            Outcome::Cancelled => "cancelled",
            Outcome::OutcomeUnknown => "outcome_unknown",
        }
    }

    /// Parses the canonical tag; unknown tags yield `None`.
    pub fn from_tag(tag: &str) -> Option<Self> {
        Some(match tag {
            "succeeded" => Outcome::Succeeded,
            "failed" => Outcome::Failed,
            "cancelled" => Outcome::Cancelled,
            "outcome_unknown" => Outcome::OutcomeUnknown,
            _ => return None,
        })
    }
}

/// A structured error carrying its category and a bounded detail string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreError {
    /// What kind of failure this is.
    category: ErrorCategory,
    /// Stable machine code refining the category (e.g.
    /// `storage_quota_exceeded`); non-empty lowercase ASCII token, <=64 bytes.
    code: String,
    /// Human-readable detail, bounded to keep journal records bounded.
    detail: String,
}

/// Maximum UTF-8 bytes for the human-readable detail.
pub const MAX_ERROR_FIELD_LEN: usize = 1024;

/// The one refined code defined by core itself in v0.
pub const CODE_STORAGE_QUOTA_EXCEEDED: &str = "storage_quota_exceeded";

impl CoreError {
    /// Stable category for machine handling.
    pub fn category(&self) -> ErrorCategory {
        self.category
    }
    /// Stable bounded refinement code.
    pub fn code(&self) -> &str {
        &self.code
    }
    /// Bounded human-readable diagnostic (not a policy input).
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// Validates and constructs an error; invalid input is a caller bug, so
    /// this returns a typed error rather than panicking.
    pub fn new(
        category: ErrorCategory,
        code: impl Into<String>,
        detail: impl Into<String>,
    ) -> Result<Self, ErrorCategory> {
        let code = code.into();
        let detail = detail.into();
        let fields_ok = !code.is_empty()
            && code.len() <= 64
            && code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            && detail.len() <= MAX_ERROR_FIELD_LEN;
        if !fields_ok {
            return Err(ErrorCategory::InvalidInput);
        }
        Ok(Self {
            category,
            code,
            detail,
        })
    }
}

impl core::fmt::Display for CoreError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "[{}/{}] {}", self.category.tag(), self.code, self.detail)
    }
}

impl std::error::Error for CoreError {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both field bounds are inclusive, and validation does not depend
    /// on the category.
    ///
    /// `docs/design/core-contracts.md` specifies `code` as "1-64
    /// lowercase ASCII letters, digits or underscore" and `detail` as
    /// "0-1024 UTF-8 bytes", with "Invalid construction returns
    /// InvalidInput regardless of the attempted category".
    ///
    /// `error_validation_is_private_and_machine_readable` covers empty
    /// code, 65 characters, uppercase and a newline - but only ever
    /// with `StorageFailure`, and never exercises `detail`'s bound at
    /// all. So a cap of `<= 63` would pass it, so would a detail cap of
    /// 512 or none, and so would validation that let some categories
    /// accept what others refuse.
    #[test]
    fn error_field_bounds_are_inclusive_and_category_independent() {
        let categories = [
            ErrorCategory::InvalidInput,
            ErrorCategory::CapacityExceeded,
            ErrorCategory::StorageFailure,
            ErrorCategory::Timeout,
            ErrorCategory::Cancelled,
            ErrorCategory::VersionMismatch,
            ErrorCategory::PolicyDenied,
            ErrorCategory::Internal,
        ];

        // Both ends of the code bound are inclusive, and the same
        // verdict holds for every category.
        let at_cap = "a".repeat(64);
        let over_cap = "a".repeat(65);
        let detail_at_cap = "d".repeat(MAX_ERROR_FIELD_LEN);
        let detail_over_cap = "d".repeat(MAX_ERROR_FIELD_LEN + 1);
        for category in categories {
            // A 64-byte code is accepted; 65 is not.
            assert!(
                CoreError::new(category, at_cap.clone(), "ok").is_ok(),
                "{category:?} accepts a 64-byte code"
            );
            assert_eq!(
                CoreError::new(category, over_cap.clone(), "ok"),
                Err(ErrorCategory::InvalidInput),
                "{category:?} refuses 65"
            );
            // A 1024-byte detail is accepted; 1025 is not.
            assert!(
                CoreError::new(category, "c", detail_at_cap.clone()).is_ok(),
                "{category:?} accepts a 1024-byte detail"
            );
            assert_eq!(
                CoreError::new(category, "c", detail_over_cap.clone()),
                Err(ErrorCategory::InvalidInput),
                "{category:?} refuses 1025"
            );
            // An empty detail is explicitly legal (0-1024 bytes).
            assert!(
                CoreError::new(category, "c", "").is_ok(),
                "{category:?} accepts an empty detail"
            );
            // A one-byte code is the lower end.
            assert!(
                CoreError::new(category, "a", "d").is_ok(),
                "{category:?} accepts a one-byte code"
            );
            // The same invalid code is refused for every category, so
            // validation is not category-dependent.
            assert_eq!(
                CoreError::new(category, "Bad Code", "ok"),
                Err(ErrorCategory::InvalidInput),
                "{category:?} refuses an uppercase code"
            );
        }

        // `detail` counts UTF-8 bytes, not characters: four 2-byte
        // characters are 8 bytes and fit where the same count as
        // characters would not be assumed.
        let multibyte = "\u{e9}".repeat(4);
        assert_eq!(multibyte.len(), 8);
        let e = CoreError::new(ErrorCategory::Internal, "c", multibyte).expect("fits");
        assert_eq!(e.detail().len(), 8, "the detail is kept as bytes");
    }

    #[test]
    fn tags_round_trip() {
        for category in [
            ErrorCategory::InvalidInput,
            ErrorCategory::CapacityExceeded,
            ErrorCategory::StorageFailure,
            ErrorCategory::Timeout,
            ErrorCategory::Cancelled,
            ErrorCategory::VersionMismatch,
            ErrorCategory::PolicyDenied,
            ErrorCategory::Internal,
        ] {
            assert_eq!(ErrorCategory::from_tag(category.tag()), Some(category));
        }
        for outcome in [
            Outcome::Succeeded,
            Outcome::Failed,
            Outcome::Cancelled,
            Outcome::OutcomeUnknown,
        ] {
            assert_eq!(Outcome::from_tag(outcome.tag()), Some(outcome));
        }
    }

    #[test]
    fn unknown_tags_are_explicit_none() {
        assert_eq!(ErrorCategory::from_tag("totally_new"), None);
        assert_eq!(Outcome::from_tag("maybe"), None);
    }

    #[test]
    fn error_fields_are_validated() {
        assert_eq!(
            CoreError::new(ErrorCategory::InvalidInput, "", "x"),
            Err(ErrorCategory::InvalidInput)
        );
        let long = "x".repeat(MAX_ERROR_FIELD_LEN + 1);
        assert_eq!(
            CoreError::new(ErrorCategory::Internal, "code", long),
            Err(ErrorCategory::InvalidInput)
        );
        let quota = CoreError::new(
            ErrorCategory::CapacityExceeded,
            CODE_STORAGE_QUOTA_EXCEEDED,
            "session budget exhausted",
        )
        .expect("valid");
        assert_eq!(quota.code, CODE_STORAGE_QUOTA_EXCEEDED);
        assert!(quota.to_string().starts_with("[capacity_exceeded/"));
    }
}
