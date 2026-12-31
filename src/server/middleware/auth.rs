use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;

use crate::error::GatewayError;
use crate::key::invalid_key;
use crate::server::handlers::inference::InferenceRoute;

use super::super::state::SharedState;

/// Management accepts a configured API key or a dashboard session. Inference
/// keeps API-key authentication and never accepts a dashboard cookie.
///
/// Two auth header styles are accepted, matching the client protocols the
/// gateway fronts:
/// - OpenAI style: `Authorization: Bearer <key>`
/// - Anthropic style: `x-api-key: <key>` (what Claude Code / Anthropic SDKs send)
pub async fn auth(
    State(state): State<SharedState>,
    mut request: Request,
    next: Next,
) -> Result<Response, GatewayError> {
    let path = request.uri().path();
    if path == "/health" || path == "/ready" {
        return Ok(next.run(request).await);
    }

    let key = extract_api_key(request.headers());
    if key.as_deref() == Some(state.settings.api_key.as_str()) {
        return Ok(next.run(request).await);
    }

    let is_management = [
        "/v1/accounts/",
        "/v1/proxies/",
        "/v1/logs/",
        "/v1/models/",
        "/v1/filter/",
        "/v1/statistics/",
        "/v1/api-keys/",
        "/v1/vision/",
        "/v1/images/",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix));
    if let Some(route) = InferenceRoute::from_path(path) {
        if request.method() != route.method() {
            return Err(invalid_key());
        }
        let verified = key
            .as_deref()
            .ok_or_else(invalid_key)
            .and_then(|key| state.api_keys.verify(key));
        let id = match verified {
            Ok(id) => id,
            Err(error) if route.is_messages() => {
                return Ok(crate::protocol::messages::error::render(error));
            }
            Err(error) => return Err(error),
        };
        request.extensions_mut().insert(id);
    } else if is_management {
        if key
            .as_deref()
            .is_some_and(|key| state.api_keys.contains(key))
        {
            return Err(invalid_key());
        }
        // Keep the session's own "登录已失效/已过期，请重新登录" message.
        crate::server::session::verify(&state, request.headers()).await?;
    } else {
        return Err(invalid_key());
    }

    Ok(next.run(request).await)
}

/// Keep the existing catch-all response for unrelated callers.
pub(in crate::server) async fn guard_unknown_route(
    State(state): State<SharedState>,
    request: Request,
    next: Next,
) -> Result<Response, GatewayError> {
    if extract_api_key(request.headers()).is_some_and(|key| state.api_keys.contains(&key)) {
        return Err(invalid_key());
    }
    Ok(next.run(request).await)
}

/// Extract the caller's API key from either auth header style. OpenAI-style
/// `Authorization: Bearer` wins if both are present (it is the more explicit
/// form); Anthropic-style `x-api-key` is the fallback.
pub(super) fn extract_api_key(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::to_string)
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        })
}

#[cfg(test)]
#[path = "../../../tests/unit/server/middleware/auth.rs"]
mod tests;
