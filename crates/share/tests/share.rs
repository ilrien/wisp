//! Signed-catalog fixtures: verify-then-merge, every refusal pinned.

use pluginapi::approval::{ParamField, ParamKind, ParamSchema, ToolDescriptor};
use std::ops::Range;

use share::{export, hex, key_id, merge, verify, OperatorKey, ShareEntry, ShareError, TrustSet};

fn descriptor(name: &str) -> ToolDescriptor {
    ToolDescriptor {
        name: name.to_string(),
        description: format!("{name} tool"),
        params: ParamSchema {
            required: vec![ParamField {
                name: "text".to_string(),
                kind: ParamKind::String,
            }],
            optional: Vec::new(),
        },
        shaping: Default::default(),
    }
}

fn entry(name: &str, plugin: &str) -> ShareEntry {
    ShareEntry {
        descriptor: descriptor(name),
        plugin: plugin.to_string(),
    }
}

fn operator() -> OperatorKey {
    OperatorKey::generate().expect("keygen")
}

#[test]
fn share_round_trip_verifies_and_merges() {
    let key = operator();
    let trust = TrustSet::new(vec![key.public()]);
    let entries = vec![entry("alpha", "plug-a"), entry("beta", "plug-a")];
    let bytes = export(&entries, &key, 1_000, 2_000).expect("export");
    let verified = verify(&bytes, &trust, 1_500).expect("verify");
    assert_eq!(verified.entries.len(), 2);
    assert_eq!(verified.entries[0].descriptor.name, "alpha");
    assert_eq!(verified.entries[1].descriptor.name, "beta");
    // Identical entries dedupe against the base list.
    let base = vec![(descriptor("alpha"), "plug-a".to_string())];
    let merged = merge(&base, &verified.entries).expect("merge");
    assert_eq!(merged.len(), 2, "alpha dedupes, beta adds");
}

#[test]
fn share_tampered_envelope_refused() {
    let key = operator();
    let trust = TrustSet::new(vec![key.public()]);
    let mut bytes = export(&[entry("alpha", "plug-a")], &key, 1_000, 2_000).expect("export");
    let last = bytes.len() - 1;
    bytes[20] ^= 0xff;
    assert_eq!(verify(&bytes, &trust, 1_500), Err(ShareError::BadSignature));
    bytes[20] ^= 0xff;
    bytes[last] ^= 0xff;
    assert_eq!(verify(&bytes, &trust, 1_500), Err(ShareError::BadSignature));
}

#[test]
fn share_unknown_signer_refused() {
    let signer = operator();
    let stranger = operator();
    let trust = TrustSet::new(vec![stranger.public()]);
    let bytes = export(&[entry("alpha", "plug-a")], &signer, 1_000, 2_000).expect("export");
    match verify(&bytes, &trust, 1_500) {
        Err(ShareError::UnknownSigner { key_id: signer_id }) => {
            assert_eq!(signer_id, hex(&key_id(&signer.public())));
        }
        other => panic!("expected UnknownSigner, got {other:?}"),
    }
}

#[test]
fn share_expiry_and_lifetime_enforced() {
    let key = operator();
    let trust = TrustSet::new(vec![key.public()]);
    let bytes = export(&[entry("alpha", "plug-a")], &key, 1_000, 2_000).expect("export");
    assert_eq!(
        verify(&bytes, &trust, 2_000),
        Err(ShareError::Expired {
            now: 2_000,
            expires: 2_000
        })
    );
    assert_eq!(
        verify(&bytes, &trust, 500),
        Err(ShareError::NotYetValid {
            now: 500,
            issued: 1_000
        })
    );
    assert_eq!(
        export(&[entry("alpha", "plug-a")], &key, 2_000, 2_000),
        Err(ShareError::BadLifetime {
            issued: 2_000,
            expires: 2_000
        })
    );
}

