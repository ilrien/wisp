//! Static metadata for first-class built-in models.
//!
//! Wisp's v0 provider protocol does not carry per-model metadata, and the
//! runtime catalog only carries ids. Capability checks therefore live
//! in small static tables (cost, images, thinking) keyed by exact model
//! id. This module is the one place a shipped model's published
//! capabilities and limits are named together, so those tables cannot
//! disagree about what the model can do.

/// One shipped model with its published capabilities and limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinModel {
    /// Exact id used on the wire and in the catalog cache.
    pub id: &'static str,
    /// Canonical provider this row belongs to.
    pub provider: &'static str,
    /// Human name from the upstream catalogue.
    pub name: &'static str,
    /// Total context window, in tokens.
    pub context_tokens: u64,
    /// Maximum prompt tokens the endpoint accepts. The MiniMax plan
    /// publishes a context window, not a separate input cap.
    pub input_tokens: u64,
    /// Maximum completion tokens the endpoint accepts.
    pub output_tokens: u64,
    /// Whether image parts are accepted on this shape.
    pub image_input: bool,
    /// Whether tool calls are accepted on this shape.
    pub tool_call: bool,
    /// Reasoning efforts the endpoint publishes. `Off` is always
    /// available and is represented by an absent wire field.
    pub reasoning_efforts: &'static [&'static str],
    /// True when every published price is zero.
    pub free: bool,
}

/// Models that ship as first-class built-ins.
///
/// `MiniMax-M3.1-Flash` is the plan-backed tier observed in the public
/// models.dev catalogue on 2026-11-17: zero input, output, cache-read
/// and cache-write cost, 1,000,000 context tokens, 524,288 output
/// tokens, text+image input, tool calls, and reasoning efforts
/// `low`/`medium`/`high`/`xhigh`/`max`. Other MiniMax plan models are
/// deliberately not rows here.
pub const BUILTIN_MODELS: &[BuiltinModel] = &[BuiltinModel {
    id: "MiniMax-M3.1-Flash",
    provider: "minimax-coding-plan",
    name: "MiniMax-M3.1-Flash",
    context_tokens: 1_000_000,
    input_tokens: 1_000_000,
    output_tokens: 524_288,
    image_input: true,
    tool_call: true,
    reasoning_efforts: &["low", "medium", "high", "xhigh", "max"],
    free: true,
}];

/// Look up one exact built-in model id. Unknown ids have no row:
/// capability checks fall back to their legacy family tables rather
/// than guessing from a substring.
pub fn builtin_model(id: &str) -> Option<&'static BuiltinModel> {
    BUILTIN_MODELS.iter().find(|model| model.id == id)
}

#[cfg(test)]
mod tests {
    use super::{builtin_model, BUILTIN_MODELS};

    #[test]
    fn minimax_m31_flash_carries_the_published_metadata() {
        let model = builtin_model("MiniMax-M3.1-Flash").expect("the plan tier is built in");
        assert_eq!(model.provider, "minimax-coding-plan");
        assert_eq!(model.name, "MiniMax-M3.1-Flash");
        assert_eq!(model.context_tokens, 1_000_000);
        assert_eq!(model.input_tokens, 1_000_000);
        assert_eq!(model.output_tokens, 524_288);
        assert!(model.image_input, "the plan tier takes image parts");
        assert!(model.tool_call, "the plan tier takes tool calls");
        assert_eq!(
            model.reasoning_efforts,
            &["low", "medium", "high", "xhigh", "max"]
        );
        assert!(model.free, "every published price is zero");
    }

    #[test]
    fn other_minimax_plan_models_are_not_built_in() {
        assert!(builtin_model("MiniMax-M3").is_none());
        assert!(builtin_model("MiniMax-M3.1-Flash-Preview").is_none());
        assert!(!BUILTIN_MODELS.is_empty(), "the table is not vacuous");
    }
}
