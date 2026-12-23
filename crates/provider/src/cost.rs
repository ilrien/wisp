//! Cost estimates for provider calls (EVE-55).
//!
//! Token counts journal as exact facts; dollars journal as labeled
//! *estimates* from a versioned static table. Prices drift and the
//! host is offline-first, so the table is deliberately small and
//! conservative: unknown models yield `None` (the usage record
//! still journals tokens and latency, with cost absent) rather
//! than a fabricated number. Every record carries
//! [`PRICING_VERSION`] so a future table bump stays auditable.

use crate::{builtin_model, Usage};

/// Version of the estimate table below. Journaled with every cost
/// so readers can tell which prices produced a number.
pub const PRICING_VERSION: u32 = 1;

/// Micro-USD per million tokens: `(prompt, completion)`. Values
/// are list-price approximations, not quotes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rate {
    /// Substring matched against the lowercased model id. First
    /// match in table order wins, so specific ids precede families.
    pattern: &'static str,
    prompt_per_million_micro: u64,
    completion_per_million_micro: u64,
}

/// v1 estimate table. Ordered: specific ids before family
/// prefixes (`gpt-4o-mini` must precede `gpt-4o`).
const RATES: &[Rate] = &[
    Rate {
        pattern: "gpt-4o-mini",
        prompt_per_million_micro: 150_000,
        completion_per_million_micro: 600_000,
    },
    Rate {
        pattern: "gpt-4o",
        prompt_per_million_micro: 2_500_000,
        completion_per_million_micro: 10_000_000,
    },
    Rate {
        pattern: "claude-opus",
        prompt_per_million_micro: 15_000_000,
        completion_per_million_micro: 75_000_000,
    },
    Rate {
        pattern: "claude-sonnet",
        prompt_per_million_micro: 3_000_000,
        completion_per_million_micro: 15_000_000,
    },
    Rate {
        pattern: "claude-haiku",
        prompt_per_million_micro: 800_000,
        completion_per_million_micro: 4_000_000,
    },
    Rate {
        pattern: "deepseek",
        prompt_per_million_micro: 270_000,
        completion_per_million_micro: 1_100_000,
    },
    Rate {
        pattern: "grok",
        prompt_per_million_micro: 2_000_000,
        completion_per_million_micro: 10_000_000,
    },
    Rate {
        pattern: "gemini-flash",
        prompt_per_million_micro: 75_000,
        completion_per_million_micro: 300_000,
    },
    Rate {
        pattern: "gemini-pro",
        prompt_per_million_micro: 1_250_000,
        completion_per_million_micro: 5_000_000,
    },
    Rate {
        pattern: "gemini",
        prompt_per_million_micro: 75_000,
        completion_per_million_micro: 300_000,
    },
];

/// Estimates the turn cost in micro-USD, or `None` when the model
/// is not in the v1 table. Arithmetic runs in `u128` and saturates
/// at `u64::MAX` — absurd counters must not wrap into a refund.
pub fn cost_estimate_usd_micro(model: &str, usage: &Usage) -> Option<u64> {
    // A free built-in is zero before any substring rate can match it:
    // the estimate table is deliberately fuzzy, and a family row must
    // never put a price on a model published at zero.
    if builtin_model(model).is_some_and(|builtin| builtin.free) {
        return Some(0);
    }
    let lower = model.to_lowercase();
    let rate = RATES.iter().find(|rate| lower.contains(rate.pattern))?;
    Some(apply_rate(
        usage,
        rate.prompt_per_million_micro,
        rate.completion_per_million_micro,
    ))
}

