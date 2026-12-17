use crate::core::tools::{ToolChoice, ToolDef};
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
                    "parameters": parameters,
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
                    "parameters": {
                        "type": "object",
                        "properties": { "input": { "type": "string" } },
                        "required": ["input"],
                        "additionalProperties": false,
                    },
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

/// A freeform tool's description with its input grammar appended, so the
/// model sees how to format the `input` string.
fn custom_description(description: &Option<String>, grammar: &str) -> String {
    match description {
        Some(d) if !d.is_empty() => format!("{d}\n\nInput grammar:\n{grammar}"),
        _ => format!("Input grammar:\n{grammar}"),
    }
}

/// The Raycast wire value for a tool-choice policy.
pub(super) fn tool_choice_wire(choice: &ToolChoice) -> String {
    match choice {
        ToolChoice::Auto => "auto".to_string(),
        ToolChoice::None => "none".to_string(),
        ToolChoice::Required => "required".to_string(),
        ToolChoice::Named(name) => name.clone(),
    }
}
