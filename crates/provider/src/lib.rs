//! Provider contracts and the OpenAI-compatible streaming adapter.

mod cost;
mod image_gen;
mod images;
mod json;
mod models;
mod openai;
mod provider;
mod redact;
mod shapes;
mod thinking;

pub use cost::{
    ceiling_cost_micro, cost_estimate_usd_micro, overlay_price, overlay_rates, overlay_window,
    parse_overlay, priced_cost_micro, request_input_token_ceiling, static_rates,
    tariff_overlay_fresh, OverlayRate, OverlayWindow, PricingOverlay, Rates,
    PAID_MESSAGE_OVERHEAD_TOKENS, PAID_REQUEST_OVERHEAD_TOKENS, PAID_TOOL_OVERHEAD_TOKENS,
    PRICING_OVERLAY_VERSION, PRICING_VERSION, TARIFF_OVERLAY_MAX_AGE_SECS,
};
pub use image_gen::{
    image_gen_supported, images_path, parse_response as parse_image_gen_response,
    request_body as image_gen_request_body, GeneratedImage, ImageGenRequest, IMAGE_GEN_FAMILIES,
    MAX_IMAGE_GEN_BYTES,
};
pub use images::{image_supported, IMAGE_MEDIA_TYPES};
pub use json::{esc, parse as parse_json, parse_floats as parse_json_floats, JVal, JsonError};
pub use models::{builtin_model, BuiltinModel, BUILTIN_MODELS};
pub use openai::{
    http_get, http_post_form, parse_models, CredentialKind, HttpResponse, ModelInfo, OpenAiAdapter,
    SseParser, MAX_HEADER_BYTES, MAX_HTTP_BODY_BYTES, MAX_LINE_BYTES, MAX_MODELS_BODY_BYTES,
    MAX_MODELS_LISTED, MAX_RESPONSE_BYTES,
};
pub use provider::{
    CancelFlag, ChatImage, ChatMessage, ChatRequest, ChatRole, Chunk, FinishReason, ProviderConfig,
    ProviderError, ProviderEvent, ToolDef, Usage, WireToolCall, DEFAULT_CONNECT_TIMEOUT,
    DEFAULT_IDLE_TIMEOUT, DEFAULT_POLL_INTERVAL, MAX_IDLE_TIMEOUT, MAX_WIRE_TOOL_ARGUMENT_BYTES,
    MAX_WIRE_TOOL_ID_BYTES, MAX_WIRE_TOOL_NAME_BYTES, UNSET_MODEL,
};
pub use shapes::{
    default_base_url, key_optional, known_providers, shape_for_provider, ApiShape, SseStreamState,
    ANTHROPIC_DEFAULT_MAX_TOKENS,
};
pub use thinking::{effort_name, thinking_supported, ThinkingLevel};
