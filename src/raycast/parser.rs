//! Decode upstream SSE payloads into canonical events, raw usage and image tool arguments.

use crate::core::event::{CanonicalEvent, WebSearch};
use crate::core::message::ToolCall;
use crate::core::response::FinishReason;
use crate::core::usage::Usage;

use serde_json::Value;

use super::wire::{RaycastSseData, RaycastUsage, TOOL_CALL_DESCRIPTION_ARG};

/// The sentinel some SSE producers use to mark end-of-stream.
pub const DONE_SENTINEL: &str = "[DONE]";

/// 排查提示,附在 content_policy_blocked 错误后。上游这类拦截由请求文本触发,
/// 换账号/重试都无效;根因通常是提示词里有"展示思考过程"之类的 CoT 提取指令。
const CONTENT_POLICY_HINT: &str = "\n\n[gateway hint] This block was triggered by the request content, not by the account or the gateway — retrying or switching accounts will not help. Common cause: the prompt (or a system-reminder injected into it) asks the model to reveal its thinking process / chain of thought, which the upstream provider's safety policy refuses. Rephrase those instructions (e.g. ask for structured conclusions instead of \"show your thinking process\") and resend.";

/// The content-policy troubleshooting hint, for error paths outside the SSE
/// parser (e.g. the peeked-first-payload rotation loop in the client).
pub fn content_policy_hint() -> &'static str {
    CONTENT_POLICY_HINT
}

/// Parse one decoded `data:` payload into canonical events.
///
/// A finish reason or `{"complete":true}` emits a finish event. Empty payloads,
/// the transport sentinel and undecodable data produce no events.
pub fn parse_events(payload: &str, notifications: &mut Vec<String>) -> Vec<CanonicalEvent> {
    if payload == DONE_SENTINEL {
        return Vec::new();
    }

    let Ok(data) = serde_json::from_str::<RaycastSseData>(payload) else {
        return Vec::new();
    };

    events_from_data(data, notifications)
}

/// A decoded payload carries both protocol events and provider metadata.
#[derive(Default)]
pub(crate) struct Frame {
    pub events: Vec<CanonicalEvent>,
    pub ping: bool,
    pub model_updated: bool,
    pub raw_usage: Option<Value>,
    pub image_arguments: Option<String>,
    /// `tool_calls` 帧里该生图调用的 id,与 `image_arguments` 同时出现。
    pub image_call_id: Option<String>,
    /// 生图工具失败帧 `(call id, 提示文本)`,例如内容安全拦截。
    pub tool_failed: Option<(String, String)>,
    /// `tool_calls` 帧里的 web_search 调用(id + verbatim arguments 字符串)。
    /// 下一次搜索的 `references`/`tool_completed` 载荷与它配对,由流层合并。
    pub web_search_call: Option<ToolCall>,
    /// `tool_completed` 帧的 `content` 字符串(冒号 key 的 references JSON),
    /// 客户端下一轮回放时原样作为 tool 消息的 `content.text`。
    pub web_search_result: Option<String>,
}

pub(crate) fn parse_frame(payload: &str, notifications: &mut Vec<String>) -> Frame {
    let Ok(value) = serde_json::from_str::<Value>(payload) else {
        return Frame::default();
    };
    let raw_usage = value.get("usage").filter(|v| v.is_object()).cloned();
    let image_arguments = image_arguments(&value);
    let image_call_id =
        image_call(&value).and_then(|call| call.get("id")?.as_str().map(str::to_owned));
    let tool_failed = tool_failed(&value);
    let (web_search_call, web_search_result) = web_search_metadata(&value);
    let notification = value.get("notification_type").and_then(Value::as_str);
    let ping = notification == Some("ping");
    let model_updated = notification == Some("model_updated");
    let events = serde_json::from_value(value)
        .map(|data| events_from_data(data, notifications))
        .unwrap_or_default();
    Frame {
        events,
        ping,
        model_updated,
        raw_usage,
        image_arguments,
        image_call_id,
        tool_failed,
        web_search_call,
        web_search_result,
    }
}

