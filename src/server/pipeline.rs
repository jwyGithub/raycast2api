//! Admit canonical requests, prepare the shared upstream event stream, and render client responses.
//! Responses streaming can open before compaction and uses the same `events` path for inference.

use axum::response::Response;
use futures_util::{Stream, StreamExt};
use std::sync::Arc;

use crate::core::event::CanonicalEvent;
use crate::core::request::CanonicalRequest;
use crate::core::response::CanonicalResponse;
use crate::error::GatewayError;
use crate::key::{Accounting, Permit};
use crate::protocol::OutboundAdapter;
use crate::raycast::builder::ModelAbilities;
use crate::raycast::builder::build_chat_request;
use crate::raycast::capabilities::model_vision_formats;
use crate::raycast::usage::CachePricing;
use crate::raycast::wire::RaycastRawModel;
use crate::statistics::{Attempt, CallContext, CallType, REQUEST_CONTEXT};

use super::compact::{self, UsageKey};
use super::state::SharedState;

/// Drive one canonical request all the way to a response rendered in the
/// protocol selected by outbound adapter `O`.
pub(crate) async fn run<O: OutboundAdapter>(
    state: &SharedState,
    mut request: CanonicalRequest,
    model: &RaycastRawModel,
    accounting: Option<Accounting>,
) -> Result<Response, GatewayError> {
    let events = events(
        state,
        &mut request,
        model,
        CallType::Inference,
        accounting,
        None,
    )
    .await?;
    let client_model = request.model.clone();

    if request.stream {
        Ok(O::stream_with_request(&client_model, &request, events))
    } else {
        match aggregate(events).await {
            Ok(aggregated) => Ok(O::render_complete_with_tools(
                &client_model,
                &request.tools,
                &aggregated,
            )),
            // The upstream failed inside its 200 stream — render the error in
            // the client protocol's own envelope with the real status.
            Err(error) => Ok(O::render_error(error)),
        }
    }
}

pub(crate) async fn admit(
    state: &SharedState,
    request: &mut CanonicalRequest,
) -> Result<(RaycastRawModel, Option<(Permit, Accounting)>), GatewayError> {
    request.filters = state.filters.snapshot();
    let model = state.resolve_model(&request.model).await?;
    let admission = admit_model(state, &model, &request.model, managed_key())?;
    request.resolved_model = (model.id != request.model).then(|| model.id.clone());
    Ok((model, admission))
}

pub(super) fn managed_key() -> Option<crate::key::KeyId> {
    REQUEST_CONTEXT
        .try_with(|context| context.managed_key_id.clone())
        .ok()
        .flatten()
}

pub(super) fn admit_model(
    state: &SharedState,
    model: &RaycastRawModel,
    requested: &str,
    key: Option<crate::key::KeyId>,
) -> Result<Option<(Permit, Accounting)>, GatewayError> {
    key.map(|id| -> Result<_, GatewayError> {
        let (permit, required) = state.api_keys.admit(&id, &model.id, requested)?;
        Ok((
            permit,
            Accounting {
                store: state.api_keys.clone(),
                id,
                required,
            },
        ))
    })
    .transpose()
}

pub(crate) fn hold_permit(response: Response, permit: Option<Permit>) -> Response {
    let Some(permit) = permit else {
        return response;
    };
    let (parts, body) = response.into_parts();
    let stream = async_stream::stream! {
        let _permit = permit;
        let mut chunks = body.into_data_stream();
        while let Some(chunk) = chunks.next().await { yield chunk; }
    };
    Response::from_parts(parts, axum::body::Body::from_stream(stream))
}

pub(crate) async fn run_admitted<O: OutboundAdapter>(
    state: &SharedState,
    mut request: CanonicalRequest,
) -> Result<Response, GatewayError> {
    let (model, admission) = admit(state, &mut request).await?;
    let (permit, accounting) = admission.unzip();
    let response = run::<O>(state, request, &model, accounting).await?;
    Ok(hold_permit(response, permit))
}

