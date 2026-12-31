//! `POST /v1/messages` — Anthropic Messages, streaming or not.
//!
//! Generation uses the shared [`pipeline`] with Anthropic adapters. Both routes
//! use the Messages error envelope, including for malformed JSON.
//!
//! `POST /v1/messages/count_tokens` estimates input locally using cached
//! usage for matching history or the compaction module's size estimate.

use axum::Json;
use axum::extract::{State, rejection::JsonRejection};
use axum::response::{IntoResponse, Response};

use crate::error::GatewayError;
use crate::protocol::messages::wire::{CountTokensResponse, MessagesRequest};
use crate::protocol::messages::{MessagesInbound, MessagesOutbound};
use crate::protocol::{InboundAdapter, OutboundAdapter};
use crate::server::pipeline;
use crate::server::state::SharedState;

fn json_error(error: JsonRejection) -> Response {
    crate::protocol::messages::error::invalid_input(error.status(), error.body_text())
}

pub(super) async fn post_messages(
    state: State<SharedState>,
    request: Result<Json<MessagesRequest>, JsonRejection>,
) -> Response {
    match request {
        Ok(body) => messages(state, body)
            .await
            .unwrap_or_else(MessagesOutbound::render_error),
        Err(error) => json_error(error),
    }
}

pub(super) async fn post_count_tokens(
    state: State<SharedState>,
    request: Result<Json<MessagesRequest>, JsonRejection>,
) -> Response {
    match request {
        Ok(body) => count_tokens(state, body)
            .await
            .map(IntoResponse::into_response)
            .unwrap_or_else(MessagesOutbound::render_error),
        Err(error) => json_error(error),
    }
}

pub async fn messages(
    State(state): State<SharedState>,
    Json(request): Json<MessagesRequest>,
) -> Result<Response, GatewayError> {
    let canonical = MessagesInbound::parse(request)?;
    pipeline::run_admitted::<MessagesOutbound>(&state, canonical).await
}

/// Local token estimate for `count_tokens`: reuse the compaction module's
/// estimator (measured upstream usage for a matching history prefix when the
/// auto-compact cache has one, ~4 bytes/token otherwise).
pub async fn count_tokens(
    State(state): State<SharedState>,
    Json(request): Json<MessagesRequest>,
) -> Result<Json<CountTokensResponse>, GatewayError> {
    let mut canonical = MessagesInbound::parse(request)?;
    canonical.resolved_model = state.aliases.resolve(&canonical.model);
    canonical.filters = state.filters.snapshot();
    let measured = state.compact.estimate_input_tokens(&canonical).await;
    let tokens = measured.unwrap_or_else(|| {
        u64::try_from(crate::server::compact::estimate_request_tokens(&canonical))
            .unwrap_or(u64::MAX)
    });
    Ok(Json(CountTokensResponse {
        input_tokens: tokens,
    }))
}

#[cfg(test)]
#[path = "../../../../tests/unit/server/handlers/inference/messages.rs"]
mod tests;
