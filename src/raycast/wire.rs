//! Wire types for the Raycast backend — the exact JSON shapes sent to, and
//! received from, `POST /api/v1/ai/chat_completions`.
//!
//! Field shapes are confirmed against real captured traffic in
//! `charles/think_tools.har` and documented in
//! `doc/raycast-backend-protocol.md`: chat messages nest their body under
//! `content.text` (never a bare string), the request uses `system_instructions`
//! (plural), and the response is *always* an SSE stream whose payloads carry
//! `reasoning` / `text` deltas, whole `tool_calls`, `usage`, and a
//! `thought_signature` tucked inside `extra_content.<provider>`.
//!
//! Only the [builder](super::builder) writes the request types and only the
//! [parser](super::parser) reads the response types. The builder also owns the
//! tool-call-description constants defined here; the parser shares one of them,
//! the argument it strips from tool calls before they leave the gateway. Every
//! other layer stays ignorant of Raycast's wire format.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

// --- Request ------------------------------------------------------------

/// A single message in a Raycast chat request.
///
/// `content` is always the object `{ "text": ... }`. `tool_calls`, `name`,
/// `tool_call_id`, and `extra_content` only appear on the message kinds that
/// need them (assistant tool calls, tool results, think signatures) and are
/// omitted otherwise so a plain text request serializes exactly as before.
#[derive(Debug, Clone, Serialize)]
pub struct RaycastMessage {
    pub role: String,
    pub content: RaycastMessageContent,
    /// Assistant tool calls (OpenAI-nested form). Omitted when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<RaycastRequestToolCall>,
    /// Tool name, present only on `role: "tool"` result messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Id of the call being answered, present only on tool result messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Carries `{ "<provider>": { "thought_signature": ... } }` on assistant
    /// turns that replay a think signature. Omitted otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_content: Option<Value>,
}

impl RaycastMessage {
    /// A plain `{role, content:{text}}` message with no tool/think metadata.
    pub fn text(role: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: RaycastMessageContent {
                text: text.into(),
                attachments: None,
            },
            tool_calls: Vec::new(),
            name: None,
            tool_call_id: None,
            extra_content: None,
        }
    }

    /// Whether this message already carries uploaded attachment references on
    /// the wire (populated after account selection from `pending_uploads`).
    pub fn has_attachments(&self) -> bool {
        self.content.attachments.is_some()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RaycastMessageContent {
    pub text: String,
    /// Uploaded attachment references (`{id, type:"file"}`). Starts as `None`
    /// from the builder (pending uploads live on `RaycastChatRequest::pending_uploads`);
    /// the dispatcher / image generator fills in uploaded file ids after account
    /// selection, or leaves it `None` when no attachments succeed. Absent on
    /// text-only requests, keeping those byte-identical to the pre-image wire.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<RaycastAttachment>>,
}

/// An uploaded-attachment reference on the wire — exactly the two fields the
/// real client sends (`w$t` maps each local attachment to `{id, type}` and
/// image attachments carry `type: "file"`, per the upstream zod schema
/// `OTt`: `{id, type: z('file'), displayName?, contentType?, imageSize?}`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaycastAttachment {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
}

impl RaycastAttachment {
    /// An image reference.
    pub fn image(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: "file",
        }
    }
}

/// Assistant tool call as written back into a *request* `messages[].tool_calls`
/// — the OpenAI-nested form where `arguments` is a JSON **string**.
#[derive(Debug, Clone, Serialize)]
pub struct RaycastRequestToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub function: RaycastRequestToolFunction,
}

#[derive(Debug, Clone, Serialize)]
pub struct RaycastRequestToolFunction {
    pub name: String,
    pub arguments: String,
}

impl RaycastRequestToolCall {
    /// Build a `type: "function"` tool call from a canonical call.
    pub fn function(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: "function",
            function: RaycastRequestToolFunction {
                name: name.into(),
                arguments: arguments.into(),
            },
        }
    }
}

