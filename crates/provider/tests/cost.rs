//! Pricing-table selection (EVE-55 billing): a specific model id must
//! win over the family prefix it contains, and an unpriced model is
//! `None` rather than zero.
//!
//! `RATES` is matched by *substring* against the lowercased model id and
//! takes the first hit in table order. That makes the order of the table
//! load-bearing in a way nothing in the type system or the compiler
//! checks: `gpt-4o-mini` contains `gpt-4o`, so if the family row came
//! first every mini call would be billed at the full-model rate.
//!
//! The source says so in a comment — "specific ids before family
//! prefixes (`gpt-4o-mini` must precede `gpt-4o`)" — and a comment is
//! not a gate. Sorting the table alphabetically, which is the single
//! most likely refactor anyone would apply to a constant array of
//! structs, moves `gpt-4o` ahead of `gpt-4o-mini` and over-bills the
//! cheap model by roughly sixteen times with no error anywhere.

use provider::{cost_estimate_usd_micro, Usage, PRICING_VERSION};

/// One million prompt and one million completion tokens, so a row's two
/// rates sum to exactly one entry in the table.
fn usage_million_each() -> Usage {
    Usage {
        prompt_tokens: 1_000_000,
        completion_tokens: 1_000_000,
        total_tokens: 2_000_000,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
    }
}

fn cost(model: &str) -> Option<u64> {
    cost_estimate_usd_micro(model, &usage_million_each())
}

#[test]
fn a_specific_model_id_outranks_the_family_prefix_it_contains() {
    // The cheap model contains the expensive family's name as a
    // substring, so it is the case that proves the ordering.
    let mini = cost("gpt-4o-mini").expect("gpt-4o-mini is priced");
    let full = cost("gpt-4o-2024-08-06").expect("the gpt-4o family is priced");

    assert_eq!(
        mini, 750_000,
        "gpt-4o-mini is billed at its own row (150k + 600k per million), \
         not the family rate"
    );
    assert_eq!(
        full, 12_500_000,
        "the dated full model is billed at the family rate (2.5M + 10M)"
    );
    assert!(
        mini * 10 < full,
        "and the two rows are far enough apart that swapping them cannot \
         go unnoticed: mini {mini} vs full {full}"
    );

    // The same shape on the other family.
    assert_eq!(
        cost("claude-sonnet-4-5"),
        Some(18_000_000),
        "a sonnet id is billed at the sonnet row (3M + 15M)"
    );
    assert_eq!(
        cost("claude-haiku-4-5"),
        Some(4_800_000),
        "and a haiku id at the haiku row (800k + 4.8M)"
    );
    assert_eq!(
        cost("claude-opus-4-1"),
        Some(90_000_000),
        "and opus at its own row (15M + 75M)"
    );

    // The patterns are literal substrings, so Anthropic's other common
    // id shape is not priced at all: `claude-3-5-sonnet` does not
    // contain `claude-sonnet`. That is the honest `None` rather than a
    // wrong number, and it is worth pinning so a future table edit
    // either covers these ids or deliberately does not.
    assert_eq!(
        cost("claude-3-5-sonnet-20241022"),
        None,
        "an id the table does not match is unpriced, not guessed"
    );

    // Matching is case-insensitive, which is the same substring rule
    // from the other side.
    assert_eq!(
        cost("GPT-4O-MINI"),
        Some(mini),
        "case does not change the row"
    );
}

