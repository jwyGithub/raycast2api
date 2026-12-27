//! Unified gateway error type, rendered as an OpenAI-style error response:
//! `{ "error": { "message", "type", "code" } }`.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// Everything that can go wrong while handling a gateway request.
#[derive(Debug)]
pub enum GatewayError {
    /// The client sent an invalid request (400).
    BadRequest(String),
    InvalidParameter {
        param: String,
        message: String,
    },
    /// Missing or invalid gateway API key (401).
    Unauthorized(String),
    /// Unknown route (404).
    NotFound(String),
    Conflict(String),
    Admission {
        status: StatusCode,
        code: &'static str,
        message: String,
    },
    UsageTrackingUnavailable,
    /// An upstream error; account authentication failures remain gateway errors.
    Upstream {
        status: u16,
        message: String,
    },
    /// The account's access_token was rejected (upstream 401). Callers use
    /// this as a semantic signal to rotate accounts / attempt a refresh,
    /// instead of destructuring `Upstream` and comparing the status field.
    TokenInvalid {
        /// Why the token is considered dead; goes into logs and the response.
        message: String,
    },
    /// No usable Raycast account in the store (503).
    NoAccount(String),
    /// Every account is rate-limited (429). Carries the cooldown ETA so the
    /// response can set `Retry-After`, which the Claude Code harness honors
    /// exactly (pausing until reset and showing "rate limited until …")
    /// instead of retrying a 503 on its own exponential backoff.
    RateLimited {
        /// Seconds until the earliest account recovers.
        retry_after_secs: i64,
        message: String,
    },
    /// Any other internal failure (500).
    Internal(String),
    /// A required service, such as the dashboard session store, is unavailable (503).
    Unavailable(String),
    /// A setting the gateway needs has not been configured on the console yet
    /// (503). Retrying cannot fix it, so the response tells clients not to.
    NotConfigured(String),
}

impl GatewayError {
    /// Whether an upstream HTTP-level error means the *account* is unusable
    /// (flagged 403 / subscription missing 402) rather than a transient or
    /// request-specific failure. Superset of [`Self::is_account_flagged`]:
    /// 402 订阅缺失是账号自身问题,可以换号;403 风控标记疑似出口/设备级,
    /// 必须终止(见 [`Self::is_account_flagged`])。
    pub fn is_account_dead(&self) -> bool {
        self.is_account_flagged() || self.is_subscription_missing()
    }

    /// 订阅缺失:账号没有(或已失去)Raycast Pro,换号重试有意义。
    fn is_subscription_missing(&self) -> bool {
        let GatewayError::Upstream { status, message } = self else {
            return false;
        };
        *status == 402 || message.to_lowercase().contains("subscription is required")
    }

    /// 风控封禁(403 flagged / `account_unavailable`)。与 402 订阅缺失语义
    /// 不同:风控疑似出口/设备级标记,同一请求换号重试会把池内其余账号
    /// 逐个暴露给同一标记(2026-12-23 复盘:三号同秒被重试链烧光),调用方
    /// 应立即终止请求而不是轮换。与流内判定的 [`crate::raycast::wire::
    /// RaycastSseError::is_flagged`] 保持同一消息特征(大小写不敏感)。
    pub fn is_account_flagged(&self) -> bool {
        let GatewayError::Upstream { status, message } = self else {
            return false;
        };
        *status == 403
            && (message.contains("account_unavailable")
                || message.to_lowercase().contains("flagged for suspicious"))
    }

    /// Map the error to an HTTP status, an OpenAI error `type`, and a message.
    fn parts(&self) -> (StatusCode, &'static str, String) {
        match self {
            GatewayError::BadRequest(m) | GatewayError::InvalidParameter { message: m, .. } => {
                (StatusCode::BAD_REQUEST, "invalid_request_error", m.clone())
            }
            GatewayError::Unauthorized(m) => {
                (StatusCode::UNAUTHORIZED, "authentication_error", m.clone())
            }
            GatewayError::NotFound(m) => {
                (StatusCode::NOT_FOUND, "invalid_request_error", m.clone())
            }
            GatewayError::Conflict(m) => (StatusCode::CONFLICT, "invalid_request_error", m.clone()),
            GatewayError::Admission {
                status, message, ..
            } => {
                let kind = match *status {
                    StatusCode::UNAUTHORIZED => "authentication_error",
                    StatusCode::FORBIDDEN => "permission_error",
                    StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
                    _ => "invalid_request_error",
                };
                (*status, kind, message.clone())
            }
            GatewayError::UsageTrackingUnavailable => (
                StatusCode::SERVICE_UNAVAILABLE,
                "server_error",
                "API key usage tracking is unavailable.".into(),
            ),
            GatewayError::Upstream { status, message } => {
                let (http_status, kind) = match status {
                    400 | 413 | 422 => (
                        StatusCode::from_u16(*status).unwrap(),
                        "invalid_request_error",
                    ),
                    429 => (StatusCode::TOO_MANY_REQUESTS, "rate_limit_error"),
                    503 => (StatusCode::SERVICE_UNAVAILABLE, "server_error"),
                    504 => (StatusCode::GATEWAY_TIMEOUT, "server_error"),
                    _ => (StatusCode::BAD_GATEWAY, "bad_gateway"),
                };
                (
                    http_status,
                    kind,
                    format!("Raycast API error ({status}): {message}"),
                )
            }
            GatewayError::TokenInvalid { message } => (
                StatusCode::BAD_GATEWAY,
                "bad_gateway",
                format!("Raycast account token invalid: {message}"),
            ),
            GatewayError::NoAccount(m) => {
                (StatusCode::SERVICE_UNAVAILABLE, "server_error", m.clone())
            }
            GatewayError::RateLimited {
                retry_after_secs,
                message,
            } => {
                // 429 + `rate_limit_error` is the quota shape the Claude Code
                // harness recognizes and does NOT blind-retry: it reads
                // `Retry-After` and waits precisely. `Retry-After` cannot be
                // negative; clamp for the degenerate race where the cooldown
                // expires between sampling and rendering.
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limit_error",
                    format!("{message} (retry-after: {}s)", retry_after_secs.max(&0)),
                )
            }
            GatewayError::Internal(m) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "relay_error", m.clone())
            }
            GatewayError::Unavailable(m) | GatewayError::NotConfigured(m) => {
                (StatusCode::SERVICE_UNAVAILABLE, "server_error", m.clone())
            }
        }
    }

    /// The HTTP status and human-readable message for this error, without any
    /// protocol-specific `type` label. Protocol error renderers (e.g. the
    /// Anthropic `{ "type": "error", ... }` shape) build their own envelope
    /// from these, keeping the status mapping centralized here.
    pub fn status_and_message(&self) -> (StatusCode, String) {
        let (status, _kind, message) = self.parts();
        (status, message)
    }
}

