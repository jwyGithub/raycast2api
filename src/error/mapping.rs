//! 统一映射 HTTP 状态、错误类型和展示消息。

use axum::http::StatusCode;

use super::GatewayError;

impl GatewayError {
    /// Map the error to an HTTP status, an OpenAI error `type`, and a message.
    pub(super) fn parts(&self) -> (StatusCode, &'static str, String) {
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
            GatewayError::Config(m) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "server_error", m.clone())
            }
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
            GatewayError::Unavailable(m) => {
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

impl std::fmt::Display for GatewayError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (_, _, message) = self.parts();
        f.write_str(&message)
    }
}
