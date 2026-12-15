//! `POST /v1/responses` — OpenAI Responses, streaming or not.
//!
//! Streaming responses open before compaction and report progress through a
//! complete reasoning item, then continue inference in the same SSE response.
//! Non-streaming responses compact before entering the shared pipeline.

use async_stream::stream;
use axum::Json;
use axum::extract::State;
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::{StreamExt, future::BoxFuture, stream::BoxStream};
use std::sync::Arc;

use crate::core::event::CanonicalEvent;
use crate::core::request::CanonicalRequest;
use crate::error::GatewayError;
use crate::key::Accounting;

use crate::protocol::InboundAdapter;
use crate::protocol::responses::outbound::{StreamEncoder, custom_names, to_event};
use crate::protocol::responses::wire::ResponsesRequest;
use crate::protocol::responses::{ResponsesInbound, ResponsesOutbound};
use crate::raycast::wire::RaycastRawModel;
use crate::server::compact;
use crate::server::pipeline;
use crate::server::state::SharedState;
use crate::statistics::{Attempt, CallType};
use crate::util::{new_uuid, unix_secs};

pub async fn responses(
    State(state): State<SharedState>,
    Json(request): Json<ResponsesRequest>,
) -> Result<Response, GatewayError> {
    let mut canonical = ResponsesInbound::parse(request)?;
    let (model, admission) = pipeline::admit(&state, &canonical).await?;
    canonical.resolved_model = (model.id != canonical.model).then(|| model.id.clone());
    let (permit, accounting) = admission.unzip();
    let response = if canonical.stream {
        let reserved = pipeline::reserve_attempt(&state, &canonical, &model, accounting.as_ref())?;
        stream_response(state, canonical, model, accounting, reserved)
    } else {
        let summary_state = state.clone();
        let summary_model = model.clone();
        let summarize = move |request| -> BoxFuture<'static, _> {
            Box::pin(async move { summarize(&summary_state, request, &summary_model).await })
        };
        if canonical.compaction_trigger {
            let messages = canonical.messages.clone();
            let summary = compact::summarize_messages(&canonical, messages, summarize).await?;
            let mut encoder =
                StreamEncoder::new(format!("resp_{}", new_uuid()), canonical.model, unix_secs());
            encoder.compaction(summary);
            Json(encoder.finalize().pop().unwrap().data["response"].take()).into_response()
        } else {
            let plan = compact::plan(&state.compact, &canonical, &model).await;
            let canonical = compact::apply(&state.compact, canonical, plan, summarize).await?;
            pipeline::run::<ResponsesOutbound>(&state, canonical, &model, accounting).await?
        }
    };
    Ok(pipeline::hold_permit(response, permit))
}

/// Keep compaction and inference in one response, with no detached background task.
fn stream_response(
    state: SharedState,
    request: CanonicalRequest,
    model: RaycastRawModel,
    accounting: Option<Accounting>,
    reserved: Option<Arc<Attempt>>,
) -> Response {
    let summary_state = state.clone();
    let inference_state = state.clone();
    let summary_model = model.clone();
    let inference_model = model.clone();
    stream_response_with(
        state,
        request,
        model,
        move |request| {
            Box::pin(async move { summarize(&summary_state, request, &summary_model).await })
        },
        move |mut request| {
            Box::pin(async move {
                Ok(pipeline::events(
                    &inference_state,
                    &mut request,
                    &inference_model,
                    CallType::Inference,
                    accounting,
                    reserved,
                )
                .await?
                .boxed())
            })
        },
    )
}

fn stream_response_with(
    state: SharedState,
    request: CanonicalRequest,
    model: RaycastRawModel,
    summarize: impl FnOnce(CanonicalRequest) -> BoxFuture<'static, Result<String, GatewayError>>
    + Send
    + 'static,
    infer: impl FnOnce(
        CanonicalRequest,
    )
        -> BoxFuture<'static, Result<BoxStream<'static, CanonicalEvent>, GatewayError>>
    + Send
    + 'static,
) -> Response {
    let mut encoder = StreamEncoder::new(
        format!("resp_{}", new_uuid()),
        request.model.clone(),
        unix_secs(),
    );
    encoder.set_custom(custom_names(&request.tools));
    let frames = stream! {
        yield to_event(&encoder.created());
        if request.compaction_trigger {
            // Codex-driven compaction: summarize the whole history into one
            // `compaction` item; no inference follows.
            let messages = request.messages.clone();
            match compact::summarize_messages(&request, messages, summarize).await {
                Ok(summary) => {
                    for frame in encoder.compaction(summary) {
                        yield to_event(&frame);
                    }
                }
                Err(error) => { encoder.push(stream_error(error)); }
            }
            for frame in encoder.finalize() {
                yield to_event(&frame);
            }
            return;
        }
        let plan = compact::plan(&state.compact, &request, &model).await;
        let compacting = !matches!(plan, compact::Compaction::NotNeeded);
        if compacting {
            for frame in encoder.push(CanonicalEvent::ReasoningDelta("正在压缩上下文…\n".into())) {
                yield to_event(&frame);
            }
        }
        let result = compact::apply(&state.compact, request, plan, summarize).await;
        match result {
            Ok(request) => {
                if compacting {
                    for frame in encoder.push(CanonicalEvent::ReasoningDelta("上下文压缩完成，继续处理任务。\n".into())) {
                        yield to_event(&frame);
                    }
                    for frame in encoder.close_current() {
                        yield to_event(&frame);
                    }
                }
                match infer(request).await {
                    Ok(events) => {
                        let mut events = std::pin::pin!(events);
                        while let Some(event) = events.next().await {
                            let terminal = matches!(event, CanonicalEvent::Finish { .. } | CanonicalEvent::Error { .. });
                            for frame in encoder.push(event) {
                                yield to_event(&frame);
                            }
                            if terminal { break; }
                        }
                    }
                    Err(error) => { encoder.push(stream_error(error)); }
                }
            }
            Err(error) => { encoder.push(stream_error(error)); }
        }
        for frame in encoder.finalize() {
            yield to_event(&frame);
        }
    };
    Sse::new(crate::server::middleware::scoped_body(frames))
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn stream_error(error: GatewayError) -> CanonicalEvent {
    let (status, message) = error.status_and_message();
    CanonicalEvent::Error {
        status: status.as_u16(),
        message,
    }
}

/// Run one plain completion through the upstream and return its text — used
/// for the compact summarization call.
async fn summarize(
    state: &SharedState,
    mut request: crate::core::request::CanonicalRequest,
    model: &RaycastRawModel,
) -> Result<String, GatewayError> {
    let events =
        pipeline::events(state, &mut request, model, CallType::Compact, None, None).await?;
    let mut events = std::pin::pin!(events);
    let mut text = String::new();
    while let Some(event) = events.next().await {
        match event {
            CanonicalEvent::TextDelta(delta) => text.push_str(&delta),
            CanonicalEvent::Finish { .. } => break,
            CanonicalEvent::Error { status, message } => {
                return Err(GatewayError::Upstream { status, message });
            }
            _ => {}
        }
    }
    Ok(text)
}

#[cfg(test)]
#[path = "../../../../tests/unit/server/handlers/inference/responses.rs"]
mod tests;
