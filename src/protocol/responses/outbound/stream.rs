//! Responses 的逐项事件编码与终帧组装。一次响应使用一个编码器。

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::core::event::CanonicalEvent;
use crate::core::message::ToolCall;
use crate::core::response::FinishReason;
use crate::protocol::render_references_markdown;
use crate::util::new_uuid;

use super::{
    ResponseUsage, compaction_item, custom_input, incomplete_reason, map_usage, web_search_item,
};

/// One Responses SSE frame: a named `event:` and its JSON `data:` payload.
#[derive(Debug, Clone)]
pub struct SseFrame {
    pub event: &'static str,
    pub data: Value,
}

/// The kind of output item currently being streamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenKind {
    Reasoning,
    Message,
}

/// The output item currently open, accumulating its text for the closing frames.
#[derive(Debug)]
struct OpenItem {
    kind: OpenKind,
    id: String,
    index: u64,
    text: String,
}

/// Incremental encoder from canonical events to the Responses SSE event sequence.
///
/// Responses output is a list of items (`reasoning`, `message`, `function_call`),
/// each bracketed by `output_item.added` / `output_item.done`. The encoder tracks
/// the currently open streaming item (reasoning or message), closing it before a
/// different item begins; whole tool calls open, fill, and close their own item
/// in one step. It accumulates each finalized item so the terminating
/// `response.completed` can carry the fully assembled `output[]`.
#[derive(Debug)]
pub struct StreamEncoder {
    id: String,
    model: String,
    created_at: u64,
    seq: u64,
    next_index: u64,
    open: Option<OpenItem>,
    items: Vec<Value>,
    usage: ResponseUsage,
    finalized: bool,
    /// Set when an in-stream upstream error arrived: `finalize` emits
    /// `response.failed` instead of `response.completed`.
    terminal_error: Option<(u16, String)>,
    finish_reason: FinishReason,
    /// Names of freeform (`custom`) tools: their calls emit
    /// `custom_tool_call` items with the raw text `input`.
    custom: HashSet<String>,
}

impl StreamEncoder {
    pub fn new(id: String, model: String, created_at: u64) -> Self {
        Self {
            id,
            model,
            created_at,
            seq: 0,
            next_index: 0,
            open: None,
            items: Vec::new(),
            usage: ResponseUsage::default(),
            finalized: false,
            terminal_error: None,
            finish_reason: FinishReason::Stop,
            custom: HashSet::new(),
        }
    }

    /// Record the freeform tool names (from the request's tool definitions).
    pub fn set_custom(&mut self, custom: HashSet<String>) {
        self.custom = custom;
    }

    /// The opening `response.created` frame (empty output; usage filled at the end).
    pub fn created(&mut self) -> SseFrame {
        let response = self.response_snapshot("in_progress", None);
        self.frame(
            "response.created",
            json!({ "type": "response.created", "response": response }),
        )
    }