/// Reserve the first formal attempt before committing SSE headers. The
/// account is selected later, since compaction may use or rotate accounts.
pub(crate) fn reserve_attempt(
    state: &SharedState,
    request: &CanonicalRequest,
    model: &RaycastRawModel,
    accounting: Option<&Accounting>,
) -> Result<Option<Arc<Attempt>>, GatewayError> {
    let Some(key) = accounting.filter(|key| key.required && !request.compaction_trigger) else {
        return Ok(None);
    };
    let mut call = CallContext::new(request, &model.provider, &model.model, CallType::Inference);
    call.accounting = Some(key.clone());
    Attempt::start(state.statistics.clone(), &call, None)
        .map(Some)
        .ok_or(GatewayError::UsageTrackingUnavailable)
}

/// Open the shared upstream path without choosing a client response renderer.
pub(crate) async fn events(
    state: &SharedState,
    request: &mut CanonicalRequest,
    target: &RaycastRawModel,
    call_type: CallType,
    accounting: Option<Accounting>,
    reserved: Option<Arc<Attempt>>,
) -> Result<impl Stream<Item = CanonicalEvent> + Send + 'static + use<>, GatewayError> {
    let (provider, model) = (&target.provider, &target.model);
    crate::trace_info!(
        "inference",
        "request mapped client_model={} upstream={provider}/{model} messages={} stream={} effort={}",
        request.model,
        request.messages.len(),
        request.stream,
        request
            .reasoning_effort
            .as_ref()
            .map(|e| e.as_str())
            .unwrap_or("-"),
    );
    // Image-generation tool injection is an inference-time mirror of the
    // client preset; the compaction/summarize call is a deliberately plain
    // completion and must not carry the remote tool.
    let mut abilities = ModelAbilities::from_model(target);
    abilities.image_generation &= call_type == CallType::Inference;
    // locale/timezone 先用本机身份占位;dev 网关按账号选代理,真实出口在
    // dispatcher 选号后才知道——send_chat 会按账号出口探测并幂等改写
    // (builder::apply_region),此处不探测。
    let formats = model_vision_formats(target);
    if call_type == CallType::Inference {
        for message in &mut request.messages {
            let before = message.attachments.len();
            message.attachments.retain(|attachment| match attachment {
                crate::core::message::Attachment::Inline { media_type, .. } => {
                    formats.contains(&media_type.as_str())
                }
                crate::core::message::Attachment::Remote { .. } => !formats.is_empty(),
            });
            for _ in message.attachments.len()..before {
                message.text.push(' ');
                message
                    .text
                    .push_str(crate::core::message::IMAGE_OMITTED_PLACEHOLDER);
            }
        }
    }
    let region = state.regions.machine_identity();
    let mut raycast_request = build_chat_request(request, provider, model, &region, abilities);
    raycast_request.image_formats = formats.into_iter().map(str::to_owned).collect();
    let mut call = CallContext::new(request, provider, model, call_type);
    call.accounting = accounting;
    let usage_key = UsageKey::new(request);
    // Upper bound on the plausible real token count of this request (bytes/2
    // ≈ densest real tokenization). Used to clamp the upstream usage at
    // Finish (see track_usage): readings far above the ceiling are polluted
    // by the upstream's server-side web_search turns.
    let wire_ceiling = compact::wire_token_ceiling(request);

    let mut response = match state
        .dispatcher
        .send_chat(&raycast_request, &call, reserved)
        .await
    {
        Ok(response) => response,
        Err(error) => {
            // 选号等步骤可能在发送前失败。实际发送过的请求始终保留最终正文和头。
            state.log.update_upstream(
                &call.request.request_id,
                &serde_json::to_value(&raycast_request).unwrap_or_default(),
            );
            state.health.observe_error(&error);
            return Err(error);
        }
    };

    if request.protocol == crate::core::protocol::Protocol::Messages
        && let Some(pricing) = CachePricing::from_model(target)
    {
        response.extensions_mut().insert(pricing);
    }
    let mut received = Some(call.request.received_at);
    let events = state
        .dispatcher
        .events(response, raycast_request, state.log.clone(), call)
        .inspect(move |event| {
            if let Some(started) = received
                && match event {
                    CanonicalEvent::TextDelta(text) | CanonicalEvent::ReasoningDelta(text) => {
                        !text.is_empty()
                    }
                    CanonicalEvent::ToolCall(_)
                    | CanonicalEvent::ImageGenerated { .. }
                    | CanonicalEvent::ImageFetched { .. } => true,
                    _ => false,
                }
            {
                crate::trace_debug!(
                    "inference",
                    "call={} first_content_us={}",
                    call_type.as_str(),
                    started.elapsed().as_micros()
                );
                received = None;
            }
        });
    Ok(track_usage(state.clone(), usage_key, wire_ceiling, events))
}

