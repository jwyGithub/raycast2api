//! Prepared chat request. Serde omits attachment upload work and local routing metadata.
use super::super::wire::{RaycastMessage, RaycastMidConversation};
use crate::filter::{FilterHit, Scope, ToolAliases};
use serde::Serialize;
use serde_json::Value;

/// Body POSTed to the `chat_completions` endpoint.
///
/// `thread_id`, `message_id`, `buffer_id`, and `current_date` are always set
/// by `build_chat_request` per the backend contract (they are `Option` only so
/// other constructors can leave them out): `thread_id` is derived per
/// conversation (session affinity), `message_id` is derived per user turn
/// (stable across a turn's tool round-trips), and `buffer_id` is minted fresh
/// per request — see the builder for the derivations and the capture they were
/// verified against.
/// The remaining fields are `skip_serializing_if`-guarded, so a plain OpenAI
/// chat request stays minimal and they light up only for richer protocols/think.
#[derive(Debug, Clone, Serialize)]
pub struct RaycastChatRequest {
    pub model: String,
    pub provider: String,
    pub messages: Vec<RaycastMessage>,
    #[serde(skip)]
    pub(crate) filters: crate::filter::Snapshot,
    pub system_instructions: String,
    /// Sampling temperature. The real client never sends it on chat requests
    /// (captures 2026-11-13/20 omit it entirely), so it is `None` unless the
    /// caller explicitly set one — sending a default is a fingerprint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    pub source: String,
    pub locale: String,
    /// Also sent within additional_system_instructions for user preferences.
    #[serde(skip)]
    pub timezone: String,
    pub thread_id: String,
    /// Tool definitions, never empty: alongside the caller's tools the builder
    /// always offers the two web remote tools, and the image remote tools for
    /// image-capable models. Host tools carry the client's call-description
    /// argument. `Value` keeps the door open for forwarding local/remote tool
    /// schemas without a type change.
    pub tools: Vec<Value>,
    /// Always set by `build_chat_request`, though the field stays optional so
    /// other constructors can omit it. In order: the client's
    /// `<user-preferences>` block, the caller's system prompt when there is
    /// one, and — when a host-executed tool is offered — the client's
    /// `<tool_call_descriptions>` instruction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_system_instructions: Option<String>,
    /// `low` | `medium` | `high` — present only for think models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Tool-choice policy (`none`, `required`, or a tool name). Only sent when
    /// the caller explicitly picked a non-default policy — the real client omits
    /// the field whenever its toolChoice preference is unset (capture
    /// 2026-11-25: 8 tools offered, no `tool_choice` on the wire). There is no
    /// `auto` value: an absent field *is* the automatic policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,
    /// Mid-conversation message capabilities, derived from the model's
    /// declared abilities ([`super::ModelAbilities::from_model`]). `None` — the
    /// case for every model that advertises neither ability — omits the
    /// field, as the real client does (capture 2026-12-07: gemini-4-neon).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mid_conversation: Option<RaycastMidConversation>,
    /// UUID identifying the current user turn; stable across that turn's tool
    /// round-trips, rotates on each new user message (derived in the builder).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// UUID scratch buffer id; minted fresh per request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_id: Option<String>,
    /// Full ISO-8601 UTC timestamp of the request, as the client sends it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_date: Option<String>,
    /// 待上传图片（内联字节或远程 URL），不参与序列化。
    /// 选号后按该账号的出口下载远程图片、上传并回填文件 ID。
    #[serde(skip)]
    pub pending_uploads: Vec<PendingUpload>,
    /// 远程图片下载后按目标模型允许的格式校验，不参与上游请求体。
    #[serde(skip)]
    pub image_formats: Vec<String>,
}

impl RaycastChatRequest {
    pub(crate) fn apply_filters(
        &mut self,
    ) -> Result<(Vec<FilterHit>, ToolAliases), crate::error::GatewayError> {
        let Some(filters) = &self.filters else {
            return Ok(Default::default());
        };
        let mut run = filters.run();
        if let Some(instructions) = &mut self.additional_system_instructions {
            run.text(Scope::Instructions, instructions)?;
        }
        let aliases = run.tools(&mut self.tools)?;
        if let Some(choice) = &mut self.tool_choice
            && !matches!(choice.as_str(), "none" | "required")
        {
            run.reference(choice, &aliases)?;
        }
        for message in &mut self.messages {
            for call in &mut message.tool_calls {
                run.reference(&mut call.function.name, &aliases)?;
                run.arguments(&mut call.function.arguments, &aliases)?;
            }
            if let Some(name) = &mut message.name {
                run.reference(name, &aliases)?;
            }
            let scope = match message.role.as_str() {
                "user" => Scope::User,
                "assistant" => Scope::Assistant,
                "tool" => Scope::Tool,
                _ => continue,
            };
            run.text(scope, &mut message.content.text)?;
        }
        Ok((run.finish(), aliases))
    }
}

/// 待上传图片及其目标消息序号；远程 URL 保留到账号选定之后再下载。
#[derive(Debug, Clone)]
pub struct PendingUpload {
    pub message_index: usize,
    pub attachment: crate::core::message::Attachment,
}
