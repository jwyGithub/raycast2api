//! Interpret capability declarations from the upstream model catalog.
use super::wire::RaycastRawModel;

/// Whether the model advertises server-side image generation
/// (`abilities.image_generation` in the raw model extra from `GET /ai/models`).
///
/// Shape semantics follow the frontend's truthiness tag (`a =>
/// a.image_generation`): presence with a non-false value means capable.
/// Shapes seen in the wild: `true`, `{supported: true}`, `{enabled: true}`,
/// and the catalog's `{model: "gpt-image-1-mini"}` (an object naming the
/// image backend — capable by virtue of existing). An explicit `false` or
/// `{supported: false}` disables.
pub fn model_supports_image_generation(model: &RaycastRawModel) -> bool {
    model
        .extra
        .get("abilities")
        .and_then(|a| a.get("image_generation"))
        .map(|flag| {
            // Bare false / "false"-valued objects disable; anything else
            // present (true, object with model name / supported / enabled)
            // counts as capable.
            if flag == &serde_json::Value::Bool(false) {
                return false;
            }
            if flag.as_bool() == Some(true) {
                return true;
            }
            // Object form: explicit supported/enabled false wins; otherwise
            // presence of the object (e.g. {"model": ...}) means capable.
            ["supported", "enabled"]
                .iter()
                .all(|k| flag.get(k).and_then(|v| v.as_bool()).unwrap_or(true))
        })
        .unwrap_or(false)
}

/// The `mid_conversation` capabilities the real client advertises for this
/// model, or `None` when it sends no such field.
///
/// Mirrors the client exactly (bundle `p6r` → `JAt`, 2.15.1): the value is
/// derived from two abilities keys, each read only as `{supported: true}`.
/// `mid_conversation_tool_changes` implies both; a lone
/// `mid_conversation_system_messages` yields system messages only; models with
/// neither — every Gemini and the older Claude models in the 2026-12-24
/// catalog — get no `mid_conversation` field at all, and BYOK `node-extension`
/// models never do, whatever their abilities say.
pub(super) fn model_mid_conversation(
    model: &RaycastRawModel,
) -> Option<super::wire::RaycastMidConversation> {
    use super::wire::RaycastMidConversation;
    if model.extra.get("provider_brand").and_then(|b| b.as_str()) == Some("node-extension") {
        return None;
    }
    let supports = |key: &str| {
        model
            .extra
            .get("abilities")
            .and_then(|a| a.get(key))
            .and_then(|v| v.get("supported"))
            .and_then(|s| s.as_bool())
            .unwrap_or(false)
    };
    let tool_changes = supports("mid_conversation_tool_changes");
    let system_messages = tool_changes || supports("mid_conversation_system_messages");
    match (system_messages, tool_changes) {
        (true, true) => Some(RaycastMidConversation::Both),
        (true, false) => Some(RaycastMidConversation::SystemMessages),
        (false, _) => None,
    }
}

/// What the selected model can do among the abilities that change the shape
/// of a chat request. Derived from the model catalog by
/// [`ModelAbilities::from_model`]; callers that need to depart from the
/// catalog — the pipeline never offers image tools to a compaction call, the
/// image endpoint always does — adjust the fields after deriving.
///
/// `Default` is "plain chat": no image tools, no `mid_conversation` field.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModelAbilities {
    /// The model supports server-side image generation, so the image
    /// remote tools are offered.
    pub image_generation: bool,
    /// The mid-conversation capabilities the client advertises for the model.
    pub mid_conversation: Option<super::wire::RaycastMidConversation>,
}

impl ModelAbilities {
    /// Read the abilities the catalog declares for `model`.
    pub fn from_model(model: &RaycastRawModel) -> Self {
        Self {
            image_generation: model_supports_image_generation(model),
            mid_conversation: model_mid_conversation(model),
        }
    }
}

pub(crate) fn is_gpt_image_model(name: &str) -> bool {
    name.starts_with("gpt-image-") || name == "chatgpt-image-latest"
}

/// The GPT Image backend explicitly declared by this chat model's tool capability.
pub(crate) fn gpt_image_backend(model: &RaycastRawModel) -> Option<&str> {
    let capability = model.extra.get("abilities")?.get("image_generation")?;
    if !model_supports_image_generation(model) {
        return None;
    }
    capability
        .get("model")?
        .as_str()
        .filter(|name| is_gpt_image_model(name))
}

/// The selected model's accepted image formats (`abilities.vision.formats` in
/// the raw model extra). Empty when the model has no vision support.
pub(crate) fn model_vision_formats(model: &RaycastRawModel) -> Vec<&'static str> {
    use crate::core::attachment::VISION_FORMATS as SUPPORTED;
    let Some(formats) = model.extra.get("abilities").and_then(|a| a.get("vision")) else {
        return Vec::new();
    };
    // Two shapes exist in the wild: `vision: {formats: [...]}` (backend
    // catalog) and `vision: {supported: true}` (BYOK mapping). Treat a bare
    // `supported: true` as accepting every format we know.
    if formats.get("supported").and_then(|s| s.as_bool()) == Some(true) {
        return SUPPORTED.to_vec();
    }
    formats
        .get("formats")
        .and_then(|f| f.as_array())
        .map(|array| {
            array
                .iter()
                .filter_map(|f| f.as_str())
                .filter_map(|f| SUPPORTED.iter().find(|s| s == &&f).copied())
                .collect()
        })
        .unwrap_or_default()
}

/// 从目录中取可选推理强度，以及在选项内有效的默认值。
pub(crate) fn reasoning_effort_declaration(
    model: &RaycastRawModel,
) -> (Option<String>, Vec<String>) {
    let declaration = model
        .extra
        .get("abilities")
        .and_then(|a| a.get("reasoning_effort"));
    let options = declaration
        .and_then(|e| e.get("options"))
        .and_then(|o| o.as_array())
        .map(|options| {
            options
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let default = declaration
        .and_then(|e| e.get("default"))
        .and_then(|d| d.as_str())
        .filter(|d| options.iter().any(|option| option == d))
        .map(str::to_owned);
    (default, options)
}
