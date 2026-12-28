//! `POST /v1/messages` — Anthropic Messages, streaming or not.
//!
//! Like [`chat`](super::chat), the handler is deliberately thin: it names the
//! Anthropic adapters — inbound (②) and outbound (⑤) — and hands off to the
//! shared [`pipeline`]. All Anthropic-specific mapping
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
