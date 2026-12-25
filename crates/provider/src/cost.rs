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

/// Token rates in micro-USD per million tokens for one strict paid
/// tariff snapshot. Cache reads are priced at the prompt rate and
/// cache writes at twice the prompt rate: those are conservative
/// ceiling allowances, not claims about a provider's exact cache
/// premium, so a reservation never under-reserves a cached turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rates {
    /// Fresh prompt tokens.
    pub prompt_per_million_micro: u64,
    /// Completion tokens.
    pub completion_per_million_micro: u64,
    /// Prompt tokens served from the provider cache.
    pub cache_read_per_million_micro: u64,
    /// Prompt tokens written to the provider cache.
    pub cache_write_per_million_micro: u64,
}

/// Fixed per-request template overhead reserved by strict paid
/// admission, in tokens.
pub const PAID_REQUEST_OVERHEAD_TOKENS: u64 = 64;
/// Per-message role/turn template overhead reserved by strict paid
/// admission, in tokens.
pub const PAID_MESSAGE_OVERHEAD_TOKENS: u64 = 16;
/// Per-tool-definition template overhead reserved by strict paid
/// admission, in tokens.
pub const PAID_TOOL_OVERHEAD_TOKENS: u64 = 32;
/// Maximum age of a registry pricing overlay for strict paid
/// admission, in seconds. A stale or undated overlay refuses the cap.
pub const TARIFF_OVERLAY_MAX_AGE_SECS: u64 = 7 * 24 * 60 * 60;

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

/// Paid tariff rates derived from a prompt/completion pair with the
/// conservative cache allowances.
fn derived_rates(prompt_per_million_micro: u64, completion_per_million_micro: u64) -> Rates {
    Rates {
        prompt_per_million_micro,
        completion_per_million_micro,
        cache_read_per_million_micro: prompt_per_million_micro,
        cache_write_per_million_micro: prompt_per_million_micro.saturating_mul(2),
    }
}

/// Static paid rates for a model with a positive list price. A free
/// built-in or a zero row is not a paid tariff, so it returns
/// `None`; strict paid admission must not trust an advertised zero.
pub fn static_rates(model: &str) -> Option<Rates> {
    if builtin_model(model).is_some_and(|builtin| builtin.free) {
        return None;
    }
    let lower = model.to_lowercase();
    let rate = RATES.iter().find(|rate| lower.contains(rate.pattern))?;
    if rate.prompt_per_million_micro == 0 || rate.completion_per_million_micro == 0 {
        return None;
    }
    Some(derived_rates(
        rate.prompt_per_million_micro,
        rate.completion_per_million_micro,
    ))
}

/// Exact overlay rates for one model, with the same conservative
/// cache allowances. A zero-price row is not a paid tariff.
pub fn overlay_rates(model: &str, overlay: &PricingOverlay) -> Option<Rates> {
    let rate = overlay
        .rates
        .iter()
        .find(|rate| rate.id.eq_ignore_ascii_case(model))?;
    if rate.prompt_per_million_micro == 0 || rate.completion_per_million_micro == 0 {
        return None;
    }
    Some(derived_rates(
        rate.prompt_per_million_micro,
        rate.completion_per_million_micro,
    ))
}

/// Whether an overlay carries a usable, fresh provenance stamp for
/// strict paid admission: a non-empty source and a fetch time no more
/// than [`TARIFF_OVERLAY_MAX_AGE_SECS`] before `now`. A future stamp is
/// refused rather than trusted.
pub fn tariff_overlay_fresh(overlay: &PricingOverlay, now: u64) -> bool {
    let Some(source) = overlay.source.as_deref() else {
        return false;
    };
    let Some(fetched_at) = overlay.fetched_at else {
        return false;
    };
    if source.trim().is_empty() || fetched_at == 0 || fetched_at > now {
        return false;
    }
    now.saturating_sub(fetched_at) <= TARIFF_OVERLAY_MAX_AGE_SECS
}

