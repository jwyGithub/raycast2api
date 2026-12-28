//! ② Anthropic Messages inbound: [`MessagesRequest`] → [`CanonicalRequest`].
//!
//! Anthropic's message model is block-structured and packs several canonical
//! concepts into one message, so this adapter *expands* as it flattens:
//!
//! * `system` (string or text blocks) → the canonical system prompt.
//! * an **assistant** message's blocks fold into one canonical assistant
//!   message — `text` blocks concatenate, a `thinking` block becomes
//!   [`Thinking`] (carrying its `signature`), and each `tool_use` block becomes
//!   a [`ToolCall`] (its `input` kept as the raw arguments JSON string).
//! * a **user** message's `tool_result` blocks each split off into their own
//!   canonical [`Role::Tool`] message (in order), carrying the tool's `name`
//!   (resolved from the matching earlier `tool_use`, since a `tool_result` only
//!   carries the call id), while its `text` blocks form the user turn.
//! * a **system**-role conversation message becomes a canonical [`Role::User`]
//!   message. Claude Code injects context (agent instructions, environment
//!   notes, ...) as `system` turns *inside* `messages[]`; the real client keeps
//!   them by forwarding them as user turns, so dropping them would silently lose
//!   a large slice of the conversation.
//! * multiple `text` blocks within one message are joined with `"\n"`.
//! * `thinking.type` of `"enabled"` or `"adaptive"` without a `budget_tokens` →
//!   [`ReasoningEffort::High`]; with a budget it is bucketed (see
//!   `reasoning_effort`). `output_config.effort` takes priority over both.

use crate::protocol::constants::{
    HIGH_THINKING_BUDGET, MEDIUM_THINKING_BUDGET, XHIGH_THINKING_BUDGET,
};

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::core::attachment::{from_base64, from_url_reference};
use crate::core::message::{Attachment, Message, Role, Thinking, ToolCall};
use crate::core::protocol::Protocol;
use crate::core::request::{CanonicalRequest, ReasoningEffort};
use crate::core::tools::{ToolChoice, ToolDef};
use crate::error::GatewayError;
use crate::protocol::InboundAdapter;
use crate::protocol::validate::{require_model, require_non_empty};

use super::wire::{
    ContentBlock, ImageSource, InboundMessage, InboundTool, InboundToolChoice, MessageContent,
    MessagesRequest, SystemPrompt, ThinkingConfig,
};

/// Zero-sized marker selecting the Anthropic Messages inbound mapping.
pub struct MessagesInbound;

impl InboundAdapter for MessagesInbound {
    type Request = MessagesRequest;

    fn parse(request: MessagesRequest) -> Result<CanonicalRequest, GatewayError> {
        require_non_empty("messages", &request.messages)?;
        let model = require_model(request.model)?;

        let mut canonical = CanonicalRequest::new(Protocol::Messages, model);
        canonical.stream = request.stream;
        canonical.requested_effort = request
            .output_config
            .as_ref()
            .and_then(|o| o.effort.clone());
        canonical.requested_thinking = request.thinking.as_ref().map(|t| {
            serde_json::json!({
                "type": t.kind, "budget_tokens": t.budget_tokens,
            })
        });
        canonical.temperature = request.temperature;
        canonical.max_tokens = request.max_tokens;
        canonical.system = system_prompt(request.system);
        canonical.messages = conversation(request.messages);
        canonical.tools = tools(request.tools);
        // Auto mode's server-side safety check: the harness expects a
        // `safeguard_results` answer in the terminating message_delta (see
        // `unsupported_safeguard_results`). Answer whenever the request carries
        // tools — production captures show current harnesses do NOT always send
        // `safeguards[]`, yet still read a missing result as "no verdict" and
        // deny the call. The gateway cannot classify, so it answers
        // `unsupported` (harness then classifies locally); with no tools there
        // is nothing to answer.
        let has_tools = !canonical.tools.is_empty();
        canonical.server_safety_check = has_tools
            || request
                .safeguards
                .iter()
                .any(|s| s.kind == "dangerous_tool_use");
        canonical.tool_choice = request.tool_choice.and_then(tool_choice);
        canonical.reasoning_effort = reasoning_effort(
            request
                .output_config
                .as_ref()
                .and_then(|o| o.effort.as_deref()),
            request.thinking.as_ref(),
        );

        Ok(canonical)
    }
}

