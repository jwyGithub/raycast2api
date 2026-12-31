//! Conversation and image generation, local token estimates and model discovery.
//! Route classification is shared by authentication, admission, logging and response formatting.

pub mod chat;
pub mod images;
pub mod messages;
pub mod models;
pub mod responses;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};

use crate::server::state::SharedState;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::server) enum InferenceRoute {
    Generate,
    Messages,
    CountTokens,
    Models,
}

impl InferenceRoute {
    pub(in crate::server) fn from_path(path: &str) -> Option<Self> {
        match path {
            "/v1/chat/completions" | "/v1/responses" | "/v1/images/generations" => {
                Some(Self::Generate)
            }
            "/v1/messages" => Some(Self::Messages),
            "/v1/messages/count_tokens" => Some(Self::CountTokens),
            "/v1/models" => Some(Self::Models),
            _ => None,
        }
    }

    pub(in crate::server) fn is_messages(self) -> bool {
        matches!(self, Self::Messages | Self::CountTokens)
    }

    pub(in crate::server) fn method(self) -> axum::http::Method {
        match self {
            Self::Models => axum::http::Method::GET,
            Self::Generate | Self::Messages | Self::CountTokens => axum::http::Method::POST,
        }
    }
}

/// Preserve transport rejections (e.g. 413) and report JSON field errors as OpenAI HTTP 400.
fn openai_json_error(error: axum::extract::rejection::JsonRejection) -> axum::response::Response {
    use axum::{http::StatusCode, response::IntoResponse};
    let status = match error.status() {
        StatusCode::UNPROCESSABLE_ENTITY => StatusCode::BAD_REQUEST,
        other => other,
    };
    let mut response = crate::error::GatewayError::BadRequest(error.body_text()).into_response();
    *response.status_mut() = status;
    response
}

/// Client API routes, relative to `/v1`.
pub(in crate::server) fn routes() -> Router<SharedState> {
    Router::new()
        .route("/chat/completions", post(chat::chat_completions))
        .route("/messages", post(messages::post_messages))
        .route("/messages/count_tokens", post(messages::post_count_tokens))
        .route("/responses", post(responses::responses))
        .route("/images/generations", post(images::generate))
        .route("/models", get(models::list_models))
        // axum 默认只收 2 MiB;推理请求体(长历史/内联图片)不设上限。
        .layer(DefaultBodyLimit::disable())
}
