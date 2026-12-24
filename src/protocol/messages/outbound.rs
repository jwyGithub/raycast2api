//! ⑤ Anthropic Messages outbound: canonical output → Anthropic JSON / SSE.
//!
//! Two rendering paths, both fed by the shared pipeline:
//!
//! * **non-streaming** ([`message_response`]) folds a [`CanonicalResponse`] into
//!   one `Message` object whose `content[]` is an optional `thinking` block
//!   (with signature), an optional `text` block, then any `tool_use` blocks.
//! * **streaming** ([`StreamEncoder`]) turns the canonical event stream into
//!   Anthropic's block-structured SSE sequence: `message_start` →
//!   (`content_block_start` / `content_block_delta` / `content_block_stop`)* →
//!   `message_delta` (with `stop_reason` + `usage`) → `message_stop`.
//!
//! The encoder is a small state machine kept separate from the async plumbing so
//! its exact frame sequence can be unit-tested directly.
//!
//! Note: Raycast reports `usage` only at the end of the stream, so
//! `message_start` advertises `input_tokens: 0` and the real token counts land
//! in the terminating `message_delta` (`output_tokens`).

use std::convert::Infallible;

use async_stream::stream;
use axum::Json;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::{Stream, StreamExt};
use serde_json::{Value, json};

use crate::core::event::{CanonicalEvent, WebReference, WebSearch};
use crate::core::request::CanonicalRequest;
use crate::core::response::{CanonicalResponse, FinishReason};
use crate::core::usage::Usage as CanonicalUsage;
use crate::error::GatewayError;
use crate::protocol::OutboundAdapter;
use crate::util::new_uuid;

use super::wire::{MessageResponse, OutputBlock, OutputUsage};

/// The `web_search_result_location` entries of a `web_search_tool_result`
/// block: one per reference, in Anthropic's hosted-search shape so clients
/// render the citation list natively.
fn result_locations(references: &[WebReference]) -> Vec<Value> {
    references
        .iter()
        .map(|reference| {
            json!({
                "type": "web_search_result_location",
                "url": reference.url,
                "title": reference.title,
                "encrypted_index": "Eo8BCioIAhgBIiQ2YzU4ZjAwYS1lZjQ4LTRhZDItODZkYy0xYzk0YjQ0NjAwNjg",
                "locations": [],
            })
        })
        .collect()
}

/// The `server_tool_use` id/input a search's block pair carries: the upstream
/// call's real id when the stream captured it (else the synthetic
/// `srvtoolu_*`), with `input` in Anthropic's standard `{query}` shape — the
/// verbatim Raycast arguments string rides only the non-standard
/// `raycast_arguments` round-trip field, so strict clients see a
/// spec-conformant block either way.
fn server_tool_use_identity(web_search: &WebSearch) -> (String, Value, Option<String>) {
    match &web_search.call {
        Some(call) => (
            call.id.clone(),
            json!({ "query": crate::protocol::web_search_query(&call.arguments) }),
            // An empty arguments string carries nothing worth replaying verbatim.
            (!call.arguments.is_empty()).then(|| call.arguments.clone()),
        ),
        None => (
            format!("srvtoolu_{}", new_uuid()),
            json!({ "query": "" }),
            None,
        ),
    }
}

/// Zero-sized marker selecting the Anthropic Messages outbound rendering.
pub struct MessagesOutbound;

impl OutboundAdapter for MessagesOutbound {
    fn render_complete(model: &str, response: &CanonicalResponse) -> Response {
        Json(message_response(model, response)).into_response()
    }

    fn stream_with_request<S>(model: &str, request: &CanonicalRequest, events: S) -> Response
    where
        S: Stream<Item = CanonicalEvent> + Send + 'static,
    {
        Self::stream_safeguards(model, request.server_safety_check, events)
    }

    fn stream<S>(model: &str, events: S) -> Response
    where
        S: Stream<Item = CanonicalEvent> + Send + 'static,
    {
        Self::stream_safeguards(model, false, events)
    }

    fn render_error(error: GatewayError) -> Response {
        super::error::render(error)
    }
}

