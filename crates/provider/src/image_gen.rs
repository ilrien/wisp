//! Image generation: one OpenAI-compatible `/images/generations`
//! exchange, base64 back.
//!
//! The image-side counterpart of the chat matrix, in the style of
//! Pi's `ImagesModels`: the provider returns base64 text and the
//! CLI decodes and stores bytes. Only the OpenAI shape speaks this
//! endpoint (Pi's one known image API is `openrouter-images`, the
//! same wire shape), and only a static family table of image
//! models is admitted — exact ids and family prefixes, never
//! loose substrings, in the style of [`crate::images`]. A chat
//! model or a non-OpenAI shape refuses before any byte is sent:
//! billing a generation the endpoint cannot run is worse than no
//! picture. `url` payloads refuse too: the exchange is one
//! request and one body, never a fetch the operator did not ask
//! for.

use crate::json::{esc, parse as parse_json, JVal};
use crate::provider::ProviderError;
use crate::shapes::ApiShape;

/// Response body ceiling: base64 inflates bytes by a third, so a
/// one-megapixel PNG still fits with room to spare.
pub const MAX_IMAGE_GEN_BYTES: usize = 8 << 20;
/// Prompt ceiling: generation prompts are sentences, not documents.
pub const MAX_IMAGE_GEN_PROMPT_BYTES: usize = 8 << 10;
/// Model id bound, shared with the chat path's per-shape checks.
pub const MAX_IMAGE_GEN_MODEL_BYTES: usize = 128;

/// Image-model families, exact ids and `family-`/`family.` prefixes.
/// Anything else is a chat model wearing the wrong command.
pub const IMAGE_GEN_FAMILIES: &[&str] = &["gpt-image", "dall-e"];

/// Whether the model generates images on this shape. OpenAI
/// endpoints only: Anthropic and Gemini have no image-generation
/// endpoint in v0, so they refuse rather than 404 a billed call.
pub fn image_gen_supported(shape: ApiShape, model: &str) -> bool {
    if shape != ApiShape::OpenAi {
        return false;
    }
    let lower = model.to_lowercase();
    IMAGE_GEN_FAMILIES.iter().any(|family| {
        lower == *family
            || lower.starts_with(&format!("{family}-"))
            || lower.starts_with(&format!("{family}."))
    })
}

/// One image-generation request: the model and the prompt. The
/// count is fixed at one and the format at base64: the CLI stores
/// one file per generation, and the wire carries text, not URLs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageGenRequest {
    /// Image model id, e.g. `gpt-image-1`.
    pub model: String,
    /// The prompt, UTF-8 text.
    pub prompt: String,
}

/// One generated image, still base64 text: the CLI decodes it
/// (via `eve_core`'s decoder) and stores the bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedImage {
    /// Always `image/png`: the endpoint's base64 payloads are PNGs.
    pub media_type: String,
    /// The file's bytes as standard base64 (`=` padded).
    pub data_base64: String,
}

/// The generations path under a prefix: `{prefix}/images/generations`.
pub fn images_path(prefix: &str) -> String {
    format!("{prefix}/images/generations")
}

/// Builds the request body, or refuses an out-of-range model or
/// prompt before the transport is touched.
pub fn request_body(request: &ImageGenRequest) -> Result<String, ProviderError> {
    if request.model.is_empty() || request.model.len() > MAX_IMAGE_GEN_MODEL_BYTES {
        return Err(ProviderError::Transport(format!(
            "image model id out of range (1..={} bytes)",
            MAX_IMAGE_GEN_MODEL_BYTES
        )));
    }
    if request.prompt.is_empty() || request.prompt.len() > MAX_IMAGE_GEN_PROMPT_BYTES {
        return Err(ProviderError::Transport(format!(
            "image prompt out of range (1..={} bytes)",
            MAX_IMAGE_GEN_PROMPT_BYTES
        )));
    }
    Ok(format!(
        "{{\"model\":{},\"prompt\":{},\"n\":1,\"response_format\":{{\"type\":\"b64_json\"}}}}",
        esc(&request.model),
        esc(&request.prompt),
    ))
}

/// Parses an images document (`{"data": [{"b64_json": …}]}`) into
/// payloads. A `url` entry refuses: this exchange never fetches.
/// An empty `data` array refuses: zero images is not a success.
pub fn parse_response(body: &[u8]) -> Result<Vec<GeneratedImage>, ProviderError> {
    let doc = parse_json(body).map_err(|error| {
        ProviderError::Protocol(format!("images document is not JSON: {error:?}"))
    })?;
    let data = doc.get("data").and_then(|data| match data {
        JVal::Arr(items) => Some(items),
        _ => None,
    });
    let Some(items) = data else {
        return Err(ProviderError::Protocol(
            "images document has no data array".to_string(),
        ));
    };
    if items.is_empty() {
        return Err(ProviderError::Protocol(
            "images document has an empty data array".to_string(),
        ));
    }
    let mut images = Vec::with_capacity(items.len());
    for item in items {
        if item.get("url").is_some() {
            return Err(ProviderError::Protocol(
                "images document carries url payloads, which this client never fetches".to_string(),
            ));
        }
        let payload = item.get("b64_json").and_then(|value| match value {
            JVal::Str(text) => Some(text),
            _ => None,
        });
        let Some(payload) = payload else {
            return Err(ProviderError::Protocol(
                "images entry has no b64_json payload".to_string(),
            ));
        };
        if !crate::images::is_base64_text(payload) {
            return Err(ProviderError::Protocol(
                "images entry payload is not base64 text".to_string(),
            ));
        }
        images.push(GeneratedImage {
            media_type: "image/png".to_string(),
            data_base64: payload.clone(),
        });
    }
    Ok(images)
}