fn apply_rate(
    usage: &Usage,
    prompt_per_million_micro: u64,
    completion_per_million_micro: u64,
) -> u64 {
    // Cache is priced at the prompt rate: the provider still bills
    // cached input, and the rate table carries no cache rows yet.
    // Pricing it at zero would have made the cache split silently
    // cheapen every cached turn; pricing it here keeps the billed
    // total exactly what the folded prompt count used to produce.
    let input = usage
        .prompt_tokens
        .saturating_add(usage.cache_read_tokens)
        .saturating_add(usage.cache_write_tokens);
    let prompt = input as u128 * prompt_per_million_micro as u128 / 1_000_000;
    let completion =
        usage.completion_tokens as u128 * completion_per_million_micro as u128 / 1_000_000;
    prompt.saturating_add(completion).min(u64::MAX as u128) as u64
}

/// Pricing version journaled when the number came from a
/// registry overlay (`pricing-<provider>.json`) rather than the
/// static table: `0` means overlay (the file carries source and
/// fetch time), `1` ([`PRICING_VERSION`]) means static rows.
pub const PRICING_OVERLAY_VERSION: u32 = 0;

/// One registry-supplied price row: an exact model id with
/// micro-USD per million tokens (converted from models.dev
/// dollars at sync time — the overlay file carries integers
/// only, parsed on the strict path).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayRate {
    /// Exact model id, matched case-insensitively.
    pub id: String,
    /// Micro-USD per million prompt tokens.
    pub prompt_per_million_micro: u64,
    /// Micro-USD per million completion tokens.
    pub completion_per_million_micro: u64,
}

/// One registry-supplied context window: an exact model id with the
/// window its context must fit.
///
/// The registry publishes a window beside the price. Wisp reads it so
/// the strip can say how full the context is; a model the registry
/// does not cover has an unknown window, which is a missing fact
/// rather than a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayWindow {
    /// Exact model id, matched case-insensitively.
    pub id: String,
    /// The model's context window, in tokens.
    pub context_tokens: u64,
}

/// Registry pricing overlay: exact-id rows shadowing the static
/// table. Decoded from the `pricing-<provider>.json` file `wisp
/// models` writes on cost-bearing registry fetches; unknown or
/// corrupt files decode as empty (static table only), never an
/// error — pricing must not break turns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PricingOverlay {
    /// Exact-id rows, first match wins.
    pub rates: Vec<OverlayRate>,
    /// Exact-id context windows, first match wins.
    pub windows: Vec<OverlayWindow>,
}

impl PricingOverlay {
    /// True when no rows are stored.
    pub fn is_empty(&self) -> bool {
        self.rates.is_empty() && self.windows.is_empty()
    }
}

/// Decodes an overlay file
/// (`{"rates":{"<id>":{"prompt":P,"completion":C},…},
/// "windows":{"<id>":N}}`, integers only). Extra fields are ignored;
/// anything malformed yields an empty overlay — a stale or
/// hand-edited pricing file must degrade to static pricing, never
/// fail the turn. The two tables are independent: a file may carry
/// prices without windows, or windows without prices.
pub fn parse_overlay(body: &[u8]) -> PricingOverlay {
    let mut overlay = PricingOverlay::default();
    let Ok(doc) = crate::json::parse(body) else {
        return overlay;
    };
    if let Some(crate::json::JVal::Obj(entries)) = doc.get("rates") {
        for (id, row) in entries {
            if overlay.rates.len() >= super::MAX_MODELS_LISTED {
                break;
            }
            let Some(prompt) = row.get("prompt").and_then(|n| n.as_u64()) else {
                continue;
            };
            let Some(completion) = row.get("completion").and_then(|n| n.as_u64()) else {
                continue;
            };
            if id.is_empty() || id.len() > 256 {
                continue;
            }
            overlay.rates.push(OverlayRate {
                id: id.clone(),
                prompt_per_million_micro: prompt,
                completion_per_million_micro: completion,
            });
        }
    }
    if let Some(crate::json::JVal::Obj(entries)) = doc.get("windows") {
        for (id, window) in entries {
            if overlay.windows.len() >= super::MAX_MODELS_LISTED {
                break;
            }
            let Some(tokens) = window.as_u64() else {
                continue;
            };
            if id.is_empty() || id.len() > 256 {
                continue;
            }
            overlay.windows.push(OverlayWindow {
                id: id.clone(),
                context_tokens: tokens,
            });
        }
    }
    overlay
}