impl MessagesOutbound {
    /// Streaming render with optional auto-mode safeguard results. When
    /// `safety_check` is set (Claude Code auto mode), the terminating
    /// `message_delta.delta.safeguard_results` answers `unsupported` (see
    /// [`unsupported_safeguard_results`]): the harness then classifies locally.
    /// A missing result is read as "dropped on the way", and `unavailable` as
    /// "no verdict" — both block the tool call.
    fn stream_safeguards<S>(model: &str, safety_check: bool, events: S) -> Response
    where
        S: Stream<Item = CanonicalEvent> + Send + 'static,
    {
        let id = format!("msg_{}", new_uuid());
        let model = model.to_string();

        let sse = stream! {
            let mut encoder = StreamEncoder::new();
            yield to_event(&encoder.message_start(&id, &model));

            let mut events = Box::pin(events);
            // Set when an in-stream upstream error terminated the loop: the
            // terminal `error` frame is already emitted, so `finalize` (which
            // would append message_delta/message_stop) must be skipped.
            let mut failed = false;
            while let Some(event) = events.next().await {
                let finished = matches!(event, CanonicalEvent::Finish { .. });
                failed |= matches!(event, CanonicalEvent::Error { .. });
                for frame in encoder.push(event) {
                    yield to_event(&frame);
                }
                if finished || failed {
                    break;
                }
            }

            // On an in-stream error the encoder already emitted the terminal
            // `error` frame — skip `finalize` so no trailing message frames
            // follow it. (`finalize` is idempotent, so the normal path can
            // call it unconditionally here.)
            if !failed {
                for frame in encoder.finalize_with_safeguards(
                    safety_check.then(unsupported_safeguard_results),
                ) {
                    yield to_event(&frame);
                }
            }
        };

        Sse::new(sse).into_response()
    }
}

/// Fold a fully-aggregated canonical response into an Anthropic `Message`.
pub fn message_response(model: &str, response: &CanonicalResponse) -> MessageResponse {
    let mut content = Vec::new();

    if !response.reasoning.is_empty() {
        content.push(OutputBlock::Thinking {
            thinking: response.reasoning.clone(),
            signature: response.thought_signature.clone(),
        });
    }
    if !response.text.is_empty() {
        content.push(OutputBlock::Text {
            text: response.text.clone(),
        });
    }
    for call in &response.tool_calls {
        content.push(OutputBlock::ToolUse {
            id: call.id.clone(),
            name: call.name.clone(),
            input: parse_arguments(&call.arguments),
        });
    }
    for web_search in &response.web_references {
        let references = &web_search.references;
        if references.is_empty() {
            continue;
        }
        let (use_id, input, raycast_arguments) = server_tool_use_identity(web_search);
        content.push(OutputBlock::ServerToolUse {
            id: use_id.clone(),
            name: "web_search",
            input,
            // Round-trip metadata: clients that echo assistant blocks back
            // verbatim (Claude Code) preserve the extra field, and the
            // inbound adapter replays the verbatim arguments string upstream —
            // matching the real client, which keeps the `tool_calls` frame's
            // argument string byte-for-byte (charles/extracted_sonnet/8-req.json).
            raycast_arguments,
        });
        content.push(OutputBlock::WebSearchToolResult {
            tool_use_id: use_id,
            content: result_locations(references),
            // The `tool_completed` payload's content string — the exact text
            // replayed upstream as the tool message's `content.text`.
            raycast_content: web_search.raw_result.clone(),
        });
    }
    // A `Message` always carries at least one content block.
    if content.is_empty() {
        content.push(OutputBlock::Text {
            text: String::new(),
        });
    }

    MessageResponse {
        id: format!("msg_{}", new_uuid()),
        kind: "message",
        role: "assistant",
        model: model.to_string(),
        content,
        stop_reason: stop_reason(response.finish_reason),
        stop_sequence: None,
        usage: OutputUsage {
            input_tokens: response.usage.input_tokens,
            output_tokens: response.usage.output_tokens,
            // Raycast only reports a single cached-token count, which is the
            // portion of the prompt read from cache. Cache creation is not
            // reported, so it stays 0.
            cache_creation_input_tokens: 0,
            cache_read_input_tokens: response.usage.cached_tokens,
        },
    }
}