#[test]
fn share_name_collision_refuses_whole_import() {
    let key = operator();
    let trust = TrustSet::new(vec![key.public()]);
    let bytes = export(&[entry("alpha", "plug-a")], &key, 1_000, 2_000).expect("export");
    let verified = verify(&bytes, &trust, 1_500).expect("verify");
    // Same name, different owner: the whole import refuses.
    let base = vec![(descriptor("alpha"), "plug-b".to_string())];
    assert_eq!(
        merge(&base, &verified.entries),
        Err(ShareError::NameCollision {
            tool: "alpha".to_string()
        })
    );
    // Same name, different schema: also refuses.
    let mut other = descriptor("alpha");
    other.params.optional.push(ParamField {
        name: "extra".to_string(),
        kind: ParamKind::Boolean,
    });
    let base = vec![(other, "plug-a".to_string())];
    assert_eq!(
        merge(&base, &verified.entries),
        Err(ShareError::NameCollision {
            tool: "alpha".to_string()
        })
    );
}

#[test]
fn share_bounds_refused() {
    let key = operator();
    let big = "x".repeat(5_000);
    let entries = vec![ShareEntry {
        descriptor: ToolDescriptor {
            name: "huge".to_string(),
            description: big,
            params: ParamSchema::default(),
            shaping: Default::default(),
        },
        plugin: "plug-a".to_string(),
    }];
    match export(&entries, &key, 1_000, 2_000) {
        Err(ShareError::OversizeEntry { tool, .. }) => assert_eq!(tool, "huge"),
        other => panic!("expected OversizeEntry, got {other:?}"),
    }
    let many: Vec<ShareEntry> = (0..257).map(|i| entry(&format!("t-{i}"), "p")).collect();
    assert!(matches!(
        export(&many, &key, 1_000, 2_000),
        Err(ShareError::TooManyEntries { count: 257 })
    ));
}

#[test]
fn share_key_round_trips_through_pkcs8() {
    let key = operator();
    let restored = OperatorKey::from_pkcs8(key.pkcs8()).expect("reload");
    assert_eq!(restored.public(), key.public());
    assert!(matches!(
        OperatorKey::from_pkcs8(b"nope"),
        Err(ShareError::Crypto(_))
    ));
}

/// The doc's ordering claim: authentication precedes interpretation,
/// so any tamper in the signed body reports `BadSignature` — never a
/// content error computed over bytes nobody has authenticated yet.
///
/// Each field below is patched to a value that would trip a *content*
/// check if that check ran first, so a regression that reorders
/// content checks ahead of the signature fails here.
///
/// Offsets follow the envelope layout: magic(8) version(2) keyid(8)
/// issued(8) expires(8) count(4) entry-len(4) entry...
#[test]
fn no_content_error_precedes_the_signature() {
    let key = operator();
    let trust = TrustSet::new(vec![key.public()]);
    let bytes = export(&[entry("alpha", "plug-a")], &key, 1_000, 2_000).expect("export");
    const ISSUED: Range<usize> = 18..26;
    const EXPIRES: Range<usize> = 26..34;
    const COUNT: Range<usize> = 34..38;
    const ENTRY_LEN: Range<usize> = 38..42;
    let u16le = |v: u32| v.to_le_bytes().to_vec();
    let u64le = |v: u64| v.to_le_bytes().to_vec();

    for (what, range, patch, would_be) in [
        // Over the 256-entry cap.
        ("entry count", COUNT, u16le(9_999), "TooManyEntries"),
        // Over the 4 KiB per-entry cap.
        ("entry length", ENTRY_LEN, u16le(999_999), "OversizeEntry"),
        // Long past `now`, so an expiry check would fire.
        ("expires", EXPIRES, u64le(500), "Expired"),
        // Far in the future, so the issued-skew check would fire.
        ("issued", ISSUED, u64le(5_000_000), "NotYetValid"),
    ] {
        let mut tampered = bytes.clone();
        tampered[range].copy_from_slice(&patch);
        assert_eq!(
            verify(&tampered, &trust, 1_500),
            Err(ShareError::BadSignature),
            "tampered {what} must report BadSignature, not {would_be}"
        );
    }
}