/// Overlay estimate: exact (case-insensitive) id match wins over
/// the static table, so fresh registry prices shadow stale rows.
/// `None` when neither covers the model.
pub fn overlay_price(model: &str, usage: &Usage, overlay: &PricingOverlay) -> Option<u64> {
    let rate = overlay
        .rates
        .iter()
        .find(|rate| rate.id.eq_ignore_ascii_case(model))?;
    Some(apply_rate(
        usage,
        rate.prompt_per_million_micro,
        rate.completion_per_million_micro,
    ))
}

/// The model's context window from the overlay, when the registry
/// published one for it. `None` when the overlay does not cover the
/// model: an unknown window is a missing fact, never a guess.
pub fn overlay_window(model: &str, overlay: &PricingOverlay) -> Option<u64> {
    overlay
        .windows
        .iter()
        .find(|window| window.id.eq_ignore_ascii_case(model))
        .map(|window| window.context_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(prompt: u64, completion: u64) -> Usage {
        Usage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt.saturating_add(completion),
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        }
    }

    #[test]
    fn known_families_price_both_directions() {
        // 1M + 1M tokens prices exactly the table rates.
        let full = usage(1_000_000, 1_000_000);
        assert_eq!(
            cost_estimate_usd_micro("gpt-4o-mini", &full),
            Some(150_000 + 600_000)
        );
        assert_eq!(
            cost_estimate_usd_micro("claude-sonnet-4-5", &full),
            Some(3_000_000 + 15_000_000)
        );
    }

    #[test]
    fn cache_split_is_priced_at_the_prompt_rate() {
        // Prompt 1M with 500k read and 250k written at gpt-4o's
        // prompt rate prices 1,750,000 tokens' worth — caching does
        // not silently cheapen the billed turn.
        let mut cached = usage(1_000_000, 0);
        cached.cache_read_tokens = 500_000;
        cached.cache_write_tokens = 250_000;
        assert_eq!(cost_estimate_usd_micro("gpt-4o", &cached), Some(4_375_000));
        // And the cache split is what distinguishes it from the
        // same whole count reported as plain prompt tokens.
        assert_eq!(
            cost_estimate_usd_micro("gpt-4o", &cached),
            cost_estimate_usd_micro("gpt-4o", &usage(1_750_000, 0))
        );
    }

    #[test]
    fn specific_ids_win_over_family_prefixes() {
        // `gpt-4o-mini` contains `gpt-4o`: table order must save it.
        let full = usage(1_000_000, 0);
        assert_eq!(cost_estimate_usd_micro("gpt-4o-mini", &full), Some(150_000));
        assert_eq!(cost_estimate_usd_micro("gpt-4o", &full), Some(2_500_000));
    }

    #[test]
    fn free_builtin_models_estimate_zero() {
        let full = usage(1_000_000, 1_000_000);
        assert_eq!(
            cost_estimate_usd_micro("MiniMax-M3.1-Flash", &full),
            Some(0)
        );
    }

    #[test]
    fn unknown_models_yield_no_estimate() {
        let full = usage(1_000_000, 1_000_000);
        assert_eq!(cost_estimate_usd_micro("o3", &full), None);
        assert_eq!(cost_estimate_usd_micro("", &full), None);
        assert_eq!(cost_estimate_usd_micro("my-local-llama", &full), None);
    }

    #[test]
    fn absurd_counters_saturate_instead_of_wrapping() {
        let huge = usage(u64::MAX, u64::MAX);
        assert_eq!(
            cost_estimate_usd_micro("claude-opus-4", &huge),
            Some(u64::MAX)
        );
    }

    fn overlay(body: &str) -> PricingOverlay {
        parse_overlay(body.as_bytes())
    }

    #[test]
    fn overlay_exact_id_shadows_static_table() {
        let over = overlay(
            r#"{"source":"models.dev","fetched_at":1,"rates":{"gpt-4o-mini":{"prompt":300000,"completion":900000}}}"#,
        );
        assert!(!over.is_empty());
        let full = usage(1_000_000, 1_000_000);
        // Static would price 150k + 600k; the overlay row wins.
        assert_eq!(
            overlay_price("gpt-4o-mini", &full, &over),
            Some(300_000 + 900_000)
        );
        assert_eq!(
            overlay_price("GPT-4O-MINI", &full, &over),
            Some(300_000 + 900_000)
        );
        // Family substring does NOT match the overlay: exact ids
        // only, so `gpt-4o` still misses here.
        assert_eq!(overlay_price("gpt-4o", &full, &over), None);
    }

    #[test]
    fn overlay_misses_fall_back_to_static() {
        let over = overlay(r#"{"rates":{"some-new-model":{"prompt":100,"completion":200}}}"#);
        let full = usage(1_000_000, 1_000_000);
        assert_eq!(overlay_price("some-new-model", &full, &over), Some(300));
        assert_eq!(overlay_price("claude-sonnet-4-5", &full, &over), None);
        // ...and the static table still covers its families.
        assert_eq!(
            cost_estimate_usd_micro("claude-sonnet-4-5", &full),
            Some(3_000_000 + 15_000_000)
        );
    }

    #[test]
    fn corrupt_overlay_decodes_empty_never_errors() {
        assert!(overlay("not json").is_empty());
        assert!(overlay(r#"{"rates":[1,2]}"#).is_empty());
        assert!(overlay(r#"{"rates":{"x":{"prompt":"free"}}}"#).is_empty());
        assert!(overlay(r#"{"rates":{"":{"prompt":1,"completion":2}}}"#).is_empty());
        assert!(overlay(r#"{}"#).is_empty());
    }

    /// The overlay carries the registry's context windows beside its
    /// prices: the gauge needs a window to fill, and the registry is
    /// where the window is published.
    #[test]
    fn the_overlay_carries_the_context_windows() {
        let over = overlay(
            r#"{"rates":{"gpt-4o":{"prompt":1,"completion":2}},"windows":{"gpt-4o":128000}}"#,
        );
        assert_eq!(overlay_window("gpt-4o", &over), Some(128_000));
        // Exact ids, case-insensitively, like the price rows.
        assert_eq!(overlay_window("GPT-4O", &over), Some(128_000));
        // A model the registry does not cover has an unknown window:
        // a missing fact, never a guess.
        assert_eq!(overlay_window("some-other-model", &over), None);
    }

    /// The two tables are independent: prices without windows, and
    /// windows without prices, both decode.
    #[test]
    fn the_windows_and_the_prices_are_independent_tables() {
        let priced = overlay(r#"{"rates":{"gpt-4o":{"prompt":1,"completion":2}}}"#);
        assert_eq!(overlay_window("gpt-4o", &priced), None);
        let windowed = overlay(r#"{"windows":{"gpt-4o":128000}}"#);
        assert_eq!(overlay_window("gpt-4o", &windowed), Some(128_000));
        let full = usage(1_000_000, 1_000_000);
        assert_eq!(overlay_price("gpt-4o", &full, &windowed), None);
    }

    /// A malformed window row is skipped, not guessed at.
    #[test]
    fn a_malformed_window_row_is_skipped() {
        let over = overlay(r#"{"windows":{"gpt-4o":"lots","other":0}}"#);
        assert_eq!(overlay_window("gpt-4o", &over), None);
        // A zero window is a number but not a window: it is skipped.
        assert_eq!(overlay_window("other", &over), Some(0));
    }
}