pub use super::builder::{PendingUpload, RaycastChatRequest};

/// Mid-conversation capabilities advertised to the backend
/// (`mid_conversation` request field).
///
/// The client emits the field only for a model that advertises at least one of
/// the two abilities, in two shapes (bundle `p6r` → `JAt` → request builder,
/// 2.15.1): both supported → `{system_messages:true, tool_changes:true}`;
/// system messages only → `{system_messages:true}`, with no `tool_changes` key
/// (the client leaves it `undefined`). A model with neither ability gets no
/// `mid_conversation` field at all — that is `None`, not a variant here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaycastMidConversation {
    /// The model accepts system messages between turns.
    SystemMessages,
    /// The model also accepts tool-addition notices mid-conversation.
    Both,
}

impl Serialize for RaycastMidConversation {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let tool_changes = matches!(self, Self::Both);
        let mut state =
            serializer.serialize_struct("RaycastMidConversation", 1 + usize::from(tool_changes))?;
        state.serialize_field("system_messages", &true)?;
        if tool_changes {
            state.serialize_field("tool_changes", &true)?;
        }
        state.end()
    }
}

/// The per-call summary argument the real client adds to every host-executed
/// tool's schema (bundle `X5i`, constant `Gg`). The model is asked — via
/// [`TOOL_CALL_DESCRIPTIONS_INSTRUCTION`] — to fill it with a short
/// user-facing description of the call. A rough estimate, not measured, puts
/// that at 50–100 output tokens per host tool call. The client strips the
/// argument before the tool runs (`TOt`) and puts it back when it replays the
/// call on a later turn; the gateway strips it too (see the upstream parser)
/// but, being stateless, cannot put it back on replay.
pub const TOOL_CALL_DESCRIPTION_ARG: &str = "__raycast_tool_call_description";

/// The instruction block the client appends to `additional_system_instructions`
/// whenever the request carries a host-executed tool (bundle constant `yta`,
/// selected by `vta`; text verified against the 2026-12-07 captures).
pub const TOOL_CALL_DESCRIPTIONS_INSTRUCTION: &str = r#"<tool_call_descriptions>
When a tool takes a __raycast_tool_call_description argument, fill it with a compact Markdown explanation of this specific call, phrased as the action the user is approving, in the imperative mood with base-form verbs rather than third-person documentation phrasing.
- For multi-step or consequential actions, write two or three sentences totaling 300–400 characters: the concrete operation, targets and destination; important behavior and effects, including reads, writes, deletion, replacement, downloads, network access, or external changes; and why it advances the user's request. A genuinely simple action may use one shorter sentence.
- Summarize instead of merely restating the tool name or raw arguments. Use inline code for commands, paths, identifiers, and other code-like values. Never exceed 400 characters.
- State only facts; do not mention approval, permission, confirmation, authorization, policies, or risk classifications, and do not address the user.
</tool_call_descriptions>"#;

// --- Response (SSE) -----------------------------------------------------