#[test]
fn an_unpriced_model_is_none_rather_than_zero() {
    // `None` is the honest answer: nobody knows what this model costs.
    assert_eq!(
        cost("some-unreleased-model"),
        None,
        "an unknown model is unpriced, not free"
    );
    assert_eq!(cost(""), None, "and so is an empty id");

    // Zero tokens is a *priced* call that happened to cost nothing, which
    // is a different statement and must not be conflated with unknown.
    let zero = cost_estimate_usd_micro(
        "gpt-4o-mini",
        &Usage {
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
    );
    assert_eq!(
        zero,
        Some(0),
        "a priced model with no tokens is Some(0) — known, and zero"
    );
}

/// The registry overlay shadows the static table, and matches exactly.
///
/// `round_cost_micro` consults the overlay first and falls back to the
/// static table only when the overlay has no row for the model. Nothing
/// tested either half. It is the mechanism by which a registry pricing
/// update actually reaches a ledger, so a precedence flip would be
/// invisible: the number would still be produced, still be plausible, and
/// simply be the old one — which is the failure mode a cost column is
/// worst at.
///
/// The overlay also matches differently from the static table. Static
/// rows match by *substring* in table order, so their order is load
/// bearing; overlay rows match by *exact id*, case-insensitively. That
/// asymmetry is deliberate — an overlay is a curated list, not a family
/// guess — and it is what keeps an overlay row for `gpt-4o` from
/// silently repricing every `gpt-4o-mini` call.
#[test]
fn the_registry_overlay_shadows_the_static_table_and_matches_exactly() {
    use provider::{overlay_price, parse_overlay, PricingOverlay};

    let overlay = parse_overlay(
        // `rates` is an object keyed by model id, each row carrying
        // `prompt` and `completion` — not an array of rows. The first
        // draft of this fixture used an array, which parses to no rows at
        // all, and the resulting "overlay is empty" failure looks like a
        // parsing bug rather than a wrong fixture.
        br#"{"rates":{
            "gpt-4o":{"prompt":100,"completion":200},
            "custom-model":{"prompt":7,"completion":9}
        }}"#,
    );
    assert!(!overlay.is_empty(), "the overlay parsed: {overlay:?}");
    let usage = usage_million_each();

    // A row for a model the static table also knows: the overlay wins,
    // and it wins by a wide, unmistakable margin.
    let overlaid = overlay_price("gpt-4o", &usage, &overlay).expect("overlay prices gpt-4o");
    assert_eq!(
        overlaid, 300,
        "the overlay rate is used, not the static one"
    );
    let static_rate = cost_estimate_usd_micro("gpt-4o", &usage).expect("static also prices it");
    assert_eq!(
        static_rate, 12_500_000,
        "and the static rate is what the overlay is shadowing"
    );
    assert!(
        overlaid * 1000 < static_rate,
        "the two are far enough apart that a precedence flip is visible"
    );

    // Case-insensitive, as the doc for the row promises.
    assert_eq!(
        overlay_price("GPT-4O", &usage, &overlay),
        Some(300),
        "overlay ids match case-insensitively"
    );

    // Exact, not substring: an overlay row for the family does not
    // reprice the specific id beneath it.
    assert_eq!(
        overlay_price("gpt-4o-mini", &usage, &overlay),
        None,
        "an overlay row does not substring-match a longer model id"
    );

    // A model only the overlay knows.
    assert_eq!(
        overlay_price("custom-model", &usage, &overlay),
        Some(16),
        "and a model absent from the static table is priced by it alone"
    );

    // A corrupt or empty overlay falls back rather than zeroing the
    // ledger: the caller then reaches the static table.
    let corrupt = parse_overlay(b"this is not json");
    assert!(corrupt.is_empty(), "garbage parses to no rows: {corrupt:?}");
    assert_eq!(
        overlay_price("gpt-4o", &usage, &corrupt),
        None,
        "so the overlay declines to price anything and the static table \
         answers instead"
    );
    assert_eq!(
        overlay_price("gpt-4o", &usage, &PricingOverlay::default()),
        None,
        "and an empty overlay behaves the same way"
    );
}

