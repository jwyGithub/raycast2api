//! Client-facing inference protocols and model discovery.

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

pub(crate) const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InferenceRoute {
    Generate,
    CountTokens,
    Models,
}

impl InferenceRoute {
    pub(crate) fn from_path(path: &str) -> Option<Self> {
        match path {
            "/v1/chat/completions"
            | "/v1/responses"
            | "/v1/messages"
            | "/v1/images/generations" => Some(Self::Generate),
            "/v1/messages/count_tokens" => Some(Self::CountTokens),
            "/v1/models" => Some(Self::Models),
            _ => None,
        }
    }

    pub(crate) fn method(self) -> axum::http::Method {
        match self {
            Self::Models => axum::http::Method::GET,
            Self::Generate | Self::CountTokens => axum::http::Method::POST,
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
pub(crate) fn routes() -> Router<SharedState> {
    Router::new()
        .route(
            "/chat/completions",
            post(chat::chat_completions).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route(
            "/messages",
            post(messages::messages).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route(
            "/messages/count_tokens",
            post(messages::count_tokens).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route(
            "/responses",
            post(responses::responses).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route(
            "/images/generations",
            post(images::generate).layer(DefaultBodyLimit::max(MAX_BODY_BYTES)),
        )
        .route("/models", get(models::list_models))
}