/// One SSE `data:` payload from the chat stream.
///
/// Every field is optional because a single stream mixes notifications, ping
/// keep-alives, reasoning deltas, text deltas, and a terminating usage/finish
/// event. `notification_type` lets the parser cheaply recognize and drop the
/// non-content events. Unknown fields (costs, `status_page_url`, ...) are
/// ignored.
#[derive(Debug, Default, Deserialize)]
pub struct RaycastSseData {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub finish_reason: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<RaycastSseToolCall>,
    #[serde(default)]
    pub usage: Option<RaycastUsage>,
    #[serde(default)]
    pub extra_content: Option<Value>,
    /// Set on `provider_status` / `ping` notification events (content events
    /// omit it), so the parser can skip them without misreading a delta.
    #[serde(default)]
    pub notification_type: Option<String>,
    /// Human-readable context supplied by notification events.
    #[serde(default)]
    pub notification: Option<String>,
    /// Set when the upstream rejects the request inside the 200 SSE stream
    /// (usage limit, model unavailable, ...): `{ "error": { ... } }`. The
    /// parser surfaces it as [`CanonicalEvent::Error`](crate::core::event::CanonicalEvent::Error) instead of dropping it.
    #[serde(default)]
    pub error: Option<RaycastSseError>,
    /// Stream-complete sentinel (`{"complete":true}`): the upstream's normal
    /// end-of-stream marker on tool-heavy turns (image generation ends this
    /// way instead of a finish_reason payload). The parser uses it to emit a
    /// synthetic Finish so the stream layer doesn't misread a clean end as a
    /// truncation.
    #[serde(default)]
    pub complete: Option<bool>,
    /// URL of a generated image, set on the payload that completes an image
    /// generation (reverse-engineered: the `image` chunk field the client's
    /// parser reads for `{type:'image-generation-complete'}`).
    #[serde(default)]
    pub image: Option<String>,
    /// Image generation parameters carried by the `generating_image`
    /// notification (`image_size` like "512x512", `image_count`).
    #[serde(default)]
    pub image_size: Option<String>,
    #[serde(default)]
    pub image_count: Option<u32>,
    /// Web-search citations delivered alongside (or right after) a server-side
    /// `web_search` remote tool call: `{title, url, images, summary}[...]`.
    /// The payload carries the full list per search. `None` means the field
    /// was absent, while `Some([])` still records that a search payload arrived.
    #[serde(default)]
    pub references: Option<Vec<RaycastReference>>,
    /// Set on the `tool_completed` notification: the tool result as a JSON
    /// **string** (for `web_search`, a colon-keyed references array —
    /// `[{":title":..., ":url":..., ":images":[], ":summary":...}]`). The real
    /// client stores this verbatim and replays it as the `role:"tool"`
    /// message's `content.text` on the next turn (captured in
    /// `charles/extracted_sonnet/8-req.json`).
    #[serde(default)]
    pub content: Option<String>,
}

/// One upstream web-search citation (`references[]` entry): the page the
/// server-side search consulted, with an optional content excerpt.
#[derive(Debug, Clone, Deserialize)]
pub struct RaycastReference {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
}

/// 一个完整 SSE `data:` payload 的顶层 JSON,供[流探测](super::peek)在换号
/// 决策时偷看首 payload 用;只关心 `error` 字段,其余忽略。
#[derive(Debug, Deserialize)]
pub struct RaycastSsePayload {
    #[serde(default)]
    pub error: Option<RaycastSseError>,
}

/// The error object embedded in an in-stream rejection payload. Only `message`
/// is guaranteed; the rest mirror Raycast's richer fields when present.
#[derive(Debug, Clone, Deserialize)]
pub struct RaycastSseError {
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub subcode: Option<String>,
    /// Raycast's own HTTP mapping (e.g. 429 for usage limits); 0 when absent.
    #[serde(default)]
    pub http_status: u16,
    /// Seconds to wait before retrying, when the upstream says so.
    #[serde(default)]
    pub retry_after: Option<u64>,
}

impl RaycastSseError {
    /// 是否为限额/额度类临时错误(冷却换号只对这类生效)。优先用结构化的
    /// `category`/`code` 判断,样本:`category: "usage_limit"`、
    /// `code: "usage_limit_reached"`。
    pub fn is_usage_limit(&self) -> bool {
        self.http_status == 429
            || self.category.as_deref() == Some("usage_limit")
            || self
                .code
                .as_deref()
                .is_some_and(|c| c.contains("usage_limit") || c.contains("rate_limit"))
    }