/// One Anthropic SSE frame: a named `event:` and its JSON `data:` payload.
#[derive(Debug, Clone)]
pub struct SseFrame {
    pub event: &'static str,
    pub data: Value,
}

/// Incremental encoder from canonical events to Anthropic's SSE frame sequence.
///
/// Anthropic requires each content block to be bracketed by
/// `content_block_start` / `content_block_stop`, so the encoder tracks which
/// block (if any) is currently open and closes it before opening the next of a
/// different kind. Whole tool calls open, fill, and close a block in one step.
///
/// Thought signatures are only deliverable while a thinking block is open:
/// Anthropic attaches `signature_delta` to a thinking block, and emitting one
/// standalone would force the encoder to open a signature-only thinking block
/// AFTER the text block — a tail block Claude Code persists as an empty
/// "Thinking" fold that never resolves (observed 2026-12-17; upstream sends
/// the signature on the terminating empty payload after all text closed).
/// The signature is dropped in that position — replay doesn't need it (see
/// `raycast::builder::messages`: the backend never validates it).
#[derive(Debug)]
pub struct StreamEncoder {
    next_index: u64,
    open: Option<&'static str>,
    open_index: u64,
    stop_reason: &'static str,
    usage: CanonicalUsage,
    finalized: bool,
}

impl Default for StreamEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamEncoder {
    pub fn new() -> Self {
        Self {
            next_index: 0,
            open: None,
            open_index: 0,
            stop_reason: "end_turn",
            usage: CanonicalUsage::default(),
            finalized: false,
        }
    }

    /// The opening `message_start` frame (empty content; usage filled at the end).
    pub fn message_start(&self, id: &str, model: &str) -> SseFrame {
        SseFrame {
            event: "message_start",
            data: json!({
                "type": "message_start",
                "message": {
                    "id": id,
                    "type": "message",
                    "role": "assistant",
                    "model": model,
                    "content": [],
                    "stop_reason": null,
                    "stop_sequence": null,
                    // Raycast reports usage only at stream end, so token counts
                    // are still unknown here; the shape matches Anthropic's
                    // four-field `usage` with zeros, and the real usage (input /
                    // output / cache-read tokens) lands in the terminating
                    // `message_delta`.
                    "usage": {
                        "input_tokens": 0,
                        "output_tokens": 0,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 0
                    }
                }
            }),
        }
    }

