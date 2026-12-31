use crate::{
    core::request::CanonicalRequest,
    key::{Accounting, KeyId},
    util::unix_secs,
};
use serde_json::Value;

tokio::task_local! {
    pub(crate) static REQUEST_CONTEXT: RequestContext;
}

#[derive(Clone)]
pub(crate) struct RequestContext {
    pub request_id: String,
    pub requested_at: i64,
    pub received_at: std::time::Instant,
    pub api_key: Option<String>,
    pub api_key_masked: Option<String>,
    pub managed_key_id: Option<KeyId>,
    pub request_ip: Option<String>,
    /// Client session identifier (`x-claude-code-session-id` or Codex
    /// `x-codex-turn-metadata.session_id`), constant across one conversation.
    pub client_session: Option<String>,
}

/// Extract the client session id from the request headers. Claude Code sends
/// `x-claude-code-session-id`; Codex packs richer turn metadata as JSON in
/// `x-codex-turn-metadata` with `session_id` inside (the header also carries
/// `turn_id`, which changes per turn — only `session_id` is conversation-stable).
pub(crate) fn client_session_from_headers(headers: &axum::http::HeaderMap) -> Option<String> {
    const MAX_SESSION_BYTES: usize = 128;
    headers
        .get("x-claude-code-session-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
        .or_else(|| {
            headers
                .get("x-codex-turn-metadata")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
                .and_then(|value| {
                    value
                        .get("session_id")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                })
        })
        .and_then(|session| {
            // 会话 ID 都是 UUID 形态（36 字节），128 字节足以容纳任何合理值；
            // 上限防御客户端把任意大文本塞进 header 再被原样入库/建索引。
            // 截断会让精确匹配筛选失配，所以超长直接视为无效丢弃。
            (session.len() <= MAX_SESSION_BYTES)
                .then(|| session.trim().to_string())
                .filter(|session| !session.is_empty())
        })
}

/// Values persisted in the statistics table’s `call_type` column.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallType {
    Inference,
    Compact,
    /// 对齐真客户端形态的后台标题请求(`source:"ai_chat_title"`)。计入
    /// 统计便于核账:上游把它算进账号每日请求配额,面板上不可见会导致
    /// 试用号 "50/day" 消耗对不上。
    Title,
}

impl CallType {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Inference => "inference",
            Self::Compact => "compact",
            Self::Title => "title",
        }
    }
}

#[derive(Clone)]
pub(crate) struct CallContext {
    pub request: RequestContext,
    pub requested_model: String,
    pub requested_effort: Option<String>,
    pub requested_thinking_json: Option<String>,
    pub upstream_provider: String,
    pub upstream_model: String,
    pub upstream_effort: Option<String>,
    pub upstream_region: Option<crate::geo::Region>,
    pub call_type: CallType,
    pub accounting: Option<Accounting>,
}

impl CallContext {
    pub(crate) fn new(
        request: &CanonicalRequest,
        provider: &str,
        model: &str,
        call_type: CallType,
    ) -> Self {
        Self {
            request: REQUEST_CONTEXT
                .try_with(Clone::clone)
                .unwrap_or_else(|_| RequestContext {
                    request_id: crate::log::context::current_request_id(),
                    requested_at: unix_secs() as i64,
                    received_at: std::time::Instant::now(),
                    api_key: None,
                    api_key_masked: None,
                    managed_key_id: None,
                    request_ip: None,
                    client_session: None,
                }),
            requested_model: request.model.clone(),
            requested_effort: request.requested_effort.clone(),
            requested_thinking_json: request.requested_thinking.as_ref().map(Value::to_string),
            upstream_provider: provider.into(),
            upstream_model: model.into(),
            upstream_effort: request
                .reasoning_effort
                .map(|effort| effort.as_str().into()),
            upstream_region: None,
            call_type,
            accounting: None,
        }
    }
}