/// Resolve the reasoning depth, honoring every signal the harness may send.
///
/// Priority:
/// 1. `output_config.effort` — the authoritative per-turn effort (Claude Code
///    ≥2.x, beta `effort-2025-11-24`). The accepted values are `low`/`medium`/
///    `high`/`xhigh`/`max`: the first four are Raycast wire values (the real
///    client sends `xhigh`); `max` has no Raycast equivalent, so it clamps to
///    `xhigh`. Anything else falls back to `high`.
/// 2. `thinking.budget_tokens` — the legacy budget form; bucketed to the
///    nearest effort (32k → xhigh, 16k → high, 4k → medium, lower → low).
/// 3. thinking on without a budget (`adaptive`) → `high`, the same fallback as
///    an unrecognized `output_config.effort`.
/// 4. Thinking off (or absent) → `None`.
fn reasoning_effort(
    output_effort: Option<&str>,
    thinking: Option<&ThinkingConfig>,
) -> Option<ReasoningEffort> {
    if let Some(effort) = output_effort {
        return Some(match effort {
            "low" => ReasoningEffort::Low,
            "medium" => ReasoningEffort::Medium,
            "xhigh" | "max" => ReasoningEffort::XHigh,
            // `high` and any unrecognized value.
            _ => ReasoningEffort::High,
        });
    }
    let thinking = thinking?;
    if !thinking.is_enabled() {
        return None;
    }
    Some(match thinking.budget_tokens {
        Some(budget) if budget >= XHIGH_THINKING_BUDGET => ReasoningEffort::XHigh,
        Some(budget) if budget >= HIGH_THINKING_BUDGET => ReasoningEffort::High,
        Some(budget) if budget >= MEDIUM_THINKING_BUDGET => ReasoningEffort::Medium,
        Some(_) => ReasoningEffort::Low,
        None => ReasoningEffort::High,
    })
}

/// Flatten `system` (string or text blocks) into a single prompt; an empty
/// result is left unset so the Raycast builder applies its default.
fn system_prompt(system: Option<SystemPrompt>) -> Option<String> {
    let text = match system? {
        SystemPrompt::Text(text) => text,
        SystemPrompt::Blocks(blocks) => blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    };
    (!text.is_empty()).then_some(text)
}

/// Expand each inbound message into one or more canonical messages, preserving
/// order. `system`-role turns are kept as user messages (see module docs);
/// other unknown roles are dropped.
fn conversation(messages: Vec<InboundMessage>) -> Vec<Message> {
    let mut out = Vec::with_capacity(messages.len());
    // Maps each `tool_use` id to its tool name, filled in as assistant turns are
    // seen. A `tool_result` only carries the call id, but the Raycast `role:
    // "tool"` message needs the tool `name`; the matching `tool_use` always
    // precedes its result, so a single forward pass resolves every name.
    let mut tool_names: HashMap<String, String> = HashMap::new();

    for message in messages {
        match message.role.as_str() {
            "assistant" => push_assistant(message.content, &mut out, &mut tool_names),
            "user" => push_user(message.content, &mut out, &tool_names),
            "system" => push_system(message.content, &mut out),
            _ => {}
        }
    }

    out
}

