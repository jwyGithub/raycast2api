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

    let route = InferenceRoute::from_path(path);
    let key = extract_api_key(request.headers());
    // 全局 API Key 尚未在控制台设置时是空串,这时不能让空 Key 通过鉴权。
    let global = state.config.get();
    if !global.api_key.is_empty() && key.as_deref() == Some(global.api_key.as_str()) {
        refuse_unconfigured_generate(&state, route)?;
        return Ok(next.run(request).await);
    }

    let is_management = [
        "/v1/accounts/",
        "/v1/proxies/",
        "/v1/logs/",
        "/v1/models/",
        "/v1/statistics/",
        "/v1/api-keys/",
        "/v1/vision/",
        "/v1/images/",
        "/v1/system/",
    ]
    .iter()
    .any(|prefix| path.starts_with(prefix));
    if let Some(route) = route {
        if request.method() != route.method() {
            return Err(invalid_key());
        }
        let id = state
            .api_keys
            .verify(key.as_deref().ok_or_else(invalid_key)?)?;
        refuse_unconfigured_generate(&state, Some(route))?;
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

/// 签名密钥尚未在控制台设置:已通过鉴权的推理请求在选号之前就拒绝,不去
/// 轮换账号。放在鉴权之后,未带凭据的请求仍然得到 401,不向匿名调用者透露
/// 网关的配置状态。其他接口不在这里拦截:需要访问上游的(如 models)由
/// `RaycastClient::send` 拒绝,不访问上游的 count_tokens 不受影响。
fn refuse_unconfigured_generate(
    state: &SharedState,
    route: Option<InferenceRoute>,
) -> Result<(), GatewayError> {
    if matches!(route, Some(InferenceRoute::Generate)) {
        // 与发往上游前的检查是同一个:推理请求在选号之前就被拒绝。
        state.config.get().require_signature_secret()?;
    }
    Ok(())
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