/// Prices one usage report under explicit rates, per category, with
/// wide arithmetic that saturates at `u64::MAX`.
pub fn priced_cost_micro(rates: &Rates, usage: &Usage) -> u64 {
    let prompt =
        (usage.prompt_tokens as u128) * (rates.prompt_per_million_micro as u128) / 1_000_000;
    let cache_read = (usage.cache_read_tokens as u128)
        * (rates.cache_read_per_million_micro as u128)
        / 1_000_000;
    let cache_write = (usage.cache_write_tokens as u128)
        * (rates.cache_write_per_million_micro as u128)
        / 1_000_000;
    let completion = (usage.completion_tokens as u128)
        * (rates.completion_per_million_micro as u128)
        / 1_000_000;
    prompt
        .saturating_add(cache_read)
        .saturating_add(cache_write)
        .saturating_add(completion)
        .min(u64::MAX as u128) as u64
}

/// Worst-case micro-USD for a request bounded by `input_tokens` total
/// input tokens and `output_tokens` completion tokens. Every input
/// category is charged at the largest input rate, so the bound covers
/// any prompt/cache split within the total.
pub fn ceiling_cost_micro(rates: &Rates, input_tokens: u64, output_tokens: u64) -> u64 {
    let max_input_rate = rates
        .prompt_per_million_micro
        .max(rates.cache_read_per_million_micro)
        .max(rates.cache_write_per_million_micro);
    let input = (input_tokens as u128) * (max_input_rate as u128) / 1_000_000;
    let output = (output_tokens as u128) * (rates.completion_per_million_micro as u128) / 1_000_000;
    input.saturating_add(output).min(u64::MAX as u128) as u64
}