    /// Feed one canonical event, yielding the SSE frames it produces. `Finish`
    /// records usage but emits no frames — call [`finalize`](Self::finalize) to
    /// close the response.
    pub fn push(&mut self, event: CanonicalEvent) -> Vec<SseFrame> {
        match crate::protocol::chat_content(event) {
            CanonicalEvent::ReasoningDelta(text) => {
                let mut frames = self.ensure_open(OpenKind::Reasoning);
                let (id, index) = {
                    let item = self.open.as_mut().expect("reasoning item open");
                    item.text.push_str(&text);
                    (item.id.clone(), item.index)
                };
                frames.push(self.frame(
                    "response.reasoning_summary_text.delta",
                    json!({
                        "type": "response.reasoning_summary_text.delta",
                        "item_id": id,
                        "output_index": index,
                        "summary_index": 0,
                        "delta": text,
                    }),
                ));
                frames
            }
            // Responses has no client-facing thought-signature surface.
            CanonicalEvent::ThoughtSignature(_) => Vec::new(),
            CanonicalEvent::TextDelta(text) => {
                let mut frames = self.ensure_open(OpenKind::Message);
                let (id, index) = {
                    let item = self.open.as_mut().expect("message item open");
                    item.text.push_str(&text);
                    (item.id.clone(), item.index)
                };
                frames.push(self.frame(
                    "response.output_text.delta",
                    json!({
                        "type": "response.output_text.delta",
                        "item_id": id,
                        "output_index": index,
                        "content_index": 0,
                        "delta": text,
                        "logprobs": [],
                    }),
                ));
                frames
            }
            CanonicalEvent::ToolCall(call) => {
                let mut frames = self.close_current();
                if self.custom.contains(&call.name) {
                    frames.extend(self.emit_custom_call(call));
                } else {
                    frames.extend(self.emit_function_call(call));
                }
                frames
            }
            CanonicalEvent::WebSearchReferences(web_search) => {
                // Responses has a wire-native `web_search_call` item; emit it
                // (added → done) so codex shows the hosted-search UI. An
                // Empty markers record a server-side search without exposing
                // an incomplete item to the client.
                if web_search.references.is_empty() {
                    return Vec::new();
                }
                let mut frames = self.emit_whole_item(json!(web_search_item(&web_search)));
                let text = render_references_markdown(&web_search.references);
                frames.extend(self.push(CanonicalEvent::TextDelta(text)));
                frames
            }
            // chat_content renders completed images as text. Start notifications have no wire frame.
            CanonicalEvent::ImageGenerationStarted { .. } => Vec::new(),
            CanonicalEvent::ImageGenerated { .. } | CanonicalEvent::ImageFetched { .. } => {
                Vec::new()
            }
            CanonicalEvent::Finish { reason, usage } => {
                self.finish_reason = reason;
                // Same mapping as the non-streaming response, so the terminating
                // `response.completed` frame carries identical usage (incl.
                // `input_tokens_details.cached_tokens`).
                self.usage = map_usage(usage);
                Vec::new()
            }
            CanonicalEvent::Error { status, message } => {
                // Responses streams report failures via `response.failed`,
                // carrying the standard OpenAI error envelope.
                self.terminal_error = Some((status, message));
                Vec::new()
            }
        }
    }

    /// Emit one whole `compaction` item (Codex `responses_compaction_v2`
    /// expects exactly one) carrying the summary as `encrypted_content`.
    pub fn compaction(&mut self, summary: String) -> Vec<SseFrame> {
        self.emit_whole_item(compaction_item(summary))
    }

    fn emit_whole_item(&mut self, item: Value) -> Vec<SseFrame> {
        let mut frames = self.close_current();
        let index = self.next_index;
        self.next_index += 1;
        frames.push(self.frame(
            "response.output_item.added",
            json!({ "type": "response.output_item.added", "output_index": index, "item": item }),
        ));
        self.items.push(item.clone());
        frames.push(self.frame(
            "response.output_item.done",
            json!({ "type": "response.output_item.done", "output_index": index, "item": item }),
        ));
        frames
    }

    /// Close any open item and emit the terminating `response.completed`
    /// (carrying the assembled `output[]` and usage). Idempotent.
    pub fn finalize(&mut self) -> Vec<SseFrame> {
        if self.finalized {
            return Vec::new();
        }
        self.finalized = true;

        let mut frames = self.close_current();

        // An in-stream upstream error terminates the response as `response.failed`
        // with the standard error envelope instead of `response.completed`.
        if let Some((status, message)) = self.terminal_error.take() {
            let mut response = self.response_snapshot("failed", None);
            response["error"] = json!({
                "message": message,
                "type": "upstream_error",
                "code": status.to_string(),
            });
            frames.push(self.frame(
                "response.failed",
                json!({ "type": "response.failed", "response": response }),
            ));
            return frames;
        }

        let incomplete = incomplete_reason(self.finish_reason);
        let event = if incomplete.is_some() {
            "response.incomplete"
        } else {
            "response.completed"
        };
        let mut response = self.response_snapshot(
            if incomplete.is_some() {
                "incomplete"
            } else {
                "completed"
            },
            Some(self.usage),
        );
        if let Some(reason) = incomplete {
            response["incomplete_details"] = json!({"reason":reason});
        }
        frames.push(self.frame(event, json!({ "type": event, "response": response })));
        frames
    }

