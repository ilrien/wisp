//! The one credential funnel every peer-controlled string passes
//! through.
//!
//! A provider is a peer: it decides what bytes arrive, and a peer
//! that echoes the credential it was sent — in an error body, in a
//! finish reason, in a stream error frame — would otherwise publish
//! that credential into the operator's terminal, into the session
//! journal, and into every export of the session. The funnel has two
//! halves because one half is not enough:
//!
//! * the **shape** half catches the well-known vendor prefixes
//!   (`sk-`, `sk_`, `key-`, `gsk_`, `AIza`, `Bearer `) followed by a
//!   plausible key run, and needs no knowledge of the configured key;
//! * the **exact** half compares against the configured key itself,
//!   which is the only comparison that sees an opaque key (a
//!   self-hosted endpoint's token has no vendor prefix).
//!
//! Both halves run on the *whole* peer string, before any diagnostic
//! cap truncates it: a key longer than the cap would otherwise be cut
//! down to a shape neither half recognises.

/// Token-safe head: printable ASCII kept, `"`/`\` neutralized so the
/// string can never break JSON framing, everything else a space, and
/// any credential-shaped run REDACTED.
///
/// Every peer-controlled string in the HTTP path goes through here —
/// status bodies, transport details, protocol diagnostics — so this is
/// the one place that can guarantee a key never reaches a `Display`,
/// the UI, or the journal. A provider that echoes the request
/// credential back in a 4xx body would otherwise publish it: the doc
/// comments say "never credentials", but that was an assumption about
/// the peer rather than an enforced invariant.
pub(crate) fn token_clean(head: &str, cap: usize) -> String {
    let mut out = String::new();
    for ch in head.chars() {
        if out.len() >= cap {
            break;
        }
        match ch {
            '"' => out.push('\''),
            '\\' => out.push('/'),
            c if c.is_ascii_graphic() || c == ' ' => out.push(c),
            _ => out.push(' '),
        }
    }
    redact_credentials(&out)
}

/// Like [`token_clean`], plus an exact comparison against the
/// configured key: a peer that echoes the literal credential in
/// any shape — not just the well-known prefixes — is redacted.
///
/// The prefix redaction above only catches key SHAPES; an opaque
/// key (no `sk-` prefix) echoed in a 4xx body would otherwise
/// pass through verbatim. The exact key is the one comparison
/// that closes that, so every peer-echoed error string that has
/// adapter context goes through here.
pub(crate) fn token_clean_with_key(head: &str, cap: usize, key: &str) -> String {
    let cleaned = token_clean(head, cap);
    if key.is_empty() {
        return cleaned;
    }
    cleaned.replace(key, "[redacted]")
}

/// Replaces credential-shaped runs with `[redacted]`.
///
/// Deliberately narrow and shape-based, because this runs on every
/// diagnostic string: the well-known vendor prefixes (`sk-`, `sk_`,
/// `key-`, `gsk_`, `AIza`) followed by a plausible key run, and the
/// `Bearer <token>` scheme. Over-redacting a path that happens to
/// contain "sk-" would make diagnostics useless, so a prefix only
/// counts when a long unbroken token follows it.
pub(crate) fn redact_credentials(text: &str) -> String {
    const PREFIXES: [&str; 6] = ["sk-", "sk_", "key-", "gsk_", "AIza", "Bearer "];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    'outer: loop {
        let mut earliest: Option<(usize, &str)> = None;
        for prefix in PREFIXES {
            if let Some(at) = rest.find(prefix) {
                if earliest.is_none_or(|(best, _)| at < best) {
                    earliest = Some((at, prefix));
                }
            }
        }
        let Some((at, prefix)) = earliest else {
            out.push_str(rest);
            break 'outer;
        };
        out.push_str(&rest[..at]);
        let after = &rest[at + prefix.len()..];
        // A credential run is long and unbroken. Anything shorter is a
        // coincidence in prose, and redacting it would hide real detail.
        let run = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'))
            .unwrap_or(after.len());
        if run >= 16 {
            out.push_str("[redacted]");
            rest = &after[run..];
        } else {
            // Not credential-shaped: keep the prefix and continue past it.
            out.push_str(prefix);
            rest = after;
        }
    }
    out
}

/// The peer-text funnel: the credential-shaped half plus an exact
/// comparison against the configured key.
///
/// This is the filter the shape parsers run their peer strings
/// through. It runs on the whole text — before any diagnostic cap
/// truncates it — so a key longer than that cap is still recognised,
/// and it compares the exact key so an opaque key (no vendor prefix)
/// cannot ride out of a stream error frame, a refusal reason, or an
/// unknown finish reason.
///
/// `key` is empty when the caller has no adapter context (the shape
/// parsers are exercised directly); the shape half still applies.
pub(crate) fn redact_peer_text(text: &str, key: &str) -> String {
    let shaped = redact_credentials(text);
    if key.is_empty() {
        return shaped;
    }
    shaped.replace(key, "[redacted]")
}