#[derive(Serialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Serialize)]
struct ErrorDetail {
    message: String,
    #[serde(rename = "type")]
    kind: &'static str,
    code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    param: Option<String>,
}

impl IntoResponse for GatewayError {
    fn into_response(self) -> Response {
        let (status, kind, message) = self.parts();
        if status.is_server_error() {
            crate::trace_error!(
                "error",
                "gateway error status={} kind={} message={}",
                status,
                kind,
                message
            );
        }
        let body = ErrorBody {
            error: ErrorDetail {
                message,
                kind,
                param: match &self {
                    GatewayError::InvalidParameter { param, .. } => Some(param.clone()),
                    _ => None,
                },
                code: match &self {
                    GatewayError::InvalidParameter { .. } => Some("invalid_value"),
                    GatewayError::Admission { code, .. } => Some(code),
                    GatewayError::UsageTrackingUnavailable => Some("usage_tracking_unavailable"),
                    GatewayError::Upstream { status: 403, .. } if self.is_account_flagged() => {
                        // 账号被上游风控标记:终止而非轮换(见 is_account_flagged)。
                        Some("account_flagged")
                    }
                    _ => None,
                },
            },
        };
        let mut response = (status, Json(body)).into_response();
        // Retry hints the Claude Code harness understands:
        // * `Retry-After` on 429 → it pauses exactly that long and shows
        //   "rate limited until <time>" instead of blind-retrying.
        // * `x-should-retry: false` on 5xx → its `shouldRetry` returns false
        //   immediately (a 503 without it is retried on exponential backoff,
        //   which is the "client waits forever" symptom).
        match &self {
            GatewayError::RateLimited {
                retry_after_secs, ..
            } => {
                if let Ok(value) =
                    axum::http::HeaderValue::from_str(&retry_after_secs.max(&0).to_string())
                {
                    response
                        .headers_mut()
                        .insert(axum::http::header::RETRY_AFTER, value);
                }
            }
            GatewayError::Admission {
                status: StatusCode::TOO_MANY_REQUESTS,
                ..
            } => {
                response.headers_mut().insert(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from_static("1"),
                );
            }
            // 控制台还没有配置签名密钥:重试不可能成功,与 503 NoAccount 同理带上标记。
            GatewayError::NoAccount(_)
            | GatewayError::UsageTrackingUnavailable
            | GatewayError::NotConfigured(_) => {
                response.headers_mut().insert(
                    axum::http::HeaderName::from_static("x-should-retry"),
                    axum::http::HeaderValue::from_static("false"),
                );
            }
            // 账号被风控标记:立即终止且不换号重试(dispatcher 提前返回),
            // 客户端如果照常对 5xx 指数退避,每次重试都会吃掉池里的下一个
            // 账号 —— 与 503 NoAccount 同一理由,必须带上不重试标记。
            error if error.is_account_flagged() => {
                response.headers_mut().insert(
                    axum::http::HeaderName::from_static("x-should-retry"),
                    axum::http::HeaderValue::from_static("false"),
                );
            }
            _ => {}
        }
        response
    }
}

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (_, _, message) = self.parts();
        f.write_str(&message)
    }
}

impl std::error::Error for GatewayError {}

/// reqwest 的 Display 只给最外层("error sending request for url ..."),
/// 沿 `source()` 走到底,才能看到 dns / tcp connect / tls 等真实根因。
pub(crate) fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut message = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        message.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    message
}

impl From<reqwest::Error> for GatewayError {
    fn from(e: reqwest::Error) -> Self {
        let message = format!("upstream request error: {}", error_chain(&e));
        // 请求构造失败是网关自身的问题(500);连接/传输/解码失败都是上游问题,
        // 按 502 返回,与其他上游错误一致。
        if e.is_builder() {
            GatewayError::Internal(message)
        } else {
            GatewayError::Upstream {
                status: 502,
                message,
            }
        }
    }
}

impl From<serde_json::Error> for GatewayError {
    fn from(e: serde_json::Error) -> Self {
        GatewayError::Internal(format!("serialization error: {e}"))
    }
}

#[cfg(test)]
#[path = "../tests/unit/error.rs"]
mod tests;