    /// Ensure a streaming item of `kind` is open, closing a different open item
    /// first. Returns the frames the transition emits (`output_item.added` plus
    /// the item's opening part frame).
    fn ensure_open(&mut self, kind: OpenKind) -> Vec<SseFrame> {
        if matches!(&self.open, Some(item) if item.kind == kind) {
            return Vec::new();
        }
        let mut frames = self.close_current();

        let index = self.next_index;
        self.next_index += 1;
        let (prefix, item, part) = match kind {
            OpenKind::Reasoning => (
                "rs",
                json!({ "type": "reasoning", "summary": [] }),
                (
                    "response.reasoning_summary_part.added",
                    json!({ "type": "summary_text", "text": "" }),
                ),
            ),
            OpenKind::Message => (
                "msg",
                json!({
                    "type": "message",
                    "status": "in_progress",
                    "role": "assistant",
                    "content": [],
                }),
                (
                    "response.content_part.added",
                    json!({ "type": "output_text", "text": "", "annotations": [] }),
                ),
            ),
        };
        let id = format!("{prefix}_{}", new_uuid());
        self.open = Some(OpenItem {
            kind,
            id: id.clone(),
            index,
            text: String::new(),
        });

        let mut item_value = item;
        if let Value::Object(map) = &mut item_value {
            map.insert("id".into(), json!(id));
        }
        frames.push(self.frame(
            "response.output_item.added",
            json!({
                "type": "response.output_item.added",
                "output_index": index,
                "item": item_value,
            }),
        ));

        let (part_event, part_value) = part;
        let part_frame = match kind {
            OpenKind::Reasoning => json!({
                "type": "response.reasoning_summary_part.added",
                "item_id": id,
                "output_index": index,
                "summary_index": 0,
                "part": part_value,
            }),
            OpenKind::Message => json!({
                "type": "response.content_part.added",
                "item_id": id,
                "output_index": index,
                "content_index": 0,
                "part": part_value,
            }),
        };
        frames.push(self.frame(part_event, part_frame));
        frames
    }