/// Fold an assistant turn (string, or `text`/`thinking`/`tool_use` blocks) into
/// a single canonical assistant message. Each `tool_use` also records its
/// `id → name` in `tool_names` so a later `tool_result` can be labelled.
fn push_assistant(
    content: MessageContent,
    out: &mut Vec<Message>,
    tool_names: &mut HashMap<String, String>,
) {
    let blocks = match content {
        MessageContent::Text(text) => {
            out.push(Message::text(Role::Assistant, text));
            return;
        }
        MessageContent::Blocks(blocks) => blocks,
    };

    let mut text = String::new();
    let mut thinking: Option<Thinking> = None;
    let mut tool_calls: Vec<ToolCall> = Vec::new();
    // server_tool_use 排空守卫:本回合出现的 web_search 调用 id 与已见到的
    // 结果 id。上游重放里,assistant 的 tool_calls 必须紧跟 role:"tool"
    // 结果(真实客户端形态,charles/extracted_sonnet/8-req.json);客户端把
    // web_search_tool_result 块剥掉却留下 server_tool_use 时,把悬空调用从
    // 回放里剔除,免得上游看到一个永远没有结果的调用。
    let mut server_calls: Vec<String> = Vec::new();
    let mut resolved_server_results: Vec<String> = Vec::new();
    let mut flushed_mid_turn = false;

    for block in blocks {
        match block {
            ContentBlock::Text { text: chunk } => append_text(&mut text, &chunk),
            ContentBlock::Thinking {
                thinking: chunk,
                signature,
            } => match thinking.as_mut() {
                Some(existing) => {
                    existing.text.push_str(&chunk);
                    if existing.signature.is_none() {
                        existing.signature = signature;
                    }
                }
                None => {
                    thinking = Some(Thinking {
                        text: chunk,
                        signature,
                    })
                }
            },
            ContentBlock::ToolUse { id, name, input } => {
                tool_names.insert(id.clone(), name.clone());
                tool_calls.push(ToolCall {
                    id,
                    name,
                    arguments: arguments_string(input),
                });
            }
            ContentBlock::ServerToolUse {
                id,
                name,
                input,
                raycast_arguments,
            } => {
                // Only this gateway's own web_search blocks replay upstream.
                // A conversation that ran against real Anthropic carries other
                // hosted tools (web_fetch, code_execution, ...) — replaying
                // those as Raycast remote-tool calls would send upstream a
                // tool it never called. Drop them (and, via the orphan guard
                // below, their results); treat them like unknown blocks.
                if name != "web_search" {
                    continue;
                }
                tool_names.insert(id.clone(), name.clone());
                server_calls.push(id.clone());
                // Prefer the verbatim arguments string the gateway attached on
                // the outbound block; clients that strip unknown fields fall
                // back to re-serializing `input` (semantically identical, only
                // byte-layout differs).
                let arguments = raycast_arguments
                    .filter(|arguments| !arguments.is_empty())
                    .unwrap_or_else(|| arguments_string(input));
                tool_calls.push(ToolCall {
                    id,
                    name,
                    arguments,
                });
            }
            ContentBlock::WebSearchToolResult {
                tool_use_id,
                content,
                raycast_content,
            } => {
                // Orphan result (its server_tool_use was stripped by the
                // client): drop it — the replay wire requires the call.
                if !server_calls.contains(&tool_use_id) {
                    continue;
                }
                resolved_server_results.push(tool_use_id.clone());
                // Flush the assistant turn accumulated so far, then the tool
                // message answering it — the replay wire carries the
                // assistant `tool_calls` and the `role:"tool"` result as two
                // messages, exactly like the real client.
                push_assistant_turn(
                    out,
                    std::mem::take(&mut text),
                    thinking.take(),
                    std::mem::take(&mut tool_calls),
                    server_calls.clone(),
                    resolved_server_results.clone(),
                );
                flushed_mid_turn = true;
                let tool_text = raycast_content
                    .filter(|raw| !raw.is_empty())
                    .unwrap_or_else(|| reconstruct_web_search_json(&content));
                out.push(Message {
                    role: Role::Tool,
                    text: tool_text,
                    thinking: None,
                    tool_calls: Vec::new(),
                    tool_name: tool_names.get(&tool_use_id).cloned(),
                    tool_call_id: Some(tool_use_id),
                    tool_error: false,
                    attachments: Vec::new(),
                });
            }
            // `tool_result` / image / unknown blocks don't belong on an assistant turn.
            ContentBlock::ToolResult { .. } | ContentBlock::Image { .. } | ContentBlock::Other => {}
        }
    }

    // 末尾守卫:剥离掉悬空的 server_tool_use 调用后再推。
    if flushed_mid_turn && text.is_empty() && thinking.is_none() && tool_calls.is_empty() {
        return;
    }
    push_assistant_turn(
        out,
        text,
        thinking,
        tool_calls,
        server_calls,
        resolved_server_results,
    );
}

