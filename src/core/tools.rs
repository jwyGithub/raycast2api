//! Canonical tool definitions and tool-choice policy.
//!
//! Inbound adapters (②) normalize each protocol's tool schema into these types;
//! the Raycast builder (④) renders them into Raycast's `tools[]` shape
//! (`local_tool` with a JSON Schema, or `remote_tool` by name). The builder
//! may also *synthesize* remote_tool entries the client never sent (the web
//! and image tools), and rewrites each local tool's schema to match the
//! client's wire form, so canonical tools are not the complete wire tool set.

use serde_json::Value;

/// A tool the model may call.
#[derive(Debug, Clone, serde::Serialize)]
pub enum ToolDef {
    /// A locally-executed tool with a full JSON Schema for its parameters.
    Local {
        name: String,
        description: Option<String>,
        /// JSON Schema for the tool's parameters, as the client sent it. On the wire
        /// the builder rewrites it: the top-level `$schema` key is dropped and the
        /// client's call-description argument is added — unless `type` is set to
        /// something other than `"object"`, in which case it goes out untouched
        /// and gets no such argument (see `raycast::builder`).
        parameters: Value,
    },
    /// A locally-executed freeform tool (codex's `exec`): the model supplies
    /// raw text (JavaScript source) rather than JSON arguments. Bridged over
    /// the upstream as a single `input` string parameter, and back to the
    /// client as a `custom_tool_call` item.
    Custom {
        name: String,
        description: Option<String>,
        /// The tool's free-text input grammar, folded into the description.
        grammar: String,
    },
    /// A backend-provided tool referenced by name only (e.g. `web_search`).
    Remote { name: String },
}

impl ToolDef {
    /// The tool's name, across all three kinds.
    pub fn name(&self) -> &str {
        match self {
            ToolDef::Local { name, .. }
            | ToolDef::Custom { name, .. }
            | ToolDef::Remote { name } => name,
        }
    }
}

/// An explicit tool-choice policy the caller asked for.
///
/// There is deliberately no "auto" variant: on the Raycast wire an automatic
/// policy is the *absence* of the `tool_choice` field (the real client sends
/// the field only when a non-default choice is configured, captures
/// 2026-11-25 and 2026-12-07), so inbound adapters map their protocol's
/// `auto` to `None`. Forwarding it would add a field the real client never
/// sends.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum ToolChoice {
    /// Model must not call a tool.
    None,
    /// Model must call some tool.
    Required,
    /// Model must call the named tool.
    Named(String),
}
