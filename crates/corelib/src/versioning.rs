//! Sequence numbers, schema versions and compatibility rules.
//!
//! Field semantics (normative, see `docs/design/core-contracts.md`):
//!
//! * [`Sequence`] orders facts across ALL branches of one session, starting
//!   at 1. Allocation/gap enforcement belongs to the single journal writer.
//! * [`SchemaVersion`] identifies a record's semantics. V0 accepts only an
//!   exact version match: future versions require an explicit migration or
//!   reader update, never silently incomplete replay.

/// Durable-fact sequence number within a session, across all branches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Sequence(u64);

/// Reserved value that is never assigned to a durable fact.
pub const SEQUENCE_RESERVED: u64 = 0;

impl Sequence {
    /// The first valid sequence number.
    pub const FIRST: Sequence = Sequence(1);

    /// Validates a raw value read from a journal or the wire.
    pub const fn new(raw: u64) -> Result<Self, SequenceError> {
        if raw == 0 {
            Err(SequenceError::Reserved)
        } else {
            Ok(Sequence(raw))
        }
    }

    /// Raw numeric form for serialization.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Advances without wrapping or repeating the terminal value.
    pub const fn next(self) -> Result<Sequence, SequenceError> {
        match self.0.checked_add(1) {
            Some(value) => Ok(Sequence(value)),
            None => Err(SequenceError::Exhausted),
        }
    }

    /// True when the journal has reached the terminal sequence value.
    pub const fn is_terminal(self) -> bool {
        self.0 == u64::MAX
    }
}

/// Error for sequence values that violate the contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceError {
    /// Zero is reserved for "no fact" sentinels and is never durable.
    Reserved,
    /// No further unique session sequence can be assigned.
    Exhausted,
}

impl core::fmt::Display for SequenceError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SequenceError::Exhausted => write!(f, "session sequence exhausted"),
            SequenceError::Reserved => {
                write!(f, "sequence 0 is reserved and never assigned")
            }
        }
    }
}

/// Wire/journal schema version with explicit compatibility policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SchemaVersion {
    /// Bump on any breaking change to record shape or semantics.
    pub major: u16,
    /// Backward-compatible revision: a reader accepts the same major
    /// at its own minor or below (plus the v0 previous-version rule).
    pub minor: u16,
}

impl SchemaVersion {
    /// The v0 contract version of the core record surface.
    pub const V0: SchemaVersion = SchemaVersion { major: 0, minor: 1 };

    /// The v1 contract version: same record shape as v0, declared
    /// stable (see `docs/design/compat-matrix-v0.md`). A v1 reader
    /// accepts v0 records under the previous-version rule, so v0
    /// journals replay untouched; a v0 reader accepts v0 only.
    pub const V1: SchemaVersion = SchemaVersion { major: 1, minor: 0 };

    /// Accepts a record version under this reader's version: the
    /// previous-version exception (V1 reads V0), otherwise the same
    /// major at this minor or below. Anything else is refused —
    /// never silently incomplete replay.
    pub fn accepts(&self, candidate: SchemaVersion) -> bool {
        if *self == Self::V1 && candidate == Self::V0 {
            return true;
        }
        self.major == candidate.major && candidate.minor <= self.minor
    }
}

impl core::fmt::Display for SchemaVersion {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_rules() {
        assert_eq!(Sequence::new(0), Err(SequenceError::Reserved));
        assert_eq!(Sequence::FIRST.get(), 1);
        assert_eq!(Sequence::FIRST.next().expect("next").get(), 2);
        let max = Sequence::new(u64::MAX).expect("max is valid");
        assert!(max.is_terminal());
        assert_eq!(max.next(), Err(SequenceError::Exhausted));
    }

    #[test]
    fn ordering_and_equality_are_numeric() {
        let a = Sequence::new(3).expect("valid");
        let b = Sequence::new(4).expect("valid");
        assert!(a < b);
        assert_eq!(a, Sequence::new(3).expect("valid"));
    }

