//! The Anthropic error surface: `{ "type": "error", "error": { "type", "message" } }`.
//!
//! Keep gateway error codes and retry hints when mapping HTTP status to a
//! Messages error type.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::error::GatewayError;

/// Render a gateway error in Anthropic's error envelope.
pub fn render(error: GatewayError) -> Response {
    let (status, _, message) = error.http_parts();
    error.with_retry_headers(response(status, error_type(status), message, error.code()))
}

pub(crate) fn invalid_input(status: StatusCode, message: String) -> Response {
    response(status, error_type(status), message, None)
}

pub(crate) fn overloaded(message: &str) -> Response {
    response(
        StatusCode::SERVICE_UNAVAILABLE,
        "overloaded_error",
        message.into(),
        None,
    )
}

fn response(status: StatusCode, kind: &str, message: String, code: Option<&str>) -> Response {
    let mut detail = json!({ "type": kind, "message": message });
    if let Some(code) = code {
        detail["code"] = code.into();
    }
    let body = json!({ "type": "error", "error": detail });
    (status, Json(body)).into_response()
}

/// Anthropic's error `type` taxonomy, derived from the HTTP status.
fn error_type(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 | 415 | 422 => "invalid_request_error",
        413 => "request_too_large",
        401 => "authentication_error",
        403 => "permission_error",
        404 => "not_found_error",
        429 => "rate_limit_error",
        529 => "overloaded_error",
        _ => "api_error",
    }
}
