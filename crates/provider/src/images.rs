//! Image parts: which models take them, in which media types.
//!
//! Wisp has no per-model capability registry, so support is a static
//! family table in the style of the thinking table — exact ids and
//! family prefixes, never loose substrings, because a false
//! positive here is a provider 400, not a wrong number. Unknown
//! models refuse: admitting an image to a model that cannot see it
//! would bill bytes the model never read. Contributed providers
//! are out of scope: the provider protocol is frozen, so the
//! neutral request carries no image field and the session refuses
//! image mentions on plugin sources (post-v0 work, with the other
//! neutral-request extensions).

use crate::{builtin_model, shapes::ApiShape};

/// Media types the wire builders accept, and the only ones the CLI
/// attaches. Every shape takes all four; a fifth would need
/// per-shape conformance before it joins this list.
pub const IMAGE_MEDIA_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];

/// Whether the model takes image parts on this shape. Exact ids
/// and family prefixes only: `gpt-4o-mini` rides the `gpt-4o`
/// family, while bare `gpt-4` — a text-only id — refuses.
pub fn image_supported(shape: ApiShape, model: &str) -> bool {
    if let Some(builtin) = builtin_model(model) {
        return builtin.image_input && matches!(shape, ApiShape::OpenAi | ApiShape::Anthropic);
    }
    const OPENAI_FAMILIES: &[&str] = &[
        "o1",
        "o3",
        "o4",
        "gpt-4o",
        "gpt-4.1",
        "gpt-4-turbo",
        "gpt-4-vision",
        "gpt-5",
    ];
    const ANTHROPIC_FAMILIES: &[&str] = &[
        "claude-3",
        "claude-sonnet-4",
        "claude-opus-4",
        "claude-haiku-4",
    ];
    const GEMINI_FAMILIES: &[&str] = &["gemini-1.5", "gemini-2.0", "gemini-2.5"];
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

/// Whether the string is standard base64 text: the 64-letter
/// alphabet plus `=` padding, nothing else. The shapes embed image
/// payloads verbatim, so a caller bug that ships binary here would
/// corrupt the request body past any provider's diagnosis — caught
/// here instead, before any byte is sent.
pub fn is_base64_text(data: &str) -> bool {
    !data.is_empty()
        && data.bytes().all(
            |byte| matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' | b'='),
        )
}
