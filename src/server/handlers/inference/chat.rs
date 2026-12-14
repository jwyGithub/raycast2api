//! `POST /v1/chat/completions` — OpenAI-compatible chat, streaming or not.
//!
//! The handler is deliberately thin: it names the OpenAI adapters — inbound (②)
//! and outbound (⑤) — and hands off to the shared
//! [`pipeline`], which owns the protocol-agnostic flow
//! (resolve the model, build the upstream request, send it, and turn the
//! response into canonical events). All OpenAI-specific mapping lives in the
//! adapters; all provider-specific work lives in the Raycast layer.

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::response::Response;

use crate::protocol::chat_completions::wire::ChatCompletionRequest;
use crate::protocol::chat_completions::{ChatCompletionsInbound, ChatCompletionsOutbound};
use crate::protocol::{InboundAdapter, OutboundAdapter};
use crate::server::pipeline;
use crate::server::state::SharedState;

pub async fn chat_completions(
    State(state): State<SharedState>,
    request: Result<Json<ChatCompletionRequest>, JsonRejection>,
) -> Response {
    let request = match request {
        Ok(Json(request)) => request,
        Err(error) => return super::openai_json_error(error),
    };
    let result = match ChatCompletionsInbound::parse(request) {
        Ok(canonical) => pipeline::run_admitted::<ChatCompletionsOutbound>(&state, canonical).await,
        Err(error) => Err(error),
    };
    result.unwrap_or_else(ChatCompletionsOutbound::render_error)
}

#[cfg(test)]
#[path = "../../../../tests/unit/server/handlers/inference/chat.rs"]
mod tests;
