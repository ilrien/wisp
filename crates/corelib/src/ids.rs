//! Typed, opaque identifiers for sessions, branches, calls and plugins.
//!
//! Field semantics (normative for v0, see `docs/design/core-contracts.md`):
//!
//! * Every identifier is a non-empty ASCII string of printable characters
//!   excluding `"`, `\`, and control characters, at most [`MAX_ID_LEN`] bytes.
//! * Identifiers compare and hash by value; they are opaque outside core and
//!   carry no structure beyond these syntactic rules.
//! * Construction validates; the byte form is the canonical serialized form.

/// Maximum byte length of any identifier string.
pub const MAX_ID_LEN: usize = 128;

/// Error produced when identifier syntax is violated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdError {
    /// Empty strings are not valid identifiers.
    Empty,
    /// Identifiers are capped so journals and indexes stay bounded.
    TooLong { len: usize },
    /// Only printable ASCII except `"` and `\` is accepted; this keeps the
    /// canonical JSON encoding escape-free and line-safe.
    InvalidByte(u8),
}

impl core::fmt::Display for IdError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            IdError::Empty => write!(f, "identifier must not be empty"),
            IdError::TooLong { len } => {
                write!(f, "identifier length {len} exceeds limit {MAX_ID_LEN}")
            }
            IdError::InvalidByte(b) => {
                write!(f, "identifier contains invalid byte 0x{b:02x}")
            }
        }
    }
}

/// The shared name syntax: non-empty, at most [`MAX_ID_LEN`] bytes,
/// printable ASCII (`0x20`–`0x7e`) minus `"` and `\`.
///
/// Identifiers and the plugin registry's *contribution* names are the
/// same rule — a contribution name is a protocol method name, and
/// `docs/design/core-contracts.md` states the byte window for both. It
/// lives here so the registry, the UI schema, and `PluginId::new`
/// cannot drift apart behind three copies of the literal.
pub fn is_valid_id_syntax(raw: &str) -> bool {
    validate(raw).is_ok()
}

fn validate(raw: &str) -> Result<(), IdError> {
    if raw.is_empty() {
        return Err(IdError::Empty);
    }
    if raw.len() > MAX_ID_LEN {
        return Err(IdError::TooLong { len: raw.len() });
    }
    for &b in raw.as_bytes() {
        let printable = (0x20..=0x7e).contains(&b);
        let excluded = b == b'"' || b == b'\\';
        if !printable || excluded {
            return Err(IdError::InvalidByte(b));
        }
    }
    Ok(())
}

macro_rules! define_id {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            /// Validates and wraps a raw identifier string.
            pub fn new(raw: impl Into<String>) -> Result<Self, IdError> {
                let raw = raw.into();
                validate(&raw)?;
                Ok(Self(raw))
            }

            /// The canonical byte form (identical to the serialized form).
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl core::fmt::Display for $name {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

define_id!(
    SessionId,
    "Identifies one durable session across journals and snapshots."
);
define_id!(
    BranchId,
    "Identifies a branch within a session; the initial branch is chosen by the host."
);
define_id!(
    CallId,
    "Identifies one tool/plugin invocation for cancellation and settlement."
);
define_id!(
    PluginId,
    "Identifies a registered plugin instance for provenance and disposal."
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_printable_ascii_within_cap() {
        assert!(SessionId::new("s-1").is_ok());
        let max = "a".repeat(MAX_ID_LEN);
        assert!(BranchId::new(max).is_ok());
    }

    #[test]
    fn rejects_empty_overlong_and_excluded_bytes() {
        assert_eq!(SessionId::new(""), Err(IdError::Empty));
        let long = "a".repeat(MAX_ID_LEN + 1);
        assert_eq!(
            CallId::new(long),
            Err(IdError::TooLong {
                len: MAX_ID_LEN + 1
            })
        );
        assert!(matches!(
            PluginId::new("a\"b"),
            Err(IdError::InvalidByte(b'"'))
        ));
        assert!(matches!(
            PluginId::new("a\\b"),
            Err(IdError::InvalidByte(b'\\'))
        ));
        assert!(matches!(
            SessionId::new("a\tb"),
            Err(IdError::InvalidByte(0x09))
        ));
        assert!(matches!(
            SessionId::new("a\u{e9}b"),
            Err(IdError::InvalidByte(_))
        ));
    }

    /// The accepted byte window is exactly 0x20..=0x7e, and strings
    /// are taken verbatim.
    ///
    /// `docs/design/core-contracts.md` specifies "printable ASCII
    /// (0x20-0x7e) excluding quote and backslash ... spaces are
    /// allowed, no normalization ... is performed". The existing
    /// fixtures reject 0x09 and a non-ASCII byte, which sit well
    /// outside the window, so nothing pinned either *end* of it: an
    /// implementation using 0x21..=0x7e (dropping the space) or
    /// 0x20..=0x7d (dropping `~`) would pass every current test.
    ///
    /// No normalization is the other half, and it is what makes a
    /// space significant rather than cosmetic: `"a"` and `" a "` are
    /// different ids, so trimming one into the other would be an
    /// identity collision.
    #[test]
    fn id_bytes_span_exactly_0x20_to_0x7e_and_are_never_normalised() {
        // Both ends of the window are inclusive.
        for (raw, accepted, what) in [
            (" ", true, "0x20 space is inside the window"),
            ("~", true, "0x7e tilde is inside the window"),
            ("\u{1f}", false, "0x1f is one below the window"),
            ("\u{7f}", false, "0x7f DEL is one above the window"),
        ] {
            let id = PluginId::new(raw);
            assert_eq!(id.is_ok(), accepted, "{what}: {raw:?} -> {:?}", id.err());
        }

        // Every other printable ASCII byte is accepted, so the window
        // is the range and not a short allowlist.
        for b in 0x20u8..=0x7e {
            let raw = format!("a{}b", b as char);
            if b == b'"' || b == b'\\' {
                assert!(
                    PluginId::new(raw.clone()).is_err(),
                    "0x{b:02x} is excluded and must be refused"
                );
            } else {
                assert!(
                    PluginId::new(raw).is_ok(),
                    "0x{b:02x} is inside the printable range"
                );
            }
        }

        // Spaces are allowed and *significant*: no trimming, so ids
        // that differ only by whitespace stay distinct.
        let plain = PluginId::new("a").expect("plain");
        let padded = PluginId::new(" a ").expect("spaces are allowed");
        assert_ne!(
            plain, padded,
            "a leading/trailing space is part of the id, not trimmed"
        );
        let inner = PluginId::new("a b").expect("inner space");
        assert_ne!(plain, inner, "an inner space is significant too");
        assert_eq!(
            padded.as_str(),
            " a ",
            "and the value is exposed verbatim, not normalised"
        );

        // Interior whitespace of every allowed kind survives, while
        // the tab that would separate words on paper is still out.
        assert!(PluginId::new("a b c").is_ok(), "inner spaces survive");
        assert!(
            matches!(PluginId::new("a\tb"), Err(IdError::InvalidByte(0x09))),
            "a tab is not printable ASCII and stays refused"
        );
    }

    #[test]
    fn different_id_types_do_not_unify() {
        // Distinct newtype wrappers keep identities non-interchangeable even
        // when their string forms coincide.
        let s = SessionId::new("x").expect("valid");
        let b = BranchId::new("x").expect("valid");
        assert_ne!(s.as_str(), ""); // sanity
        assert_eq!(b.as_str(), s.as_str());
    }
}