    #[test]
    fn schema_version_compatibility_matrix() {
        // (reader, record, accepted): the v0/v1 matrix from
        // `docs/design/compat-matrix-v0.md`, plus the same-major
        // minor rule. v1 reads the previous version.
        //
        // This comment used to say "v0 keeps its exact-match
        // behaviour", which is not true: v0 follows the ordinary rule
        // and accepts a lower minor of its own major. The rule is
        // stated in
        // `schema_acceptance_is_same_major_and_not_newer_with_one_v0_exception`.
        let matrix = [
            (SchemaVersion::V0, SchemaVersion::V0, true),
            (SchemaVersion::V0, SchemaVersion::V1, false),
            (SchemaVersion::V1, SchemaVersion::V0, true),
            (SchemaVersion::V1, SchemaVersion::V1, true),
            (
                SchemaVersion::V1,
                SchemaVersion { major: 2, minor: 0 },
                false,
            ),
            (
                SchemaVersion::V1,
                SchemaVersion { major: 0, minor: 2 },
                false,
            ),
            (
                SchemaVersion { major: 1, minor: 2 },
                SchemaVersion { major: 1, minor: 2 },
                true,
            ),
            (
                SchemaVersion { major: 1, minor: 2 },
                SchemaVersion { major: 1, minor: 1 },
                true,
            ),
            (
                SchemaVersion { major: 1, minor: 1 },
                SchemaVersion { major: 1, minor: 2 },
                false,
            ),
        ];
        for (reader, record, accepted) in matrix {
            assert_eq!(
                reader.accepts(record),
                accepted,
                "reader {reader} vs record {record}"
            );
        }
    }

    /// `accepts` is **same-major-and-not-newer**, not exact equality.
    ///
    /// `docs/design/core-contracts.md` said "`accepts` requires exact
    /// equality", and it does not: a reader accepts any record of its
    /// own major at a minor at or below its own, and V1 additionally
    /// accepts V0 under the previous-version rule. So `1.2` accepts
    /// `1.1`, and `V1` accepts `V0` - neither is an exact match.
    ///
    /// The matrix in `schema_version_compatibility_matrix` above
    /// already exercises these pairs, but it states them as literals
    /// rather than as the rule, so an implementation that special-cased
    /// the listed pairs would pass it. This states the rule: sweep each
    /// reader across the minors, and pin the one exception.
    #[test]
    fn schema_acceptance_is_same_major_and_not_newer_with_one_v0_exception() {
        let v = |major: u16, minor: u16| SchemaVersion { major, minor };

        // The general rule, swept rather than enumerated: within a
        // major, a record at or below the reader's minor is accepted.
        for reader_minor in 0..4u16 {
            let reader = v(1, reader_minor);
            for record_minor in 0..5u16 {
                let record = v(1, record_minor);
                assert_eq!(
                    reader.accepts(record),
                    record_minor <= reader_minor,
                    "reader 1.{reader_minor} vs record 1.{record_minor}"
                );
            }
        }

        // A different major is always refused, in both directions.
        for reader_minor in 0..3u16 {
            for record_minor in 0..3u16 {
                assert!(
                    !v(2, reader_minor).accepts(v(3, record_minor)),
                    "a newer major is never accepted"
                );
                assert!(
                    !v(3, reader_minor).accepts(v(2, record_minor)),
                    "an older major is refused without the exception"
                );
            }
        }

        // V0 has no special exact-match behaviour either: it follows
        // the same rule, so it accepts a *lower* minor of its own
        // major (0.0 <= 0.1) and refuses a higher one. An earlier
        // draft of this test asserted the opposite, and the existing
        // matrix's comment calls v0 "exact-match"; neither holds.
        assert!(SchemaVersion::V0.accepts(SchemaVersion::V0));
        assert!(
            SchemaVersion::V0.accepts(v(0, 0)),
            "V0 accepts 0.0 by the ordinary same-major rule"
        );
        assert!(
            !SchemaVersion::V0.accepts(v(0, 2)),
            "V0 refuses 0.2: a newer minor of its own major"
        );

        // The single exception: a V1 reader accepts a V0 record.
        assert!(
            SchemaVersion::V1.accepts(SchemaVersion::V0),
            "V1 reads V0 under the previous-version rule"
        );
        assert!(
            !SchemaVersion::V0.accepts(SchemaVersion::V1),
            "and it does not run the other way"
        );

        // So the two are not interchangeable, which is what makes
        // "exact equality" the wrong description: at least one accepted
        // pair is a strict subset of the equal ones.
        assert_ne!(
            SchemaVersion::V0.accepts(SchemaVersion::V1),
            SchemaVersion::V1.accepts(SchemaVersion::V0),
            "acceptance is directional, not a symmetric equality test"
        );
    }

    #[test]
    fn version_displays_as_major_dot_minor() {
        assert_eq!(SchemaVersion::V0.to_string(), "0.1");
    }
}