// Compatibility with the previously exported dashboard helper.

fn track_usage(
    state: SharedState,
    key: UsageKey,
    wire_ceiling: u64,
    events: impl Stream<Item = CanonicalEvent> + Send + 'static,
) -> impl Stream<Item = CanonicalEvent> + Send + 'static {
    // Stateful wrapper: `web_search_seen` must persist ACROSS events, so the
    // loop lives in one stream! block (a `.then` closure would reset it on
    // every event and the clamp would never fire).
    async_stream::stream! {
        let mut events = std::pin::pin!(events);
        // Set when this stream delivered a server-side web_search payload.
        let mut web_search_seen = false;
        while let Some(mut event) = events.next().await {
            // Only streams that actually ran a server-side web_search can
            // carry polluted usage (the search's internal turns ride the
            // final accounting); clean streams pass usage through untouched.
            if let CanonicalEvent::WebSearchReferences(_) = &event {
                web_search_seen = true;
            }
            if let CanonicalEvent::Finish { usage, .. } = &mut event {
                state.health.mark_working();
                if web_search_seen {
                    // Observed: a ~20K-token request reporting 500K+ input
                    // tokens. Clamp so every consumer — the compaction cache
                    // AND the client's own auto-compact, which would otherwise
                    // re-trigger compaction forever — sees a sane count.
                    let clamped = compact::clamp_input_usage(usage.input_tokens, wire_ceiling);
                    if clamped != usage.input_tokens {
                        usage.input_tokens = clamped;
                        // The original bill no longer describes the clamped input.
                        usage.cache_write_tokens = 0;
                        // Cached tokens ride the same pollution; clamp below
                        // the corrected input count to keep accounting sane.
                        if usage.cached_tokens > clamped {
                            usage.cached_tokens = clamped;
                        }
                    }
                }
                state.compact.record_usage(key, usage.input_tokens).await;
            } else if let CanonicalEvent::Error { status, .. } = &event {
                state.health.observe_upstream_status(*status);
            }
            yield event;
        }
    }
}

/// Consume the whole canonical event stream, folding it into a single
/// [`CanonicalResponse`] for the non-streaming path. An in-stream upstream
/// error aborts the fold with a [`GatewayError::Upstream`].
async fn aggregate(
    events: impl Stream<Item = CanonicalEvent>,
) -> Result<CanonicalResponse, GatewayError> {
    let mut events = std::pin::pin!(events);
    let mut response = CanonicalResponse::default();

    while let Some(event) = events.next().await {
        match crate::protocol::chat_content(event) {
            CanonicalEvent::TextDelta(text) => response.text.push_str(&text),
            CanonicalEvent::ReasoningDelta(text) => response.reasoning.push_str(&text),
            CanonicalEvent::ThoughtSignature(signature) => {
                response.thought_signature = Some(signature)
            }
            CanonicalEvent::ToolCall(call) => response.tool_calls.push(call),
            CanonicalEvent::WebSearchReferences(web_search) => {
                response.web_references.push(web_search)
            }
            // chat_content renders image results as text. The start marker carries no content.
            CanonicalEvent::ImageGenerationStarted { .. } => {}
            CanonicalEvent::ImageGenerated { .. } | CanonicalEvent::ImageFetched { .. } => {}
            CanonicalEvent::Finish { reason, usage } => {
                response.finish_reason = reason;
                response.usage = usage;
            }
            CanonicalEvent::Error { status, message } => {
                return Err(GatewayError::Upstream { status, message });
            }
        }
    }

    Ok(response)
}

#[cfg(test)]
#[path = "../../tests/unit/server/pipeline.rs"]
mod tests;