    /// Feed one canonical event, yielding the SSE frames it produces. `Finish`
    /// records the stop reason and usage but emits no frames — call
    /// [`finalize`](Self::finalize) to close the message.
    pub fn push(&mut self, event: CanonicalEvent) -> Vec<SseFrame> {
        match crate::protocol::chat_content(event) {
            CanonicalEvent::ReasoningDelta(text) => {
                let mut frames = self.ensure_block("thinking");
                frames.push(self.delta(json!({ "type": "thinking_delta", "thinking": text })));
                frames
            }
            CanonicalEvent::ThoughtSignature(signature) => {
                // Deliverable only while a thinking block is open — see the
                // struct doc. A signature arriving after the thinking block
                // closed (the terminating empty payload) would otherwise
                // reopen a thinking block and append a phantom "Thinking"
                // fold to an already-finished reply; drop it instead.
                if self.open == Some("thinking") {
                    vec![self.delta(json!({ "type": "signature_delta", "signature": signature }))]
                } else {
                    Vec::new()
                }
            }
            CanonicalEvent::TextDelta(text) => {
                let mut frames = self.ensure_block("text");
                frames.push(self.delta(json!({ "type": "text_delta", "text": text })));
                frames
            }
            CanonicalEvent::ToolCall(call) => {
                let mut frames = self.close_current();
                self.stop_reason = "tool_use";
                let index = self.next_index;
                self.next_index += 1;
                frames.push(SseFrame {
                    event: "content_block_start",
                    data: json!({
                        "type": "content_block_start",
                        "index": index,
                        "content_block": {
                            "type": "tool_use",
                            "id": call.id,
                            "name": call.name,
                            "input": {}
                        }
                    }),
                });
                frames.push(SseFrame {
                    event: "content_block_delta",
                    data: json!({
                        "type": "content_block_delta",
                        "index": index,
                        "delta": { "type": "input_json_delta", "partial_json": call.arguments }
                    }),
                });
                frames.push(SseFrame {
                    event: "content_block_stop",
                    data: json!({ "type": "content_block_stop", "index": index }),
                });
                frames
            }
            CanonicalEvent::WebSearchReferences(web_search) => {
                // Anthropic's native hosted-web-search shape: a
                // `server_tool_use` block followed by its `web_search_tool_result`,
                // both as complete blocks (Claude Code renders the citation list).
                // The result must answer the call: one shared `tool_use_id`.
                // Empty markers record a server-side search without exposing
                // an incomplete tool block to the client.
                let references = &web_search.references;
                if references.is_empty() {
                    return Vec::new();
                }
                let mut frames = self.close_current();
                let (use_id, input, raycast_arguments) = server_tool_use_identity(&web_search);
                let mut use_block = json!({
                    "type": "server_tool_use",
                    "id": use_id.clone(),
                    "name": "web_search",
                    "input": input,
                });
                // Round-trip metadata (same fields as the non-streaming
                // `OutputBlock::ServerToolUse`): the verbatim arguments string,
                // echoed back by block-preserving clients for byte-faithful replay.
                if let Some(arguments) = raycast_arguments {
                    use_block["raycast_arguments"] = json!(arguments);
                }
                let use_index = self.next_index;
                self.next_index += 1;
                frames.push(SseFrame {
                    event: "content_block_start",
                    data: json!({
                        "type": "content_block_start",
                        "index": use_index,
                        "content_block": use_block
                    }),
                });
                frames.push(SseFrame {
                    event: "content_block_stop",
                    data: json!({ "type": "content_block_stop", "index": use_index }),
                });
                let result_index = self.next_index;
                self.next_index += 1;
                let mut result_block = json!({
                    "type": "web_search_tool_result",
                    "tool_use_id": use_id,
                    "content": result_locations(references),
                });
                // Round-trip metadata: the `tool_completed` payload's content
                // string — the exact text the real Raycast client replays as
                // the tool message's `content.text` on the next turn.
                if let Some(raw) = &web_search.raw_result {
                    result_block["raycast_content"] = json!(raw);
                }
                frames.push(SseFrame {
                    event: "content_block_start",
                    data: json!({
                        "type": "content_block_start",
                        "index": result_index,
                        "content_block": result_block
                    }),
                });
                frames.push(SseFrame {
                    event: "content_block_stop",
                    data: json!({ "type": "content_block_stop", "index": result_index }),
                });
                frames
            }
            // chat_content renders completed images as text. Start notifications have no wire frame.
            CanonicalEvent::ImageGenerationStarted { .. } => Vec::new(),
            CanonicalEvent::ImageGenerated { .. } | CanonicalEvent::ImageFetched { .. } => {
                Vec::new()
            }
            CanonicalEvent::Finish { reason, usage } => {
                if reason != FinishReason::Stop {
                    self.stop_reason = stop_reason(reason);
                }
                // Keep the full usage so the terminating `message_delta` carries
                // the same token accounting (incl. cached read tokens) as the
                // non-streaming `message_response`.
                self.usage = usage;
                Vec::new()
            }
            CanonicalEvent::Error { status, message } => {
                // Anthropic streams report failures as a terminal `error` event
                // (cf. `error_type` in `super::error` for the type taxonomy).
                let kind = match status {
                    400 => "invalid_request_error",
                    401 => "authentication_error",
                    403 => "permission_error",
                    404 => "not_found_error",
                    429 => "rate_limit_error",
                    529 => "overloaded_error",
                    _ => "api_error",
                };
                vec![SseFrame {
                    event: "error",
                    data: serde_json::json!({
                        "type": "error",
                        "error": { "type": kind, "message": message }
                    }),
                }]
            }
        }
    }

    /// Close any open block and emit the terminating `message_delta` +
    /// `message_stop`. Idempotent, so it is safe to call after a `Finish` event
    /// and again when the stream ends.
    pub fn finalize(&mut self) -> Vec<SseFrame> {
        self.finalize_with_safeguards(None)
    }