/// Extract the web-search round-trip metadata a single payload carries:
/// - `tool_calls` 通知帧 → the `web_search` call (id + verbatim arguments
///   string), which the replay must echo with its original id;
/// - `tool_completed` 通知帧 → the result `content` string the real client
///   replays verbatim as the tool message's `content.text`.
///
/// The frame order (`tool_calls` → `references` → `tool_completed`) is
/// correlated one level up, in the stream layer.
fn web_search_metadata(value: &Value) -> (Option<ToolCall>, Option<String>) {
    let notification_type = value.get("notification_type").and_then(Value::as_str);
    match notification_type {
        Some("tool_calls") => {
            let call = value
                .get("tool_calls")
                .and_then(Value::as_array)
                .and_then(|calls| {
                    calls
                        .iter()
                        .find(|call| call.get("name").and_then(Value::as_str) == Some("web_search"))
                })
                .and_then(|call| {
                    let id = call.get("id").and_then(Value::as_str)?.to_owned();
                    let arguments = call
                        .get("arguments")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    Some(ToolCall {
                        id,
                        name: "web_search".to_string(),
                        arguments,
                    })
                });
            (call, None)
        }
        Some("tool_completed") => {
            let content = value
                .get("content")
                .and_then(Value::as_str)
                .map(str::to_owned);
            (None, content)
        }
        _ => (None, None),
    }
}