/// The pricing section says the table is the v1 one
/// (`PRICING_VERSION = 1`) and that "arithmetic saturates instead of
/// wrapping". The saturation half had no test anywhere: the arithmetic
/// runs in `u128` and clamps to `u64::MAX`, and the source says why —
/// "absurd counters must not wrap into a refund" — but nothing in the
/// suite ever handed it an absurd counter.
///
/// A wrapped cost is worse than a missing one. An unpriced model is
/// `None`, journalled as such and counted honestly; a wrapped multiply
/// yields a small, confident, *wrong* number, and a wrapped sum can
/// even come out below the prompt charge alone. The `u128` ladder is
/// therefore load-bearing, and the single most likely "simplification"
/// — doing it in `u64` because the fields are `u64` — passes every
/// existing fixture, since they all use round token counts.
#[test]
fn absurd_token_counts_saturate_instead_of_wrapping_into_a_refund() {
    // The version the doc names. A v2 table has to break this
    // deliberately, which is what makes the on-disk records readable
    // later: the point of journalling a version is that a reader can
    // tell which prices produced a number.
    assert_eq!(
        PRICING_VERSION, 1,
        "docs/design/usage-ledger-v0.md: the v1 table, `PRICING_VERSION = 1`"
    );

    // The anchor: a real million each, at the documented gpt-4o row
    // (2_500_000 + 10_000_000 micro-USD per million). Every saturation
    // claim below is measured against a number that is known to be
    // right, so "large" is never mistaken for "correct".
    let exact = cost("gpt-4o").expect("gpt-4o is priced");
    assert_eq!(exact, 12_500_000, "a million tokens each is the row sum");

    // One counter on its own is enough to saturate: u64::MAX prompt
    // tokens at the gpt-4o rate is roughly 4.6e25 micro-USD, which is
    // far past u64::MAX. In u64 that multiply wraps to an arbitrary
    // value; the contract is the ceiling.
    let absurd = |prompt: u64, completion: u64| {
        cost_estimate_usd_micro(
            "gpt-4o",
            &Usage {
                prompt_tokens: prompt,
                completion_tokens: completion,
                total_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
        )
        .expect("gpt-4o is priced")
    };
    assert_eq!(absurd(u64::MAX, 0), u64::MAX, "prompt alone saturates");
    assert_eq!(absurd(0, u64::MAX), u64::MAX, "completion alone saturates");
    assert_eq!(
        absurd(u64::MAX, u64::MAX),
        u64::MAX,
        "both counters together still saturate rather than summing past the ceiling"
    );
    assert_eq!(
        absurd(u64::MAX / 2, 0),
        u64::MAX,
        "half the ceiling is already past it at this rate"
    );

    // A large but genuinely finite count is priced exactly, not
    // clipped: 1e12 prompt tokens is 1e6 million-token blocks, so the
    // answer is a plain multiple of the row. This is the line between
    // "big" and "absurd", and a saturate-everything refactor would
    // cross it.
    let big = absurd(1_000_000_000_000, 0);
    assert_eq!(
        big,
        1_000_000_000_000u64 / 1_000_000 * 2_500_000,
        "a large finite count is the exact row arithmetic, not the ceiling"
    );
    assert!(big < u64::MAX, "and it is nowhere near the ceiling");
    assert!(big > exact, "so the ceiling above was not just 'big'");

    // Saturation is monotone in the counters: more tokens never lowers
    // the estimate. A wrapped sum can invert this, which is how a
    // refund becomes a number nobody can explain.
    let mut previous = 0;
    for exponent in 0..19 {
        let tokens = 1u64 << exponent;
        let estimate = absurd(tokens, tokens);
        assert!(
            estimate >= previous,
            "estimate fell from {previous} to {estimate} at 2^{exponent} tokens"
        );
        previous = estimate;
    }
}

/// Cache is priced at the prompt rate: the split keeps the counters
/// apart for display, but the billed total is exactly what the folded
/// prompt count used to produce. A cache split that silently cheapened
/// cached turns would be a billing lie wearing a reporting fix.
#[test]
fn cached_input_costs_the_prompt_rate_not_zero() {
    let split = cost_estimate_usd_micro(
        "gpt-4o",
        &Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 0,
            total_tokens: 0,
            cache_read_tokens: 2_000_000,
            cache_write_tokens: 3_000_000,
        },
    )
    .expect("gpt-4o is priced");
    let folded = cost_estimate_usd_micro(
        "gpt-4o",
        &Usage {
            prompt_tokens: 6_000_000,
            completion_tokens: 0,
            total_tokens: 6_000_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        },
    )
    .expect("gpt-4o is priced");
    assert_eq!(
        split, folded,
        "1M fresh + 2M read + 3M written costs what 6M folded prompt cost"
    );
}
