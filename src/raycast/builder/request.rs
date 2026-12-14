//! Prepared chat request. Serde omits attachment upload work and local routing metadata.
use super::super::wire::{RaycastMessage, RaycastMidConversation};
use serde::Serialize;
use serde_json::Value;

/// Body POSTed to the `chat_completions` endpoint.
///
/// `thread_id`, `message_id`, `buffer_id`, and `current_date` are always
/// populated per the backend contract: `thread_id` is derived per conversation
/// (session affinity), `message_id` is derived per user turn (stable across a
/// turn's tool round-trips), and `buffer_id` is minted fresh per request — see
/// the builder for the derivations and the capture they were verified against.
/// The remaining fields are `skip_serializing_if`-guarded, so a plain OpenAI
/// chat request stays minimal and they light up only for richer protocols/think.
#[derive(Debug, Clone, Serialize)]
pub struct RaycastChatRequest {
    pub model: String,
    pub provider: String,
    pub messages: Vec<RaycastMessage>,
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
    /// Tool definitions; empty for plain chat. `Value` keeps the door open for
    /// forwarding local/remote tool schemas without a type change.
    pub tools: Vec<Value>,
    /// Appended system prompt (memory/skills). Omitted when unused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_system_instructions: Option<String>,
    /// `low` | `medium` | `high` — present only for think models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Tool-choice policy (`auto`, `none`, ...). Only sent when the caller
    /// explicitly picked one — the real client omits the field whenever its
    /// toolChoice preference is unset (capture 2026-11-25: 8 tools offered,
    /// no `tool_choice` on the wire).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,
    /// Mid-conversation message capabilities. The real client sends
    /// `{system_messages:true, tool_changes:true}` on chat requests whose
    /// model supports both (capture 2026-11-25). Absent when unset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mid_conversation: Option<RaycastMidConversation>,
    /// UUID identifying the current user turn; stable across that turn's tool
    /// round-trips, rotates on each new user message (derived in the builder).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// UUID scratch buffer id; minted fresh per request.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_id: Option<String>,
    /// `YYYY-MM-DD` the client believes it is. Omitted when unset.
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

/// 待上传图片及其目标消息序号；远程 URL 保留到账号选定之后再下载。
#[derive(Debug, Clone)]
pub struct PendingUpload {
    pub message_index: usize,
    pub attachment: crate::core::message::Attachment,
}