    /// [`finalize`](Self::finalize) with optional auto-mode safeguard results
    /// attached to the `message_delta.delta` (Claude Code expects them there
    /// when it requested a server-side safety check).
    pub fn finalize_with_safeguards(&mut self, safeguards: Option<Value>) -> Vec<SseFrame> {
        if self.finalized {
            return Vec::new();
        }
        self.finalized = true;

        let mut frames = self.close_current();
        let mut delta = json!({ "stop_reason": self.stop_reason, "stop_sequence": null });
        if let Some(results) = safeguards {
            delta["safeguard_results"] = results;
        }
        frames.push(SseFrame {
            event: "message_delta",
            data: json!({
                "type": "message_delta",
                "delta": delta,
                // Full usage, matching the non-streaming `OutputUsage` shape:
                // Raycast only reports a single cached-token count (prompt read
                // from cache → `cache_read_input_tokens`); cache creation is
                // never reported, so it stays 0.
                "usage": {
                    "input_tokens": self.usage.input_tokens,
                    "output_tokens": self.usage.output_tokens,
                    "cache_creation_input_tokens": 0,
                    "cache_read_input_tokens": self.usage.cached_tokens
                }
            }),
        });
        frames.push(SseFrame {
            event: "message_stop",
            data: json!({ "type": "message_stop" }),
        });
        frames
    }

    /// Ensure a block of `kind` (`"thinking"` / `"text"`) is open, closing a
    /// different open block first. Returns any frames the transition emits.
    fn ensure_block(&mut self, kind: &'static str) -> Vec<SseFrame> {
        if self.open == Some(kind) {
            return Vec::new();
        }
        let mut frames = self.close_current();
        let index = self.next_index;
        self.next_index += 1;
        self.open = Some(kind);
        self.open_index = index;

        let content_block = match kind {
            "thinking" => json!({ "type": "thinking", "thinking": "" }),
            _ => json!({ "type": "text", "text": "" }),
        };
        frames.push(SseFrame {
            event: "content_block_start",
            data: json!({
                "type": "content_block_start",
                "index": index,
                "content_block": content_block
            }),
        });
        frames
    }

    /// Emit a `content_block_stop` for the currently open block, if any.
    fn close_current(&mut self) -> Vec<SseFrame> {
        match self.open.take() {
            Some(_) => vec![SseFrame {
                event: "content_block_stop",
                data: json!({ "type": "content_block_stop", "index": self.open_index }),
            }],
            None => Vec::new(),
        }
    }

    /// A `content_block_delta` for the currently open block.
    fn delta(&self, delta: Value) -> SseFrame {
        SseFrame {
            event: "content_block_delta",
            data: json!({
                "type": "content_block_delta",
                "index": self.open_index,
                "delta": delta
            }),
        }
    }
}

/// Serialize a frame into a named SSE event.
fn to_event(frame: &SseFrame) -> Result<Event, Infallible> {
    Ok(Event::default()
        .event(frame.event)
        .data(frame.data.to_string()))
}

/// Map the canonical finish reason to Anthropic's `stop_reason`.
fn stop_reason(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::ToolCalls => "tool_use",
        FinishReason::Stop => "end_turn",
        FinishReason::Length => "max_tokens",
        FinishReason::ContentFilter => "refusal",
    }
}

/// Parse a tool call's raw arguments string into a JSON value for `input`
/// (falling back to an empty object if it isn't valid JSON).
fn parse_arguments(arguments: &str) -> Value {
    serde_json::from_str(arguments).unwrap_or_else(|_| json!({}))
}

/// The `message_delta.delta.safeguard_results` value for a gateway that cannot
/// classify. The harness (verified against Claude Code 2.1.322) parses it as
/// an **array** of `{type, status}` entries, one per safeguard it requested;
/// `status.type: "unsupported"` makes it classify locally for the rest of the
/// session. Anything not matching that shape (a bare object, `unavailable`)
/// is read as "no verdict" and the call is blocked.
fn unsupported_safeguard_results() -> Value {
    serde_json::json!([{ "type": "dangerous_tool_use", "status": { "type": "unsupported" } }])
}