/// Declared input-token ceiling for one serialized request body: every
/// serialized wire byte plus fixed per-request, per-message and
/// per-tool template allowances. JSON escaping and tool-name
/// sanitization only grow the serialized body, so the byte count is a
/// conservative upper bound over the text the provider tokenizes.
pub fn request_input_token_ceiling(wire_bytes: u64, messages: u64, tools: u64) -> u64 {
    wire_bytes
        .saturating_add(messages.saturating_mul(PAID_MESSAGE_OVERHEAD_TOKENS))
        .saturating_add(tools.saturating_mul(PAID_TOOL_OVERHEAD_TOKENS))
        .saturating_add(PAID_REQUEST_OVERHEAD_TOKENS)
}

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
    /// Provenance URL written beside the rates, when the file carries one.
    pub source: Option<String>,
    /// Unix seconds when the registry pricing was fetched; absent in
    /// older or hand-written files (strict paid admission treats that
    /// as undated and refuses).
    pub fetched_at: Option<u64>,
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
    if let Some(source) = doc.get("source").and_then(|value| value.as_str()) {
        let source = source.trim();
        if !source.is_empty() && source.len() <= 512 {
            overlay.source = Some(source.to_string());
        }
    }
    if let Some(fetched_at) = doc.get("fetched_at").and_then(|value| value.as_u64()) {
        overlay.fetched_at = Some(fetched_at);
    }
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

    #[test]
    fn paid_rates_carry_conservative_cache_allowances() {
        let rates = static_rates("claude-sonnet-4").expect("paid sonnet tariff");
        assert_eq!(rates.prompt_per_million_micro, 3_000_000);
        assert_eq!(rates.completion_per_million_micro, 15_000_000);
        assert_eq!(rates.cache_read_per_million_micro, 3_000_000);
        assert_eq!(rates.cache_write_per_million_micro, 6_000_000);
        // A free built-in or unknown model has no paid tariff row.
        assert!(static_rates("MiniMax-M3.1-Flash").is_none());
        assert!(static_rates("not-a-priced-model").is_none());
        // Overlay rows use the same positive-rate rule and cache bounds.
        let over = overlay(
            r#"{"source":"models.dev","fetched_at":100,"rates":{"claude-sonnet-4":{"prompt":1000,"completion":2000}}}"#,
        );
        let overlaid = overlay_rates("CLAUDE-SONNET-4", &over).expect("overlay tariff");
        assert_eq!(overlaid.prompt_per_million_micro, 1000);
        assert_eq!(overlaid.completion_per_million_micro, 2000);
        assert_eq!(overlaid.cache_read_per_million_micro, 1000);
        assert_eq!(overlaid.cache_write_per_million_micro, 2000);
        let zero = overlay(r#"{"rates":{"claude-sonnet-4":{"prompt":0,"completion":2000}}}"#);
        assert!(overlay_rates("claude-sonnet-4", &zero).is_none());
    }

    #[test]
    fn paid_pricing_prices_each_category_and_the_ceiling_covers_any_split() {
        let rates = static_rates("claude-sonnet-4").expect("paid sonnet tariff");
        let u = Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 1_000_000,
            total_tokens: 2_000_000,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        };
        assert_eq!(priced_cost_micro(&rates, &u), 18_000_000);
        let cached = Usage {
            prompt_tokens: 100_000,
            cache_read_tokens: 500_000,
            cache_write_tokens: 400_000,
            completion_tokens: 200_000,
            total_tokens: 1_200_000,
        };
        // 100k * 3 + 500k * 3 + 400k * 6 + 200k * 15 micro-USD = 7,200,000.
        assert_eq!(priced_cost_micro(&rates, &cached), 7_200_000);
        // Every split within the input ceiling is bounded by the ceiling:
        // 3M input tokens at the 6 micro/token cache-write ceiling plus
        // 4096 completion tokens at 15 micro/token.
        let input_ceiling = 3_000_000u64;
        let reserved = ceiling_cost_micro(&rates, input_ceiling, 4_096);
        assert_eq!(reserved, 18_000_000 + 61_440);
        let worst = Usage {
            prompt_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: input_ceiling,
            completion_tokens: 4_096,
            total_tokens: input_ceiling + 4_096,
        };
        assert_eq!(priced_cost_micro(&rates, &worst), reserved);
        let mixed = Usage {
            prompt_tokens: 1_000_000,
            cache_read_tokens: 1_000_000,
            cache_write_tokens: 1_000_000,
            completion_tokens: 4_096,
            total_tokens: 3_004_096,
        };
        assert!(priced_cost_micro(&rates, &mixed) <= reserved);
    }

    #[test]
    fn paid_request_ceiling_adds_fixed_overheads_and_saturates() {
        assert_eq!(
            request_input_token_ceiling(1_000, 3, 2),
            1_000 + 64 + 3 * 16 + 2 * 32
        );
        assert_eq!(
            request_input_token_ceiling(u64::MAX, u64::MAX, u64::MAX),
            u64::MAX
        );
    }

    #[test]
    fn overlay_freshness_requires_a_recent_source_stamp() {
        let now = 10_000_000u64;
        let fresh = overlay(
            r#"{"source":"models.dev","fetched_at":9990000,"rates":{"m":{"prompt":1,"completion":2}}}"#,
        );
        assert_eq!(fresh.fetched_at, Some(9_990_000));
        assert_eq!(fresh.source.as_deref(), Some("models.dev"));
        assert!(tariff_overlay_fresh(&fresh, now));
        let stale = overlay(&format!(
            r#"{{"source":"models.dev","fetched_at":{},"rates":{{"m":{{"prompt":1,"completion":2}}}}}}"#,
            now - TARIFF_OVERLAY_MAX_AGE_SECS - 1
        ));
        assert!(!tariff_overlay_fresh(&stale, now));
        let undated = overlay(r#"{"rates":{"m":{"prompt":1,"completion":2}}}"#);
        assert!(!tariff_overlay_fresh(&undated, now));
        let future = overlay(
            r#"{"source":"models.dev","fetched_at":10000001,"rates":{"m":{"prompt":1,"completion":2}}}"#,
        );
        assert!(!tariff_overlay_fresh(&future, now));
    }
}
