//! Component ③ — the **Canonical Request**.
//!
//! Every inbound adapter (②) normalizes its protocol's request into this one
//! type, so the Raycast builder (④) has a single shape to consume. It carries
//! the source [`Protocol`] and the `stream` flag, which together decide how the
//! response is serialized on the way out (⑤): *from whichever path it came in,
//! it goes back out in that path's protocol*.

use super::message::Message;
use super::protocol::Protocol;
use super::tools::{ToolChoice, ToolDef};

/// Requested reasoning depth for "think" models (maps to Raycast
/// `reasoning_effort`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    /// Claude Code's "Extra" effort level (`xhigh`): the real Raycast client
    /// sends this string too (captured with `reasoning_effort: "xhigh"`), so
    /// it passes through as-is rather than being clamped to `high`.
    XHigh,
}

impl ReasoningEffort {
    /// The Raycast wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::XHigh => "xhigh",
        }
    }
}

/// The unified internal request. Protocol-agnostic; the only Raycast-specific
/// translation happens later, in the builder (④).
#[derive(Debug, Clone)]
pub struct CanonicalRequest {
    /// Which client protocol this arrived on (decides outbound serialization).
    pub protocol: Protocol,
    /// Whether the client asked for a streaming response.
    pub stream: bool,
    /// Chat Completions opt-in trailing usage chunk.
    pub include_usage: bool,
    /// Client-facing model id; resolved to a Raycast `model` + `provider` later.
    pub model: String,
    /// Catalog id pinned at admission when the client used a model alias.
    pub resolved_model: Option<String>,
    /// 本次请求及其派生请求共用的过滤规则，不进入协议正文。
    pub(crate) filters: crate::filter::Snapshot,
    /// System / developer instructions, if any.
    pub system: Option<String>,
    /// Conversation history in order.
    pub messages: Vec<Message>,
    /// Sampling temperature, if the client set one.
    pub temperature: Option<f64>,
    /// Output token cap, if the client set one.
    pub max_tokens: Option<u32>,
    /// Tool definitions available to the model.
    pub tools: Vec<ToolDef>,
    /// Tool-choice policy, if the client set one.
    pub tool_choice: Option<ToolChoice>,
    /// Reasoning depth when the client requested a "think" completion.
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Original client signals, retained separately from normalized upstream effort.
    pub requested_effort: Option<String>,
    pub requested_thinking: Option<serde_json::Value>,
    /// The client asked for server-side tool-use classification (Claude Code
    /// auto mode's `safeguards` field). The gateway cannot classify, but the
    /// outbound adapter must still acknowledge: it answers `unsupported`
    /// so the client falls back to its local classifier.
    pub server_safety_check: bool,
    /// Responses `compaction_trigger` input item (Codex `responses_compaction_v2`):
    /// the client wants a single `compaction` output item, not an inference.
    pub compaction_trigger: bool,
}

impl CanonicalRequest {
    /// Start a request for `protocol` with the given model, all optional fields
    /// empty. Adapters fill in the rest.
    pub fn new(protocol: Protocol, model: impl Into<String>) -> Self {
        Self {
            protocol,
            stream: false,
            include_usage: false,
            model: model.into(),
            resolved_model: None,
            filters: None,
            system: None,
            messages: Vec::new(),
            temperature: None,
            max_tokens: None,
            tools: Vec::new(),
            tool_choice: None,
            reasoning_effort: None,
            requested_effort: None,
            requested_thinking: None,
            server_safety_check: false,
            compaction_trigger: false,
        }
    }
}