    /// 是否为账号被风控封禁类错误:token 本身有效但账号已被上游标记,
    /// 重试无意义,必须摘号。真实样本:http_status=403,
    /// subcode="account_unavailable", message="Account flagged for suspicious
    /// activity, please contact support."
    pub fn is_flagged(&self) -> bool {
        self.subcode.as_deref() == Some("account_unavailable")
            || self
                .message
                .as_deref()
                .is_some_and(|m| m.to_lowercase().contains("flagged for suspicious"))
    }

    /// 是否为订阅缺失类错误:账号没有(或已失去)Raycast Pro,AI 不可用。
    /// 与风控同语义:token 有效但账号用不了 AI,换号重试,本账号摘除。
    /// 真实样本:http_status=402, message="A Raycast Pro subscription is
    /// required to use Raycast AI. Open Settings → Account to subscribe and
    /// continue."
    pub fn is_subscription_required(&self) -> bool {
        self.http_status == 402
            || self
                .message
                .as_deref()
                .is_some_and(|m| m.to_lowercase().contains("subscription is required"))
    }

    /// 是否为上游内容安全策略拦截(`content_policy_blocked`):请求内容本身
    /// 触发了上游 AI 提供商的安全策略,换账号/重试都无效(上游标注
    /// `retryable:false`)。真实样本:code="content_policy_blocked",
    /// subcode="refusal_blocked", message="Your request was blocked by the AI
    /// provider's safety policy. Please rephrase your message and try again."
    ///
    /// 网关用它给客户端错误附加排查提示:这不是账号或网关故障,是请求文本
    /// 里有触发词,改写措辞才是正解。
    pub fn is_content_policy_blocked(&self) -> bool {
        self.code.as_deref() == Some("content_policy_blocked")
            || self.subcode.as_deref() == Some("refusal_blocked")
            || self
                .message
                .as_deref()
                .is_some_and(|m| m.contains("blocked by the AI provider's safety policy"))
    }

    /// 是否为邮箱未确认类错误:账号 token 有效但 AI 不可用,需用户去邮箱
    /// 点确认链接。冷却 24h 而非摘号 —— 确认后刷新任务会恢复可用。
    /// 真实样本:http_status=403, message="Please confirm your email address
    /// to use AI. ..."
    pub fn is_unconfirmed(&self) -> bool {
        self.http_status == 403
            && self
                .message
                .as_deref()
                .is_some_and(|m| m.to_lowercase().contains("confirm your email"))
    }
}

/// Tool call as delivered in the *stream* — the flat `{name, arguments, id}`
/// form (note: different from the nested request form above).
#[derive(Debug, Clone, Deserialize)]
pub struct RaycastSseToolCall {
    pub id: String,
    pub name: String,
    /// A JSON **string** of the arguments, kept verbatim.
    pub arguments: String,
}

/// Token counts only. The stream reads input_cost from the raw usage object.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct RaycastUsage {
    #[serde(default)]
    pub input_tokens: u32,
    #[serde(default)]
    pub output_tokens: u32,
    #[serde(default)]
    pub cached_tokens: u32,
}

