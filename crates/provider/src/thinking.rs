//! Thinking levels: Pi's seven levels over Wisp's three wire shapes.
//!
//! Pi cycles `off`, `minimal`, `low`, `medium`, `high`, `xhigh`,
//! `max` (`EXTENDED_THINKING_LEVELS` in its 1.4.0 bundle) and keeps
//! per-model support beside each model (`reasoning` plus a
//! `thinkingLevelMap` whose `null` refuses a level). Wisp has no
//! per-model capability registry, so support is a static family
//! table in the style of the cost table — with one deliberate
//! difference: the cost table matches loose substrings because a
//! mispriced estimate is still an estimate, while this table
//! matches exact ids and family prefixes because a false positive
//! here is a provider 400, not a wrong number.
//!
//! Two divergences from Pi, both documented:
//!
//! - Pi defaults to `medium`; Wisp defaults to [`ThinkingLevel::Off`].
//!   Off sends byte-identical bodies to a request without thinking,
//!   so headless and piped turns keep their contracted bytes until
//!   the operator opts in.
//! - Pi keeps per-model thinking budgets; Wisp v0 keeps one fixed
//!   budget table ([`ThinkingLevel::budget_tokens`]). Anthropic
//!   requires `budget_tokens >= 1024` and below `max_tokens`, and
//!   Wisp sends `max_tokens = 4096`, so the table spans that window
//!   and `max` leaves 1024 tokens of headroom for the answer — the
//!   same clamp shape Pi applies (`budget <= maxTokens - 1024`).
//!
//! Wire mapping: OpenAI-shape models take `reasoning_effort` by
//! name, Anthropic takes `thinking: {type, budget_tokens}`, Gemini
//! takes `generationConfig.thinkingConfig.thinkingBudget`. Off
//! omits the parameter everywhere (the provider default), never a
//! disable value — current behavior is exactly "no parameter".
//!
//! Contributed providers are out of scope: the provider protocol is
//! frozen, so the neutral request carries no thinking field and the
//! session refuses non-off levels on plugin sources (post-v0 work,
//! with the other neutral-request extensions).

use std::fmt;

use crate::{builtin_model, shapes::ApiShape};

/// One of Pi's seven thinking levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThinkingLevel {
    /// No thinking parameter is sent. The default, and the only
    /// level an incapable model or a contributed provider takes.
    #[default]
    Off,
    /// The lightest reasoning a family offers.
    Minimal,
    /// Light reasoning.
    Low,
    /// Middle reasoning.
    Medium,
    /// Heavy reasoning.
    High,
    /// Heavier than heavy, where the family offers it.
    XHigh,
    /// The strongest setting on offer; maps to the family's top
    /// effort name or its largest budget.
    Max,
}

impl ThinkingLevel {
    /// Parses one of the seven level names. Names are lowercase;
    /// matching is case-insensitive and trims whitespace. Anything
    /// else is `None` — an unknown name is refused, never a guess.
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_lowercase().as_str() {
            "off" => Some(ThinkingLevel::Off),
            "minimal" => Some(ThinkingLevel::Minimal),
            "low" => Some(ThinkingLevel::Low),
            "medium" => Some(ThinkingLevel::Medium),
            "high" => Some(ThinkingLevel::High),
            "xhigh" => Some(ThinkingLevel::XHigh),
            "max" => Some(ThinkingLevel::Max),
            _ => None,
        }
    }

    /// The next level in cycle order, wrapping from `max` to `off`.
    pub fn next(self) -> Self {
        match self {
            ThinkingLevel::Off => ThinkingLevel::Minimal,
            ThinkingLevel::Minimal => ThinkingLevel::Low,
            ThinkingLevel::Low => ThinkingLevel::Medium,
            ThinkingLevel::Medium => ThinkingLevel::High,
            ThinkingLevel::High => ThinkingLevel::XHigh,
            ThinkingLevel::XHigh => ThinkingLevel::Max,
            ThinkingLevel::Max => ThinkingLevel::Off,
        }
    }

    /// The thinking-token budget for the level, or `None` for
    /// [`ThinkingLevel::Off`]. Shared by the Anthropic and Gemini
    /// shapes; the OpenAI shape takes effort names, not budgets.
    pub fn budget_tokens(self) -> Option<u32> {
        match self {
            ThinkingLevel::Off => None,
            ThinkingLevel::Minimal => Some(1024),
            ThinkingLevel::Low => Some(1600),
            ThinkingLevel::Medium => Some(2048),
            ThinkingLevel::High => Some(2600),
            ThinkingLevel::XHigh => Some(3000),
            ThinkingLevel::Max => Some(3072),
        }
    }
}

