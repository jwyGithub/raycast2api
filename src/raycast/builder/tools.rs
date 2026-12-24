use crate::core::tools::{ToolChoice, ToolDef};
use crate::raycast::wire::{TOOL_CALL_DESCRIPTION_ARG, TOOL_CALL_DESCRIPTIONS_INSTRUCTION};
use serde_json::{Value, json};

pub const IMAGE_TOOLS: [&str; 7] = [
    "gpt_image",
    "dalle",
    "stable_diffusion",
    "nano_banana",
    "flux",
    "flux-kontext",
    "nano_banana_lite",
];

pub const IMAGE_ENDPOINTS: &[&str] = &IMAGE_TOOLS;

/// Whether a wire tool object is one of the image-generation remote tools.
pub fn is_image_tool(tool: &serde_json::Value) -> bool {
    tool.get("type").and_then(|t| t.as_str()) == Some("remote_tool")
        && tool
            .get("name")
            .and_then(|n| n.as_str())
            .is_some_and(|name| IMAGE_TOOLS.contains(&name))
}

/// Pin the request to a single image-generation tool (dashboard 生图管理):
/// strip every other image remote tool so the upstream can only use the
/// selected endpoint. Capture-verified: the model picks per declared set —
/// `gpt_image`-only requests always produce the
/// `/gpt-image-2.6-sunburst/...` URL form. Invalid endpoint names keep all
/// tools (fail-open: a typo must not silently disable generation).
pub fn pin_image_tool(tools: &mut Vec<serde_json::Value>, endpoint: &str) {
    let valid = IMAGE_TOOLS.contains(&endpoint);
    if !valid {
        return;
    }
    tools.retain(|tool| {
        !is_image_tool(tool) || tool.get("name").and_then(|n| n.as_str()) == Some(endpoint)
    });
}

/// Remote tools from the built-in `web` extension (`remote_package_web`).
/// The real client has this extension active by default and — on
/// subscription-routed models — always lists them as
/// `{type:'remote_tool', name}` (capture 2026-11-25). The backend executes
/// them inside the stream; `web_search` costs the account ~0.01 credit per
/// call (upstream pricing table `web_search:.01`).
const WEB_REMOTE_TOOLS: [&str; 2] = ["web_search", "search_images"];

/// Render canonical tool definitions into Raycast's `tools[]` JSON.
pub(super) fn build_tools(tools: &[ToolDef], image_generation: bool) -> Vec<Value> {
    let mut wire: Vec<_> = tools
        .iter()
        .map(|tool| match tool {
            ToolDef::Local {
                name,
                description,
                parameters,
            } => json!({
                "type": "local_tool",
                "function": {
                    "name": name,
                    "description": description,
                    "parameters": with_call_description(parameters.clone()),
                }
            }),
            // A freeform tool has no JSON Schema; bridge it as a single
            // `input` string parameter with the grammar in the description.
            ToolDef::Custom {
                name,
                description,
                grammar,
            } => json!({
                "type": "local_tool",
                "function": {
                    "name": name,
                    "description": custom_description(description, grammar),
                    "parameters": with_call_description(json!({
                        "type": "object",
                        "properties": { "input": { "type": "string" } },
                        "required": ["input"],
                        "additionalProperties": false,
                    })),
                }
            }),
            ToolDef::Remote { name } => json!({
                "type": "remote_tool",
                "name": name,
            }),
        })
        .collect();
    let offered = |name: &str| {
        tools
            .iter()
            .any(|tool| tool.name().eq_ignore_ascii_case(name))
    };
    for name in WEB_REMOTE_TOOLS {
        if !offered(name) {
            wire.push(json!({"type": "remote_tool", "name": name}));
        }
    }
    // A caller-supplied primary tool overrides automatic image tool injection.
    if image_generation && !offered(IMAGE_TOOLS[0]) {
        for name in IMAGE_TOOLS {
            if !offered(name) {
                wire.push(json!({"type": "remote_tool", "name": name}));
            }
        }
    }
    wire
}