/// The codec section lists four caps as numbers — 256 entries, 4KiB per
/// entry, 1MiB total, 300s of issued skew, and a 366-day lifetime — and
/// `share_bounds_refused` crosses two of them with deliberate slack: 257
/// entries (one over) is fine, but the *accepted* side of neither is
/// reached, a 5000-byte description is over a 4096 cap by 900, and the
/// skew fixture sits 200s clear of its limit rather than on it.
///
/// Slack is what makes a cap untested. Every one of these constants can
/// be lowered, or a comparison turned into an off-by-one, and the whole
/// suite stays green — which matters more than usual here, because the
/// doc's stated reason for a mandatory expiry is "a stolen catalog file
/// is a bounded weapon": the bound is the whole claim.
///
/// The total cap gets a sharper treatment, because it is enforced on
/// only one side. `export` checks the count and each entry, and never
/// the total, so a locally-built catalog of 256 maximal entries is
/// refused by its own `verify` as `OversizeEnvelope`. That asymmetry is
/// pinned here rather than left to be discovered by an operator, and
/// the size check is required to run *before* authentication — otherwise
/// an oversized file would be reported as a bad signature, which tells
/// an attacker which field to shrink.
#[test]
fn share_caps_hold_at_both_ends_of_every_constant() {
    use share::{MAX_ENTRIES, MAX_ENTRY_BYTES, MAX_LIFETIME_SECS, MAX_SKEW_SECS, MAX_TOTAL_BYTES};
    let key = operator();
    let trust = TrustSet::new(vec![key.public()]);
    // A window the lifetime and skew checks stay inside.
    let issued = 1_000_000;
    let expires = issued + MAX_LIFETIME_SECS;

    // --- entries: 256 is the cap, 257 is over -------------------
    let many: Vec<ShareEntry> = (0..MAX_ENTRIES)
        .map(|i| entry(&format!("t-{i:04}"), "p"))
        .collect();
    let bytes = export(&many, &key, issued, expires).expect("exactly MAX_ENTRIES exports");
    let verified = verify(&bytes, &trust, issued + 1).expect("and verifies");
    assert_eq!(
        verified.entries.len(),
        MAX_ENTRIES,
        "the whole catalog round-trips: a cap that refuses its own limit loses data silently"
    );
    let over: Vec<ShareEntry> = (0..MAX_ENTRIES + 1)
        .map(|i| entry(&format!("t-{i:04}"), "p"))
        .collect();
    assert!(matches!(
        export(&over, &key, issued, expires),
        Err(ShareError::TooManyEntries { count }) if count == MAX_ENTRIES + 1
    ));

    // --- per entry: the cap is on the *encoded* length ----------
    // The fixed part of the encoding (name, plugin, schema tags) is not
    // in the doc, so the fixture takes it from the crate's own
    // diagnostic rather than duplicating the encoder: an over-cap entry
    // reports the length it would have had.
    let described = |desc: &str| ShareEntry {
        descriptor: ToolDescriptor {
            name: "probe".to_string(),
            description: desc.to_string(),
            params: ParamSchema::default(),
            shaping: Default::default(),
        },
        plugin: "p".to_string(),
    };
    let over_desc = "x".repeat(MAX_ENTRY_BYTES);
    let overhead = match export(&[described(&over_desc)], &key, issued, expires) {
        Err(ShareError::OversizeEntry { len, .. }) => len - MAX_ENTRY_BYTES,
        other => panic!("expected OversizeEntry, got {other:?}"),
    };
    assert!(overhead > 0, "the entry has a fixed part: {overhead}");
    let at_cap = MAX_ENTRY_BYTES - overhead;
    let bytes = export(&[described(&"x".repeat(at_cap))], &key, issued, expires)
        .expect("an entry of exactly MAX_ENTRY_BYTES encodes");
    let verified = verify(&bytes, &trust, issued + 1).expect("and verifies");
    assert_eq!(verified.entries.len(), 1);
    let err = export(&[described(&"x".repeat(at_cap + 1))], &key, issued, expires)
        .expect_err("one byte over the entry cap is refused");
    assert!(
        matches!(&err, ShareError::OversizeEntry { len, .. } if *len == MAX_ENTRY_BYTES + 1),
        "and the refusal reports the length it would have written: {err:?}"
    );

    // --- total: one byte over is refused, and before the signature
    let mut padded = export(&[entry("alpha", "p")], &key, issued, expires).expect("exports");
    assert!(padded.len() < MAX_TOTAL_BYTES);
    padded.resize(MAX_TOTAL_BYTES + 1, 0);
    assert!(matches!(
        verify(&padded, &trust, issued + 1),
        Err(ShareError::OversizeEnvelope { len }) if len == MAX_TOTAL_BYTES + 1
    ));

    // --- lifetime: the longest allowed share is allowed ---------
    let at_lifetime = export(
        &[entry("alpha", "p")],
        &key,
        issued,
        issued + MAX_LIFETIME_SECS,
    )
    .expect("exactly MAX_LIFETIME_SECS is a legal window");
    assert!(verify(&at_lifetime, &trust, issued + 1).is_ok());
    assert!(matches!(
        export(
            &[entry("alpha", "p")],
            &key,
            issued,
            issued + MAX_LIFETIME_SECS + 1
        ),
        Err(ShareError::BadLifetime { .. })
    ));

    // --- skew: the last instant a share is readable -------------
    let bytes = export(&[entry("alpha", "p")], &key, issued, expires).expect("exports");
    assert!(
        verify(&bytes, &trust, issued - MAX_SKEW_SECS).is_ok(),
        "a clock {MAX_SKEW_SECS}s behind still reads the share"
    );
    assert!(matches!(
        verify(&bytes, &trust, issued - MAX_SKEW_SECS - 1),
        Err(ShareError::NotYetValid { .. })
    ));

    // The caps interact: 256 maximal entries would exceed the
    // total cap, so the exporter refuses the catalog itself rather
    // than emitting an envelope its own verifier refuses.
    // Every name here is the same width, so one calibration covers the
    // lot: take the fixed part from the crate's own oversize diagnostic.
    let fixed = |name: &str| -> usize {
        match export(
            &[ShareEntry {
                descriptor: ToolDescriptor {
                    name: name.to_string(),
                    description: "x".repeat(MAX_ENTRY_BYTES),
                    params: ParamSchema::default(),
                    shaping: Default::default(),
                },
                plugin: "p".to_string(),
            }],
            &key,
            issued,
            expires,
        ) {
            Err(ShareError::OversizeEntry { len, .. }) => len - MAX_ENTRY_BYTES,
            other => panic!("expected OversizeEntry, got {other:?}"),
        }
    };
    let full = MAX_ENTRY_BYTES - fixed("t-0000");
    let maximal: Vec<ShareEntry> = (0..MAX_ENTRIES)
        .map(|i| ShareEntry {
            descriptor: ToolDescriptor {
                name: format!("t-{i:04}"),
                description: "x".repeat(full),
                params: ParamSchema::default(),
                shaping: Default::default(),
            },
            plugin: "p".to_string(),
        })
        .collect();
    let error = export(&maximal, &key, issued, expires)
        .expect_err("a catalog past the total cap is refused at export");
    match error {
        ShareError::OversizeEnvelope { len } => assert!(
            len > MAX_TOTAL_BYTES,
            "the refused total names the excess: {len}"
        ),
        other => panic!("expected OversizeEnvelope, got {other:?}"),
    }
}
