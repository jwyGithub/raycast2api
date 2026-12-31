//! 默认 HTTP 错误响应、日志与重试提示。

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use super::GatewayError;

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
        let (status, kind, message) = self.http_parts();
        let body = ErrorBody {
            error: ErrorDetail {
                message,
                kind,
                param: match &self {
                    GatewayError::InvalidParameter { param, .. } => Some(param.clone()),
                    _ => None,
                },
                code: self.code(),
            },
        };
        self.with_retry_headers((status, Json(body)).into_response())
    }
}

impl GatewayError {
    pub(crate) fn http_parts(&self) -> (StatusCode, &'static str, String) {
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
        (status, kind, message)
    }

    pub(crate) fn code(&self) -> Option<&'static str> {
        match self {
            GatewayError::InvalidParameter { .. } => Some("invalid_value"),
            GatewayError::Admission { code, .. } => Some(*code),
            GatewayError::UsageTrackingUnavailable => Some("usage_tracking_unavailable"),
            GatewayError::Upstream { status: 403, .. } if self.is_account_flagged() => {
                // 账号被上游风控标记:终止而非轮换(见 is_account_flagged)。
                Some("account_flagged")
            }
            _ => None,
        }
    }

    pub(crate) fn with_retry_headers(&self, mut response: Response) -> Response {
        // Retry hints the Claude Code harness understands:
        // * `Retry-After` on 429 → it pauses exactly that long and shows
        //   "rate limited until <time>" instead of blind-retrying.
        // * `x-should-retry: false` on 5xx → its `shouldRetry` returns false
        //   immediately (a 503 without it is retried on exponential backoff,
        //   which is the "client waits forever" symptom).
        match self {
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
            GatewayError::NoAccount(_) | GatewayError::UsageTrackingUnavailable => {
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