fn events_from_data(data: RaycastSseData, notifications: &mut Vec<String>) -> Vec<CanonicalEvent> {
    // Remote-executed tool calls (`notification_type:"tool_calls"`): the
    // server has ALREADY run the tool inside the stream and its results ride
    // separately (generating_image + image URL for image gen). Forwarding the
    // call to the client would make harnesses (Codex/Claude Code) answer a
    // function_call the server already settled — drop it here, log it.
    if data.notification_type.as_deref() == Some("tool_calls") {
        for call in &data.tool_calls {
            crate::trace_info!(
                "parser",
                "remote tool executed server-side: {} ({})",
                call.name,
                call.id
            );
        }
        return if data.tool_calls.iter().any(|call| call.name == "web_search") {
            vec![CanonicalEvent::WebSearchReferences(WebSearch::default())]
        } else {
            Vec::new()
        };
    }

    // Notifications and pings set `notification_type` and carry no content.
    if data.notification_type.is_some()
        && let Some(notification) = data.notification.as_deref()
        && !notification.is_empty()
    {
        notifications.push(notification.to_string());
    }

    // Image generation lifecycle. The completion payload (top-level `image`
    // URL) becomes an [`CanonicalEvent::ImageGenerated`]; the stream layer
    // downloads the bytes before protocol-specific rendering. Failure arrives as a `tool_failed` notification with
    // `image_generation: true` — that one carries no user-actionable detail
    // beyond the notification text, which the error path already attaches.
    if data.notification_type.as_deref() == Some("generating_image") {
        return vec![CanonicalEvent::ImageGenerationStarted {
            size: data.image_size,
            count: data.image_count,
        }];
    }

    // An in-stream rejection (200 status, error payload inside the stream).
    // Surfaced as a first-class event so no outbound adapter can silently
    // swallow it — previously this arm returned `Vec::new()` and the client
    // saw an empty completion.
    if let Some(err) = data.error {
        let hint = err.is_content_policy_blocked();
        let mut message = err
            .message
            .unwrap_or_else(|| "upstream error (no message provided)".to_string());
        if hint {
            message.push_str(CONTENT_POLICY_HINT);
        }
        if !notifications.is_empty() {
            message.push_str(" (upstream notification: ");
            message.push_str(&notifications.join("; "));
            message.push(')');
            notifications.clear();
        }
        let status = if err.http_status != 0 {
            err.http_status
        } else {
            502
        };
        crate::trace_warn!(
            "parser",
            "upstream in-stream error status={} message={}",
            status,
            message
        );
        return vec![CanonicalEvent::Error { status, message }];
    }

    if data.notification_type.is_some() {
        return Vec::new();
    }

    let mut events = Vec::new();

    if let Some(url) = data.image.as_deref()
        && !url.is_empty()
    {
        crate::trace_info!("parser", "image generated: {}", url);
        events.push(CanonicalEvent::ImageGenerated {
            url: url.to_string(),
        });
    }

    if let Some(reasoning) = data.reasoning.as_deref()
        && !reasoning.is_empty()
    {
        events.push(CanonicalEvent::ReasoningDelta(reasoning.to_string()));
    }

    // Reasoning end delivers the thought signature. Emitted AFTER this
    // payload's reasoning delta: the Anthropic encoder can only attach a
    // signature to an open thinking block, so the delta must open the block
    // first. A signature on a payload with no reasoning (the terminating
    // empty frame, after every content block has closed) reaches the encoder
    // with nothing open and is dropped there — replay doesn't need it.
    if let Some(signature) = data.thought_signature() {
        events.push(CanonicalEvent::ThoughtSignature(signature));
    }

    // Web-search citations ride their own payload (`{references:[...], text:""}`)
    // after each server-side web_search call. Forward them as a first-class
    // event — dropping them loses the source list clients render inline.
    if let Some(raw_references) = data.references {
        let references: Vec<crate::core::event::WebReference> = raw_references
            .into_iter()
            .filter_map(|reference| {
                let url = reference.url.filter(|url| !url.is_empty())?;
                Some(crate::core::event::WebReference {
                    title: reference
                        .title
                        .filter(|title| !title.trim().is_empty())
                        .unwrap_or_else(|| url.clone()),
                    url,
                    summary: reference.summary.filter(|summary| !summary.is_empty()),
                })
            })
            .collect();
        events.push(CanonicalEvent::WebSearchReferences(
            WebSearch::from_references(references),
        ));
    }

    if let Some(text) = data.text.as_deref()
        && !text.is_empty()
    {
        events.push(CanonicalEvent::TextDelta(text.to_string()));
    }

    for call in data.tool_calls {
        events.push(CanonicalEvent::ToolCall(ToolCall {
            arguments: without_call_description(call.arguments),
            id: call.id,
            name: call.name,
        }));
    }

    if let Some(reason) = data.finish_reason.as_deref() {
        events.push(CanonicalEvent::Finish {
            reason: finish_reason(reason),
            usage: usage(data.usage),
        });
    } else if data.complete == Some(true) {
        // `{"complete":true}` with no finish_reason: the upstream's normal
        // end-of-stream on tool-heavy turns (image generation ends this way,
        // usage arriving on the preceding payload). Without a synthetic
        // Finish here the stream layer would treat the clean end as a
        // truncation and fail the request after all output was delivered.
        // Usage on the sentinel itself must survive: some providers (gemini,
        // captured 2026-12-07) send the finish frame WITHOUT usage and ride
        // the token accounting on the sentinel frame instead.
        events.push(CanonicalEvent::Finish {
            reason: FinishReason::Stop,
            usage: usage(data.usage),
        });
    }

    events
}

/// Preserve provider termination reasons through every outbound adapter.
fn finish_reason(raw: &str) -> FinishReason {
    match raw {
        "tool_calls" => FinishReason::ToolCalls,
        "length" => FinishReason::Length,
        "content_filter" => FinishReason::ContentFilter,
        _ => FinishReason::Stop,
    }
}

/// The stream reconciles cache writes against the original bill after merging late usage.
fn usage(raw: Option<RaycastUsage>) -> Usage {
    let raw = raw.unwrap_or_default();
    Usage {
        input_tokens: raw.input_tokens,
        output_tokens: raw.output_tokens,
        cached_tokens: raw.cached_tokens,
        cache_write_tokens: 0,
    }
}

pub use super::builder::IMAGE_TOOLS;