    /// Close the currently open item (if any), emitting its `*.done` part frames
    /// and `output_item.done`, and recording the finalized item for the response.
    pub(crate) fn close_current(&mut self) -> Vec<SseFrame> {
        let item = match self.open.take() {
            Some(item) => item,
            None => return Vec::new(),
        };

        let mut frames = Vec::new();
        let final_item = match item.kind {
            OpenKind::Reasoning => {
                frames.push(self.frame(
                    "response.reasoning_summary_text.done",
                    json!({
                        "type": "response.reasoning_summary_text.done",
                        "item_id": item.id,
                        "output_index": item.index,
                        "summary_index": 0,
                        "text": item.text,
                    }),
                ));
                frames.push(self.frame(
                    "response.reasoning_summary_part.done",
                    json!({
                        "type": "response.reasoning_summary_part.done",
                        "item_id": item.id,
                        "output_index": item.index,
                        "summary_index": 0,
                        "part": { "type": "summary_text", "text": item.text },
                    }),
                ));
                json!({
                    "id": item.id,
                    "type": "reasoning",
                    "summary": [ { "type": "summary_text", "text": item.text } ],
                })
            }
            OpenKind::Message => {
                frames.push(self.frame(
                    "response.output_text.done",
                    json!({
                        "type": "response.output_text.done",
                        "item_id": item.id,
                        "output_index": item.index,
                        "content_index": 0,
                        "text": item.text,
                        "logprobs": [],
                    }),
                ));
                frames.push(self.frame(
                    "response.content_part.done",
                    json!({
                        "type": "response.content_part.done",
                        "item_id": item.id,
                        "output_index": item.index,
                        "content_index": 0,
                        "part": { "type": "output_text", "text": item.text, "annotations": [] },
                    }),
                ));
                json!({
                    "id": item.id,
                    "type": "message",
                    "status": if incomplete_reason(self.finish_reason).is_some() { "incomplete" } else { "completed" },
                    "role": "assistant",
                    "content": [ { "type": "output_text", "text": item.text, "annotations": [] } ],
                })
            }
        };

        self.items.push(final_item.clone());
        frames.push(self.frame(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": item.index,
                "item": final_item,
            }),
        ));
        frames
    }

    /// Emit a whole `function_call` item (added → arguments delta → arguments
    /// done → item done) in one step, recording it for the response.
    fn emit_function_call(&mut self, call: ToolCall) -> Vec<SseFrame> {
        let index = self.next_index;
        self.next_index += 1;
        let id = format!("fc_{}", new_uuid());

        let mut frames = Vec::new();
        frames.push(self.frame(
            "response.output_item.added",
            json!({
                "type": "response.output_item.added",
                "output_index": index,
                "item": {
                    "id": id,
                    "type": "function_call",
                    "status": "in_progress",
                    "call_id": call.id,
                    "name": call.name,
                    "arguments": "",
                },
            }),
        ));
        frames.push(self.frame(
            "response.function_call_arguments.delta",
            json!({
                "type": "response.function_call_arguments.delta",
                "item_id": id,
                "output_index": index,
                "delta": call.arguments,
            }),
        ));
        frames.push(self.frame(
            "response.function_call_arguments.done",
            json!({
                "type": "response.function_call_arguments.done",
                "item_id": id,
                "output_index": index,
                "arguments": call.arguments,
            }),
        ));

        let final_item = json!({
            "id": id,
            "type": "function_call",
            "status": "completed",
            "call_id": call.id,
            "name": call.name,
            "arguments": call.arguments,
        });
        self.items.push(final_item.clone());
        frames.push(self.frame(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": index,
                "item": final_item,
            }),
        ));
        frames
    }

    /// Emit a whole `custom_tool_call` item (added → input delta → input done
    /// → item done) in one step, recording it for the response. The raw text
    /// is unwrapped from the bridged `{"input": ...}` arguments.
    fn emit_custom_call(&mut self, call: ToolCall) -> Vec<SseFrame> {
        let index = self.next_index;
        self.next_index += 1;
        let id = format!("ctc_{}", new_uuid());
        let input = custom_input(&call.arguments);

        let mut frames = Vec::new();
        frames.push(self.frame(
            "response.output_item.added",
            json!({
                "type": "response.output_item.added",
                "output_index": index,
                "item": {
                    "id": id,
                    "type": "custom_tool_call",
                    "status": "in_progress",
                    "call_id": call.id,
                    "name": call.name,
                    "input": "",
                },
            }),
        ));
        frames.push(self.frame(
            "response.custom_tool_call_input.delta",
            json!({
                "type": "response.custom_tool_call_input.delta",
                "item_id": id,
                "output_index": index,
                "delta": input,
            }),
        ));
        frames.push(self.frame(
            "response.custom_tool_call_input.done",
            json!({
                "type": "response.custom_tool_call_input.done",
                "item_id": id,
                "output_index": index,
                "input": input,
            }),
        ));

        let final_item = json!({
            "id": id,
            "type": "custom_tool_call",
            "status": "completed",
            "call_id": call.id,
            "name": call.name,
            "input": input,
        });
        self.items.push(final_item.clone());
        frames.push(self.frame(
            "response.output_item.done",
            json!({
                "type": "response.output_item.done",
                "output_index": index,
                "item": final_item,
            }),
        ));
        frames
    }

    fn response_snapshot(&self, status: &str, usage: Option<ResponseUsage>) -> Value {
        super::response_snapshot(
            &self.id,
            &self.model,
            self.created_at,
            status,
            &self.items,
            usage,
        )
    }

    /// Stamp the next `sequence_number` onto a frame's top-level `data` object.
    fn frame(&mut self, event: &'static str, mut data: Value) -> SseFrame {
        let seq = self.seq;
        self.seq += 1;
        if let Value::Object(map) = &mut data {
            map.insert("sequence_number".into(), json!(seq));
        }
        SseFrame { event, data }
    }
}
