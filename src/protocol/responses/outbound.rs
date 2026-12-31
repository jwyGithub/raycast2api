//! ⑤ OpenAI Responses outbound: canonical output → Responses JSON / SSE.
//!
//! Two rendering paths, both fed by the shared pipeline:
//!
//! * **non-streaming** ([`response_object`]) folds a [`CanonicalResponse`] into
//!   one `response` object whose `output[]` is an optional `reasoning` item, an
//!   optional assistant `message` (one `output_text` part), then any
//!   `function_call` items.
//! * **streaming** ([`StreamEncoder`]) turns the canonical event stream into
//!   the Responses typed-event sequence: `response.created` →
//!   per-item (`output_item.added` → deltas → `output_item.done`)* →
//!   `response.completed` (carrying the fully assembled response + usage).
//!
//! The encoder is a small state machine kept separate from the async plumbing so
//! its exact frame sequence can be unit-tested directly. Every event carries a
//! monotonically increasing `sequence_number`, as Responses clients expect.
//!
//! Note: Raycast reports `usage` only at the end of the stream, so
//! `response.created` advertises `usage: null` and the real token counts land in
//! the terminating `response.completed`.

mod stream;

pub use stream::{SseFrame, StreamEncoder};

use std::collections::HashSet;
use std::convert::Infallible;

use async_stream::stream;
use axum::Json;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::{Stream, StreamExt};
use serde_json::{Value, json};

use crate::core::event::{CanonicalEvent, WebSearch};
use crate::core::response::{CanonicalResponse, FinishReason};
use crate::core::tools::ToolDef;
use crate::error::GatewayError;
use crate::protocol::{OutboundAdapter, render_references_markdown};
use crate::util::{new_uuid, unix_secs};

use super::wire::{
    InputTokensDetails, OutputContent, OutputItem, ResponseObject, ResponseUsage, SummaryPart,
};

/// Zero-sized marker selecting the OpenAI Responses outbound rendering.
pub struct ResponsesOutbound;

impl OutboundAdapter for ResponsesOutbound {
    fn render_complete(model: &str, response: &CanonicalResponse) -> Response {
        Json(response_object(model, response)).into_response()
    }

    /// Freeform (`custom`) tool calls render as `custom_tool_call` items with
    /// the raw text `input`, so clients like codex execute them natively.
    fn render_complete_with_tools(
        model: &str,
        tools: &[ToolDef],
        response: &CanonicalResponse,
    ) -> Response {
        Json(response_object_with_tools(
            model,
            &custom_names(tools),
            response,
        ))
        .into_response()
    }

    fn stream<S>(model: &str, events: S) -> Response
    where
        S: Stream<Item = CanonicalEvent> + Send + 'static,
    {
        Self::stream_impl(model, HashSet::new(), events)
    }

    fn stream_with_tools<S>(model: &str, tools: &[ToolDef], events: S) -> Response
    where
        S: Stream<Item = CanonicalEvent> + Send + 'static,
    {
        Self::stream_impl(model, custom_names(tools), events)
    }

    fn render_error(error: GatewayError) -> Response {
        super::error::render(error)
    }
}

impl ResponsesOutbound {
    fn stream_impl<S>(model: &str, custom: HashSet<String>, events: S) -> Response
    where
        S: Stream<Item = CanonicalEvent> + Send + 'static,
    {
        let id = format!("resp_{}", new_uuid());
        let created_at = unix_secs();
        let model = model.to_string();

        let sse = stream! {
            let mut encoder = StreamEncoder::new(id, model, created_at);
            encoder.set_custom(custom);
            yield to_event(&encoder.created());

            let mut events = Box::pin(events);
            while let Some(event) = events.next().await {
                let finished = matches!(event, CanonicalEvent::Finish { .. });
                let failed = matches!(event, CanonicalEvent::Error { .. });
                for frame in encoder.push(event) {
                    yield to_event(&frame);
                }
                if finished || failed {
                    break;
                }
            }

            for frame in encoder.finalize() {
                yield to_event(&frame);
            }
        };

        Sse::new(sse).into_response()
    }
}

/// Fold a fully-aggregated canonical response into a Responses `response` object.
pub fn response_object(model: &str, response: &CanonicalResponse) -> ResponseObject {
    response_object_with_tools(model, &HashSet::new(), response)
}