/// Extract image-generation tool arguments from a
/// `notification_type:"tool_calls"` payload — whichever image tool the model
/// chose. Returns `None` for any other shape. The stream layer records these
/// into the vision log — the parser itself stays a pure function.
pub fn extract_image_tool_arguments(payload: &str) -> Option<String> {
    let value: Value = serde_json::from_str(payload).ok()?;
    image_arguments(&value)
}

/// Drop the client-only `__raycast_tool_call_description` argument from a
/// tool call before it leaves the gateway.
///
/// The gateway asks the model for that argument on every host-executed tool
/// (see the builder), but it is Raycast UI copy — a summary shown while the
/// call waits for approval — and no client protocol has a slot for it. The
/// real client removes it the same way before running the tool (`TOt`).
/// Left in, it would reach the client's tool as an unknown parameter, which
/// strict tool validators reject.
///
/// A call whose arguments do not mention the argument keeps them byte for
/// byte. A call that does is re-serialized, which normalizes it: keys come
/// out in sorted order and whitespace and escapes are canonicalized. The
/// result is semantically equal, but not string-identical — a client that
/// compares argument strings will see a difference. Since the argument is
/// `required` on every host tool, this is the normal path for host tool
/// calls, not an edge case.
///
/// Unlike the real client, the gateway cannot put the description back when
/// the call is replayed on a later turn: that copy would have to survive the
/// round trip through the client, so the replayed call goes without it.
fn without_call_description(arguments: String) -> String {
    // Cheapest test first: almost every call of a host-tool request carries
    // the argument, but remote-tool calls and image payloads do not.
    if !arguments.contains(TOOL_CALL_DESCRIPTION_ARG) {
        return arguments;
    }
    let Ok(mut object) = serde_json::from_str::<serde_json::Map<String, Value>>(&arguments) else {
        return arguments;
    };
    object
        .remove(TOOL_CALL_DESCRIPTION_ARG)
        .map(|_| Value::Object(object).to_string())
        .unwrap_or(arguments)
}

fn image_call(value: &Value) -> Option<&Value> {
    if value.get("notification_type")?.as_str()? != "tool_calls" {
        return None;
    }
    value.get("tool_calls")?.as_array()?.iter().find(|call| {
        let name = call.get("name").and_then(|n| n.as_str());
        name.is_some_and(|name| IMAGE_TOOLS.contains(&name))
    })
}

fn image_arguments(value: &Value) -> Option<String> {
    image_call(value)?
        .get("arguments")?
        .as_str()
        .map(str::to_owned)
}

/// `notification_type:"tool_failed"` + `image_generation:true` → `(call id, notification)`.
fn tool_failed(value: &Value) -> Option<(String, String)> {
    if value.get("notification_type")?.as_str()? != "tool_failed"
        || !value.get("image_generation")?.as_bool()?
    {
        return None;
    }
    Some((
        value.get("id")?.as_str()?.to_owned(),
        value
            .get("notification")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    ))
}

/// Pull a bare usage object out of a raw SSE payload that arrived *after* the
/// finish frame. Some providers (gemini, captured 2026-12-07) end the stream
/// with a `finish_reason` frame that carries NO usage, then ride the token
/// accounting on a later payload (the `{"complete":true}` sentinel or a
/// standalone usage frame). Returns `None` when the payload has no usage.
pub fn extract_late_usage(payload: &str) -> Option<Usage> {
    let value: Value = serde_json::from_str(payload).ok()?;
    late_usage(value.get("usage")?)
}

pub(super) fn late_usage(raw: &Value) -> Option<Usage> {
    if !raw.is_object() {
        return None;
    }
    let raw: RaycastUsage = serde_json::from_value(raw.clone()).ok()?;
    let parsed = usage(Some(raw));
    (!parsed.is_empty()).then_some(parsed)
}

#[cfg(test)]
#[path = "../../tests/unit/raycast/parser.rs"]
mod tests;