/// Push one assistant canonical message, dropping server_tool_use-derived
/// calls whose `web_search_tool_result` never arrived in the same turn
/// (see `push_assistant`). Regular `tool_use` calls are never dropped: only
/// ids registered from `server_tool_use` blocks are guarded.
fn push_assistant_turn(
    out: &mut Vec<Message>,
    text: String,
    thinking: Option<Thinking>,
    tool_calls: Vec<ToolCall>,
    server_calls: Vec<String>,
    resolved_server_results: Vec<String>,
) {
    let tool_calls: Vec<ToolCall> = tool_calls
        .into_iter()
        .filter(|call| {
            let is_server_call = server_calls.contains(&call.id);
            let resolved = resolved_server_results.contains(&call.id);
            !(is_server_call && !resolved)
        })
        .collect();
    out.push(Message {
        role: Role::Assistant,
        text,
        thinking,
        tool_calls,
        tool_call_id: None,
        tool_name: None,
        tool_error: false,
        attachments: Vec::new(),
    });
}

/// Expand a user turn: `tool_result` blocks each become their own canonical
/// [`Role::Tool`] message (labelled with the tool name looked up from
/// `tool_names`); `text` blocks form the user message. Order between the two is
/// preserved.
fn push_user(
    content: MessageContent,
    out: &mut Vec<Message>,
    tool_names: &HashMap<String, String>,
) {
    let blocks = match content {
        MessageContent::Text(text) => {
            out.push(Message::text(Role::User, text));
            return;
        }
        MessageContent::Blocks(blocks) => blocks,
    };

    let mut text = String::new();
    let mut attachments: Vec<Attachment> = Vec::new();

    for block in blocks {
        match block {
            ContentBlock::Text { text: chunk } => append_text(&mut text, &chunk),
            ContentBlock::Image { source } => match resolve_image_source(&source) {
                Some(attachment) => attachments.push(attachment),
                None => crate::trace_warn!(
                    "inbound",
                    "unsupported image source in /v1/messages, dropped"
                ),
            },
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                // Flush any user text/attachments accumulated before this result.
                if !text.is_empty() || !attachments.is_empty() {
                    out.push(Message::with_attachments(
                        Role::User,
                        std::mem::take(&mut text),
                        std::mem::take(&mut attachments),
                    ));
                }
                out.push(Message {
                    role: Role::Tool,
                    text: content.as_text(),
                    thinking: None,
                    tool_calls: Vec::new(),
                    tool_name: tool_names.get(&tool_use_id).cloned(),
                    tool_call_id: Some(tool_use_id),
                    tool_error: is_error,
                    attachments: Vec::new(),
                });
            }
            // `thinking` / `tool_use` / server-search blocks / unknown blocks
            // don't belong on a user turn.
            ContentBlock::Thinking { .. }
            | ContentBlock::ToolUse { .. }
            | ContentBlock::ServerToolUse { .. }
            | ContentBlock::WebSearchToolResult { .. }
            | ContentBlock::Other => {}
        }
    }

    if !text.is_empty() || !attachments.is_empty() {
        out.push(Message::with_attachments(Role::User, text, attachments));
    }
}

/// Resolve an Anthropic `image.source` into a canonical attachment.
fn resolve_image_source(source: &ImageSource) -> Option<Attachment> {
    match source.kind.as_deref() {
        Some("base64") => {
            let media_type = source.media_type.as_deref()?;
            let data = source.data.as_deref()?;
            from_base64(media_type, data)
        }
        Some("url") => from_url_reference(source.url.as_deref()?),
        _ => None,
    }
}