impl RaycastSseData {
    /// Extract the provider-agnostic `thought_signature`, wherever it is nested
    /// (`extra_content.anthropic.thought_signature` or `...openai...`).
    pub fn thought_signature(&self) -> Option<String> {
        let extra = self.extra_content.as_ref()?;
        let obj = extra.as_object()?;
        obj.values()
            .find_map(|v| v.get("thought_signature"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }
}

// --- Models -------------------------------------------------------------

/// A raw model entry from `GET /models`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaycastRawModel {
    pub id: String,
    pub model: String,
    pub provider: String,
    #[serde(default)]
    pub requires_better_ai: bool,
    #[serde(default)]
    pub availability: Option<String>,
    /// 未声明的上游字段(name/description/pricing/abilities 等)原样保留,
    /// 以便 `/v1/models` 透传给客户端。
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Top-level shape of the `GET /models` response.
#[derive(Debug, Deserialize)]
pub struct RaycastModelsResponse {
    pub models: Vec<RaycastRawModel>,
}

/// `POST /ai/files` response: the registered attachment id plus the presigned
/// direct-upload target (Rails ActiveStorage shape, from the client bundle).
#[derive(Debug, Deserialize)]
pub struct FileRegistration {
    pub id: String,
    pub direct_upload: DirectUpload,
}

/// The presigned PUT target and its required headers (auth/signature cookies).
#[derive(Debug, Deserialize)]
pub struct DirectUpload {
    pub url: String,
    #[serde(default)]
    pub headers: Map<String, Value>,
}

// --- 账号信息查询(/me + /ai/credits) --------------------------------

/// `GET /api/v1/me` 的瘦响应:只取订阅相关字段。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RaycastMe {
    #[serde(default)]
    pub has_pro_features: Option<bool>,
    #[serde(default)]
    pub subscription: Option<RaycastSubscription>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RaycastSubscription {
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub trial_days_left: Option<i64>,
    #[serde(default)]
    pub current_period_end: Option<i64>,
}

/// `GET /api/v1/ai/credits` 的瘦响应。余额字段可能以数字或字符串下发。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RaycastCredits {
    #[serde(default, deserialize_with = "string_or_number_f64")]
    pub remaining_balance_credits: Option<f64>,
    #[serde(default, deserialize_with = "string_or_number_f64")]
    pub total_balance_credits: Option<f64>,
    #[serde(default, deserialize_with = "string_or_number_f64")]
    pub remaining_balance_usd: Option<f64>,
    #[serde(default)]
    pub next_credits_at: Option<String>,
}

/// 接受 JSON number 或可解析的字符串,统一为 `Option<f64>`。
fn string_or_number_f64<'de, D>(deserializer: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|v| match v {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    }))
}

// --- 额度明细与试用状态(逆向自 backend/index.mjs,2026-10-29) ----------

/// `GET /api/v1/ai/credits/details?range=<today|7d|30d>&tz=<时区>` 的瘦响应。
/// `buckets` 是时间分段的用量;`grants` 是额度来源及剩余。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RaycastCreditsDetails {
    #[serde(default, deserialize_with = "string_or_number_f64")]
    pub total_credits: Option<f64>,
    #[serde(default)]
    pub buckets: Vec<RaycastUsageBucket>,
    #[serde(default)]
    pub grants: Vec<RaycastCreditGrant>,
}

/// 一段时间的用量(今天按小时段,7d/30d 按天)。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RaycastUsageBucket {
    #[serde(default, deserialize_with = "string_or_number_f64")]
    pub amount_credits: Option<f64>,
    #[serde(default)]
    pub starts_at: Option<String>,
    #[serde(default)]
    pub ends_at: Option<String>,
}

/// 一笔额度发放(kind: allowance|top_up|promo|adjustment)。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RaycastCreditGrant {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default, deserialize_with = "string_or_number_f64")]
    pub amount_credits: Option<f64>,
    #[serde(default, deserialize_with = "string_or_number_f64")]
    pub remaining_credits: Option<f64>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

/// `GET /api/v1/me/trial_status` 的瘦响应:只取试用限额。
/// 仅试用账号有意义;Pro 号一般 404 或无 `trial_limits`。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RaycastTrialStatus {
    #[serde(default)]
    pub trial_limits: Option<RaycastTrialLimits>,
}

/// 试用限额(字段按需取;上游缺字段时为 `None`)。
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RaycastTrialLimits {
    #[serde(default, deserialize_with = "string_or_number_f64")]
    pub ai_requests_per_hour: Option<f64>,
    #[serde(default)]
    pub reset_after_seconds: Option<f64>,
}

#[cfg(test)]
#[path = "../../tests/unit/raycast/wire_credits_details.rs"]
mod credits_details_tests;

#[cfg(test)]
#[path = "../../tests/unit/raycast/wire_credits.rs"]
mod credits_tests;