/// Prepare a host-executed tool's parameter schema the way the real client
/// does before it reaches the wire (bundle `X5i`, 2.15.1 — all 70 local tools
/// in the 2026-12-07 captures went through it):
///
/// - the top-level `$schema` key is dropped (the client never sends one);
/// - the schema is pinned to `type: "object"`;
/// - [`TOOL_CALL_DESCRIPTION_ARG`] is added to `properties` and `required`.
///
/// A schema whose `type` is set to something other than `object` is returned
/// untouched, exactly as in the client. Everything else — `additionalProperties`,
/// nested keywords, unknown keys — is kept; the client's later transport
/// clean-up only rewrites a handful of Google-specific keywords.
pub(super) fn with_call_description(mut parameters: Value) -> Value {
    let Some(object) = parameters.as_object_mut() else {
        return parameters;
    };
    if object
        .get("type")
        .is_some_and(|kind| kind != &Value::String("object".into()))
    {
        return parameters;
    }
    // A non-object `properties` / non-array `required` is replaced by an
    // empty one, just as the client does.
    let mut properties = match object.remove("properties") {
        Some(Value::Object(properties)) => properties,
        _ => serde_json::Map::new(),
    };
    let mut required: Vec<String> = match object.get("required") {
        Some(Value::Array(required)) => required
            .iter()
            .filter_map(|entry| entry.as_str().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    properties.insert(
        TOOL_CALL_DESCRIPTION_ARG.into(),
        json!({
            "type": "string",
            "description": "Summary of this call for the user; see <tool_call_descriptions>."
        }),
    );
    if !required
        .iter()
        .any(|name| name == TOOL_CALL_DESCRIPTION_ARG)
    {
        required.push(TOOL_CALL_DESCRIPTION_ARG.into());
    }

    object.remove("$schema");
    object.insert("type".into(), Value::String("object".into()));
    object.insert("properties".into(), Value::Object(properties));
    object.insert("required".into(), json!(required));
    parameters
}

/// Whether the wire tool list carries a host-executed tool (`local_tool`).
/// Provider-executed remote tools do not count. The client appends
/// [`TOOL_CALL_DESCRIPTIONS_INSTRUCTION`] to the system instructions in
/// exactly this case: its test is "is the model tool catalog non-empty"
/// (`hasHostExecutedTools: t.size > 0`, bundle), which does not depend on
/// whether [`with_call_description`] actually changed the tool's schema.
pub(super) fn has_host_executed_tools(tools: &[Value]) -> bool {
    tools
        .iter()
        .any(|tool| tool.get("type").and_then(Value::as_str) == Some("local_tool"))
}

/// A freeform tool's description with its input grammar appended, so the
/// model sees how to format the `input` string.
fn custom_description(description: &Option<String>, grammar: &str) -> String {
    match description {
        Some(d) if !d.is_empty() => format!("{d}\n\nInput grammar:\n{grammar}"),
        _ => format!("Input grammar:\n{grammar}"),
    }
}

/// The Raycast wire value for an explicit tool-choice policy.
///
/// "Auto" has no entry: on the Raycast wire an automatic policy is the
/// *absence* of `tool_choice` (bundle request builder:
/// `o.toolChoice === void 0 ? {} : {tool_choice}`), so the canonical policy
/// never represents it — see [`crate::core::tools::ToolChoice`].
pub(super) fn tool_choice_wire(choice: &ToolChoice) -> String {
    match choice {
        ToolChoice::None => "none".to_string(),
        ToolChoice::Required => "required".to_string(),
        ToolChoice::Named(name) => name.clone(),
    }
}

/// Append the client's tool-call-description instruction to the system
/// instructions, as the trailing block (the client builds its addendum as
/// `system + "\n\n" + suffix`, bundle `g6t`).
pub(super) fn append_call_descriptions(instructions: Option<String>) -> Option<String> {
    match instructions {
        Some(existing) if !existing.trim().is_empty() => Some(format!(
            "{existing}\n\n{TOOL_CALL_DESCRIPTIONS_INSTRUCTION}"
        )),
        _ => Some(TOOL_CALL_DESCRIPTIONS_INSTRUCTION.to_string()),
    }
}