/// Rebuild the colon-keyed references JSON the real client replays as the
/// tool message's `content.text` (`[{":title":...,":url":...,":images":[],
/// ":summary":...}]`, the upstream `tool_completed` payload's exact shape).
/// This is the degraded path — used when the client stripped the gateway's
/// `raycast_content` round-trip field from the echoed
/// `web_search_tool_result` block — so it rebuilds from the standard
/// `web_search_result_location` entries. Key order matches the upstream
/// payload. Summaries are ALWAYS empty on this path: the gateway's location
/// blocks don't carry them, so the page excerpts only survive replay when
/// the client preserves `raycast_content`.
fn reconstruct_web_search_json(content: &Value) -> String {
    let escaped = |value: &Value| serde_json::to_string(value).unwrap_or_default();
    match content {
        // An array of `web_search_result_location` blocks.
        Value::Array(items) => {
            let entries: Vec<String> = items
                .iter()
                .filter_map(|item| {
                    let url = item.get("url").and_then(Value::as_str)?;
                    // Anthropic's location `title` is nullable; fall back to
                    // the URL, the same way the upstream references parser
                    // treats a missing title.
                    let title = item
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|title| !title.trim().is_empty())
                        .unwrap_or(url);
                    let summary = item
                        .get("summary")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    Some(format!(
                        "{{\":title\":{},\":url\":{},\":images\":[],\":summary\":{}}}",
                        escaped(&Value::String(title.to_string())),
                        escaped(&Value::String(url.to_string())),
                        escaped(&Value::String(summary.to_string())),
                    ))
                })
                .collect();
            format!("[{}]", entries.join(","))
        }
        // Some client echoed the whole result as a string already.
        Value::String(text) => text.clone(),
        _ => "[]".to_string(),
    }
}

/// Turn a `system`-role conversation message into a canonical [`Role::User`]
/// message. Claude Code injects context this way *inside* `messages[]`; the real
/// client forwards these as user turns rather than dropping them (matching the
/// top-level `system` prompt, they carry only text — no tool metadata). One
/// system message maps to exactly one user message, so the turn count is
/// preserved even when the body is empty.
fn push_system(content: MessageContent, out: &mut Vec<Message>) {
    let text = match content {
        MessageContent::Text(text) => text,
        MessageContent::Blocks(blocks) => {
            let mut text = String::new();
            for block in blocks {
                if let ContentBlock::Text { text: chunk } = block {
                    append_text(&mut text, &chunk);
                }
            }
            text
        }
    };
    out.push(Message::text(Role::User, text));
}

/// Append one `text` block to an accumulating buffer, inserting a `"\n"` between
/// blocks. A single block is emitted unchanged; consecutive blocks join with a
/// newline (matching the real client). A leading empty block contributes no
/// separator, so a lone non-empty block never gains a spurious leading newline.
fn append_text(buf: &mut String, chunk: &str) {
    if !buf.is_empty() {
        buf.push('\n');
    }
    buf.push_str(chunk);
}

/// Anthropic tools are always locally-executed, carrying a JSON Schema.
fn tools(tools: Vec<InboundTool>) -> Vec<ToolDef> {
    tools
        .into_iter()
        .map(|tool| ToolDef::Local {
            name: tool.name,
            description: tool.description,
            parameters: if tool.input_schema.is_null() {
                json!({})
            } else {
                tool.input_schema
            },
        })
        .collect()
}

/// Map Anthropic's `tool_choice` taxonomy onto the canonical policy. `auto`
/// is the protocol default and means "no explicit choice": the Raycast wire
/// has no value for it (an absent field *is* the automatic policy).
fn tool_choice(choice: InboundToolChoice) -> Option<ToolChoice> {
    match choice {
        InboundToolChoice::Auto => None,
        InboundToolChoice::Any => Some(ToolChoice::Required),
        InboundToolChoice::None => Some(ToolChoice::None),
        InboundToolChoice::Tool { name } => Some(ToolChoice::Named(name)),
    }
}

/// Render a `tool_use.input` value as the raw arguments JSON string the
/// canonical model carries (an absent/null input becomes `{}`).
fn arguments_string(input: Value) -> String {
    if input.is_null() {
        "{}".to_string()
    } else {
        input.to_string()
    }
}