/// [`response_object`] knowing which tools are freeform (`custom`): their
/// calls render as `custom_tool_call` items with the raw text `input`.
pub fn response_object_with_tools(
    model: &str,
    custom: &HashSet<String>,
    response: &CanonicalResponse,
) -> ResponseObject {
    let mut output = Vec::new();

    if !response.reasoning.is_empty() {
        output.push(OutputItem::Reasoning {
            id: format!("rs_{}", new_uuid()),
            summary: vec![SummaryPart::SummaryText {
                text: response.reasoning.clone(),
            }],
        });
    }
    if !response.text.is_empty() {
        output.push(message_item(response.text.clone()));
    }
    for web_search in &response.web_references {
        if web_search.references.is_empty() {
            continue;
        }
        output.push(web_search_item(web_search));
        // The citation list itself renders as markdown, mirroring the
        // streaming path, so the sources stay visible in any client.
        output.push(message_item(render_references_markdown(
            &web_search.references,
        )));
    }
    for call in &response.tool_calls {
        if custom.contains(&call.name) {
            output.push(OutputItem::CustomToolCall {
                id: format!("ctc_{}", new_uuid()),
                call_id: call.id.clone(),
                name: call.name.clone(),
                input: custom_input(&call.arguments),
                status: "completed",
            });
        } else {
            output.push(OutputItem::FunctionCall {
                id: format!("fc_{}", new_uuid()),
                call_id: call.id.clone(),
                name: call.name.clone(),
                arguments: call.arguments.clone(),
                status: "completed",
            });
        }
    }
    // A completed response always carries at least one output item.
    if output.is_empty() {
        output.push(message_item(String::new()));
    }

    let incomplete = incomplete_reason(response.finish_reason);
    if incomplete.is_some() {
        for item in &mut output {
            if let OutputItem::Message { status, .. } = item {
                *status = "incomplete";
            }
        }
    }
    ResponseObject {
        id: format!("resp_{}", new_uuid()),
        object: "response",
        created_at: unix_secs(),
        status: if incomplete.is_some() {
            "incomplete"
        } else {
            "completed"
        },
        incomplete_details: incomplete.map(|reason| json!({"reason":reason})),
        model: model.to_string(),
        output,
        usage: map_usage(response.usage),
    }
}

fn web_search_item(search: &WebSearch) -> OutputItem {
    let query = search
        .call
        .as_ref()
        .map(|call| crate::protocol::web_search_query(&call.arguments))
        .unwrap_or_default();
    OutputItem::WebSearchCall {
        id: format!("ws_{}", new_uuid()),
        status: "completed",
        action: json!({ "type": "search", "query": query }),
    }
}

fn compaction_item(summary: String) -> Value {
    json!({
        "id": format!("cmp_{}", new_uuid()),
        "type": "compaction",
        "encrypted_content": summary,
    })
}

/// 压缩请求只有一个完整输出项，沿用流式终帧的响应结构和零用量。
pub(crate) fn compaction_response(model: &str, summary: String) -> Value {
    response_snapshot(
        &format!("resp_{}", new_uuid()),
        model,
        unix_secs(),
        "completed",
        &[compaction_item(summary)],
        Some(ResponseUsage::default()),
    )
}

fn response_snapshot(
    id: &str,
    model: &str,
    created_at: u64,
    status: &str,
    output: &[Value],
    usage: Option<ResponseUsage>,
) -> Value {
    json!({
        "id": id,
        "object": "response",
        "created_at": created_at,
        "status": status,
        "model": model,
        "output": output,
        "usage": usage,
    })
}

/// A completed assistant `message` item wrapping `text` in one `output_text` part.
fn message_item(text: String) -> OutputItem {
    OutputItem::Message {
        id: format!("msg_{}", new_uuid()),
        status: "completed",
        role: "assistant",
        content: vec![OutputContent::OutputText {
            text,
            annotations: Vec::new(),
        }],
    }
}

fn incomplete_reason(reason: FinishReason) -> Option<&'static str> {
    match reason {
        FinishReason::Length => Some("max_output_tokens"),
        FinishReason::ContentFilter => Some("content_filter"),
        _ => None,
    }
}

/// Derive the Responses usage block (with `total_tokens`) from canonical usage.
/// Shared by the non-streaming response and the streaming `response.completed`
/// frame so both paths report identical token accounting. `input_tokens_details`
/// is attached only when the provider reported cached tokens, keeping the common
/// response's three-field usage shape unchanged.
fn map_usage(usage: crate::core::usage::Usage) -> ResponseUsage {
    ResponseUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        total_tokens: usage.input_tokens.saturating_add(usage.output_tokens),
        input_tokens_details: (usage.cached_tokens > 0).then_some(InputTokensDetails {
            cached_tokens: usage.cached_tokens,
        }),
    }
}

/// The names of the freeform (`custom`) tools among a request's definitions.
pub(crate) fn custom_names(tools: &[ToolDef]) -> HashSet<String> {
    tools
        .iter()
        .filter_map(|tool| match tool {
            ToolDef::Custom { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect()
}

/// Unwrap a freeform tool's raw text from the bridged single-`input` JSON
/// arguments; anything that isn't `{"input": "..."}` passes through as-is.
fn custom_input(arguments: &str) -> String {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|v| v.get("input").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| arguments.to_string())
}

/// Serialize a frame into a named SSE event.
pub(crate) fn to_event(frame: &SseFrame) -> Result<Event, Infallible> {
    Ok(Event::default()
        .event(frame.event)
        .data(frame.data.to_string()))
}