impl fmt::Display for ThinkingLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            ThinkingLevel::Off => "off",
            ThinkingLevel::Minimal => "minimal",
            ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High => "high",
            ThinkingLevel::XHigh => "xhigh",
            ThinkingLevel::Max => "max",
        };
        f.write_str(name)
    }
}

/// Whether one model id takes a thinking control on one wire shape.
///
/// Matching is exact-id or family-prefix against the lowercased id:
/// `gpt-5` covers `gpt-5-mini` and `gpt-5-2025-08-07` but not
/// `gpt-4o`, and a family on the wrong shape (`gpt-5` on Anthropic,
/// `claude-sonnet-4-5` on OpenAI) is refused — a thinking parameter
/// for one vendor's wire is a 400 on another's. Unknown families
/// refuse: a future reasoning model needs a table row, and until it
/// has one the level is refused rather than sent.
pub fn thinking_supported(shape: ApiShape, model: &str) -> bool {
    if let Some(builtin) = builtin_model(model) {
        return !builtin.reasoning_efforts.is_empty()
            && matches!(shape, ApiShape::OpenAi | ApiShape::Anthropic);
    }
    const OPENAI_FAMILIES: &[&str] = &["o1", "o3", "o4", "gpt-5"];
    const ANTHROPIC_FAMILIES: &[&str] = &[
        "claude-3-7",
        "claude-sonnet-4",
        "claude-opus-4",
        "claude-haiku-4",
    ];
    const GEMINI_FAMILIES: &[&str] = &["gemini-2.5", "gemini-2.0-flash-thinking"];
    let families = match shape {
        ApiShape::OpenAi => OPENAI_FAMILIES,
        ApiShape::Anthropic => ANTHROPIC_FAMILIES,
        ApiShape::Gemini => GEMINI_FAMILIES,
    };
    let lower = model.to_lowercase();
    families.iter().any(|family| {
        lower == *family
            || lower.starts_with(&format!("{family}-"))
            || lower.starts_with(&format!("{family}."))
    })
}

/// Whether the model is an OpenAI-shape o-series id (`o1`/`o3`/`o4`
/// families, not `gpt-5`). The o-series takes `low`/`medium`/`high`
/// only; out-of-range levels clamp to the nearest supported name
/// instead of 400ing.
fn is_o_series(model: &str) -> bool {
    let lower = model.to_lowercase();
    ["o1", "o3", "o4"].iter().any(|family| {
        lower == *family
            || lower.starts_with(&format!("{family}-"))
            || lower.starts_with(&format!("{family}."))
    })
}

/// The OpenAI `reasoning_effort` name for one level on one model, or
/// `None` for [`ThinkingLevel::Off`]. `max` is the family's top
/// effort name (`xhigh` on `gpt-5`, `high` on the o-series); the
/// o-series clamps `minimal` up to `low`.
pub fn effort_name(model: &str, level: ThinkingLevel) -> Option<&'static str> {
    if let Some(builtin) = builtin_model(model) {
        let name = match level {
            ThinkingLevel::Off => return None,
            ThinkingLevel::Minimal | ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High => "high",
            ThinkingLevel::XHigh => "xhigh",
            ThinkingLevel::Max => "max",
        };
        return builtin.reasoning_efforts.contains(&name).then_some(name);
    }
    let o_series = is_o_series(model);
    match level {
        ThinkingLevel::Off => None,
        ThinkingLevel::Minimal => Some(if o_series { "low" } else { "minimal" }),
        ThinkingLevel::Low => Some("low"),
        ThinkingLevel::Medium => Some("medium"),
        ThinkingLevel::High => Some("high"),
        ThinkingLevel::XHigh => Some(if o_series { "high" } else { "xhigh" }),
        ThinkingLevel::Max => Some(if o_series { "high" } else { "xhigh" }),
    }
}
