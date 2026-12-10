//! `POST /v1/messages` — Anthropic Messages, streaming or not.
//!
//! Like [`chat`](super::chat), the handler is deliberately thin: it names the
//! Anthropic adapters — inbound (②) and outbound (⑤) — and hands off to the
//! shared [`pipeline`](crate::server::pipeline). All Anthropic-specific mapping
//! lives in the adapters; the pipeline and Raycast layers are unchanged.
//!
//! `POST /v1/messages/count_tokens` is answered locally: the Claude Code
//! harness calls it before every turn, and forwarding it upstream (e.g. to a
//! sub2api gateway) just burns a request on an endpoint the relay may not
//! authenticate or implement. The count is an estimate — the Anthropic shape is
//! what the harness needs, not an exact figure.

use axum::Json;
use axum::extract::State;
use axum::response::Response;

use crate::error::GatewayError;
use crate::protocol::InboundAdapter;
use crate::protocol::messages::wire::{CountTokensResponse, MessagesRequest};
use crate::protocol::messages::{MessagesInbound, MessagesOutbound};
use crate::server::pipeline;
use crate::server::state::SharedState;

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
    let canonical = MessagesInbound::parse(request)?;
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
mod tests {
    use axum::{body::Body, http::Request};
    use serde_json::json;
    use tower::ServiceExt;

    /// The harness contract: `POST /v1/messages/count_tokens` with a
    /// Messages-shaped body answers `{"input_tokens": N}` without touching the
    /// upstream — and the middleware stack (auth / logging / REST envelope)
    /// leaves the Anthropic response shape alone.
    #[tokio::test]
    async fn count_tokens_answers_locally_in_anthropic_shape() {
        let state = crate::server::state::compact_test_state();
        let app = crate::server::build_router(state);

        let body = json!({
            "model": "test-model",
            "max_tokens": 64,
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "How many tokens is this?"}]}
            ]
        });
        let response = app
            .oneshot(
                Request::post("/v1/messages/count_tokens")
                    .header("x-api-key", "test-key")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let value: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value, json!({"input_tokens": 6}));
    }

    /// The endpoint shares the inference auth arm; a missing key must be
    /// rejected before the estimate runs.
    #[tokio::test]
    async fn count_tokens_requires_an_api_key() {
        let state = crate::server::state::compact_test_state();
        let app = crate::server::build_router(state);

        let response = app
            .oneshot(
                Request::post("/v1/messages/count_tokens")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"model": "test-model", "messages": [{"role": "user", "content": "hi"}]})
                            .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
    }
}
