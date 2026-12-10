//! Usage accounting at the upstream boundary, independent of diagnostic logs.
pub mod store;
#[cfg(test)]
#[path = "../../tests/unit/statistics.rs"]
mod tests;
pub mod wire;

use serde_json::Value;
use std::sync::{Arc, Mutex};

use crate::{
    core::request::CanonicalRequest,
    key::{Accounting, KeyId, wire::usage_units},
    util::{new_ulid, unix_secs},
};
use store::StatisticsStore;

tokio::task_local! {
    pub(crate) static REQUEST_CONTEXT: RequestContext;
}

#[derive(Clone)]
pub(crate) struct RequestContext {
    pub request_id: String,
    pub requested_at: i64,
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
        .map(|session| {
            // 会话 ID 都是 UUID 形态（36 字节），128 字节足以容纳任何合理值；
            // 上限防御客户端把任意大文本塞进 header 再被原样入库/建索引。
            // 截断会让精确匹配筛选失配，所以超长直接视为无效丢弃。
            (session.len() <= MAX_SESSION_BYTES)
                .then(|| session.trim().to_string())
                .filter(|session| !session.is_empty())
        })
        .flatten()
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
    pub call_type: &'static str,
    pub accounting: Option<Accounting>,
}

impl CallContext {
    pub fn new(
        request: &CanonicalRequest,
        provider: &str,
        model: &str,
        call_type: &'static str,
    ) -> Self {
        Self {
            request: REQUEST_CONTEXT
                .try_with(Clone::clone)
                .unwrap_or_else(|_| RequestContext {
                    request_id: crate::log::context::current_request_id(),
                    requested_at: unix_secs() as i64,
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

/// Owned by the response, then its decoder. Dropping either also records cancellation.
#[derive(Clone)]
pub(crate) struct Attempt(Arc<AttemptInner>);

struct AttemptInner {
    store: Arc<StatisticsStore>,
    id: String,
    accounting: Option<Accounting>,
    state: Mutex<AttemptState>,
}

#[derive(Default)]
struct AttemptState {
    finished: bool,
    reserved: bool,
    http_status: Option<i32>,
    usage: Option<Value>,
    terminal: Option<Terminal>,
}

struct Terminal {
    status: String,
    error: Option<String>,
    usage: Option<Value>,
    http_status: Option<i32>,
    amounts: Option<(i64, i64)>,
}

impl Attempt {
    pub fn start(store: Arc<StatisticsStore>, call: &CallContext, email: &str) -> Option<Self> {
        Self::insert(store, call, Some(email))
    }

    pub fn reserve(store: Arc<StatisticsStore>, call: &CallContext) -> Option<Self> {
        Self::insert(store, call, None)
    }

    fn insert(
        store: Arc<StatisticsStore>,
        call: &CallContext,
        email: Option<&str>,
    ) -> Option<Self> {
        let id = new_ulid();
        if let Err(error) = store.start(&id, call, email) {
            crate::trace_error!(
                "statistics",
                "insert failed key={:?} error={}",
                call.request
                    .managed_key_id
                    .as_ref()
                    .map(|id| id.0.as_str())
                    .unwrap_or("-"),
                error
            );
            return None;
        }
        Some(Self(Arc::new(AttemptInner {
            store,
            id,
            accounting: call
                .accounting
                .clone()
                .filter(|_| call.call_type == "inference"),
            state: Mutex::new(AttemptState {
                reserved: email.is_none(),
                ..Default::default()
            }),
        })))
    }

    pub fn bind_account(
        &self,
        email: &str,
        region: Option<&crate::geo::Region>,
    ) -> Result<(), crate::error::GatewayError> {
        self.0
            .store
            .bind_account(&self.0.id, email, region)
            .map_err(|error| {
                crate::trace_error!(
                    "statistics",
                    "failed to activate reserved record id={} error={}",
                    self.0.id,
                    error
                );
                crate::error::GatewayError::UsageTrackingUnavailable
            })?;
        self.0.state.lock().unwrap().reserved = false;
        Ok(())
    }

    pub fn set_http_status(&self, status: u16) {
        self.0.state.lock().unwrap().http_status = Some(i32::from(status));
    }

    pub fn observe_payload(&self, payload: &str) {
        if let Ok(value) = serde_json::from_str::<Value>(payload)
            && let Some(usage) = value.get("usage").filter(|usage| usage.is_object())
        {
            self.0.state.lock().unwrap().usage = Some(usage.clone());
        }
    }

    pub fn finish(&self, status: &str, error: Option<&str>) {
        self.0.finish(status, error);
    }

    pub fn fail(&self, error: &crate::error::GatewayError) {
        self.finish("failed", Some(&error.to_string()));
    }
}

impl AttemptInner {
    fn finish(&self, status: &str, error: Option<&str>) {
        let mut state = self.state.lock().unwrap();
        if state.finished {
            return;
        }
        if state.terminal.is_none() {
            let usage = state.usage.take();
            let amounts = (status == "completed" && self.accounting.is_some()).then(|| {
                let amount = |field| {
                    usage
                        .as_ref()
                        .and_then(|usage| usage.get(field))
                        .and_then(usage_units)
                        .unwrap_or_else(|| {
                            crate::trace_warn!(
                                "statistics",
                                "missing or invalid managed API key usage id={} field={}",
                                self.id,
                                field
                            );
                            0
                        })
                };
                (amount("total_credits"), amount("total_cost"))
            });
            state.terminal = Some(Terminal {
                status: status.into(),
                error: error.map(str::to_owned),
                usage,
                http_status: state.http_status,
                amounts,
            });
        }
        let terminal = state.terminal.as_ref().unwrap();
        let settlement = self.accounting.as_ref().zip(terminal.amounts);
        match self.store.finish(&self.id, terminal, settlement) {
            Ok(_) => state.finished = true,
            Err(error) => {
                crate::trace_error!("statistics", "finish failed id={} error={}", self.id, error)
            }
        }
    }
}

impl Drop for AttemptInner {
    fn drop(&mut self) {
        if self.state.get_mut().unwrap().reserved {
            if let Err(error) = self.store.discard_reservation(&self.id) {
                crate::trace_error!(
                    "statistics",
                    "could not discard unused reservation id={} error={}",
                    self.id,
                    error
                );
            }
            return;
        }
        self.finish(
            "cancelled",
            Some("upstream attempt dropped before a terminal event"),
        );
    }
}
