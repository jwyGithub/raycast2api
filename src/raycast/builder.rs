//! Component ④ — the **Raycast request builder**.
//!
//! Turns a protocol-agnostic [`CanonicalRequest`] into the concrete
//! [`RaycastChatRequest`] the backend expects, applying every Raycast-specific
//! rule in one place: wrapping message bodies in `{text}`, emitting thinking as
//! a standalone `<think>...</think>` assistant turn, nesting tool calls in the
//! OpenAI request shape, rendering tool definitions (forwarding `tool_choice`
//! only when the caller picked one — the client omits it otherwise),
//! advertising `mid_conversation` capabilities, injecting the
//! `image_generation` remote tool for image-capable models (mirroring the
//! real client's preset behavior), and carrying `reasoning_effort` for think
//! models.
//!
//! Per the backend contract (`doc/raycast-backend-protocol.md`) every request
//! carries a `thread_id`, a `message_id`, a `buffer_id`, and a UTC
//! `current_date`. These mirror the real client's behaviour, confirmed against a
//! captured session (`charles/think_tools.har`). `thread_id` is one value for
//! the whole conversation (session affinity), derived from the first user
//! message (see [`derive_thread_id`]). `message_id` is one value per user turn:
//! held constant across the assistant/tool round-trips that resolve a single
//! user message and changing only when a new user message arrives, derived from
//! the transcript prefix up to and including the last user message (see
//! [`derive_message_id`]). `buffer_id` is minted fresh for every request. The
//! remaining enrichment fields (tools, thinking, tool_choice, ...) are all
//! `skip_serializing_if`-guarded, so a plain OpenAI text request stays minimal.

use serde_json::{Value, json};

use crate::core::message::{Message, Role};
use crate::core::request::CanonicalRequest;
use crate::core::tools::{ToolChoice, ToolDef};
use crate::util::{current_timestamp, derive_ulid, derive_uuid, new_ulid, new_uuid};

use super::wire::{
    PendingUpload, RaycastChatRequest, RaycastMessage, RaycastMidConversation,
    RaycastRequestToolCall,
};

/// Raycast's base system prompt. The real client always sends this as
/// `system_instructions` and forwards any client-supplied system prompt as
/// `additional_system_instructions`, so we mirror that: `system_instructions` is
/// always this constant, never the caller's prompt. Matches the reference
/// implementation (and the previous OpenAI behavior) exactly.
const DEFAULT_SYSTEM_INSTRUCTIONS: &str = "markdown";

/// The `<user-preferences>` block the real client prepends to
/// `additional_system_instructions` (frontend `vQi`, capture 2026-11-25):
/// machine locale + timezone, telling the model how to format dates/numbers.
/// The gateway injects it with configured values so the declared geography
/// matches the proxy egress region.
const USER_PREFERENCES_OPEN: &str = "<user-preferences>";
const USER_PREFERENCES_CLOSE: &str = "</user-preferences>";

/// Whether the model advertises server-side image generation
/// (`abilities.image_generation` in the raw model extra from `GET /ai/models`).
/// Drives [`build_chat_request`]'s remote-tool injection; kept here so the
/// ability shapes and their consumption sit in the same file.
///
/// Shape semantics follow the frontend's truthiness tag (`a =>
/// a.image_generation`): presence with a non-false value means capable.
/// Shapes seen in the wild: `true`, `{supported: true}`, `{enabled: true}`,
/// and the catalog's `{model: "gpt-image-1-mini"}` (an object naming the
/// image backend — capable by virtue of existing). An explicit `false` or
/// `{supported: false}` disables.
pub fn model_supports_image_generation(model: &crate::raycast::wire::RaycastRawModel) -> bool {
    model
        .extra
        .get("abilities")
        .and_then(|a| a.get("image_generation"))
        .map(|flag| {
            // Bare false / "false"-valued objects disable; anything else
            // present (true, object with model name / supported / enabled)
            // counts as capable.
            if flag == &serde_json::Value::Bool(false) {
                return false;
            }
            if flag.as_bool() == Some(true) {
                return true;
            }
            // Object form: explicit supported/enabled false wins; otherwise
            // presence of the object (e.g. {"model": ...}) means capable.
            ["supported", "enabled"]
                .iter()
                .all(|k| flag.get(k).and_then(|v| v.as_bool()).unwrap_or(true))
        })
        .unwrap_or(false)
}

/// Build the Raycast chat request from a canonical request and the already
/// resolved upstream `provider` / `model`. `model_supports_image_generation`
/// mirrors the real client's preset behavior: when the preset sets
/// `image_generation: true`, the client injects an `image_generation` remote
/// tool (frontend `CNt` registers it as `{id:'dalle', name:...}` in its
/// *internal* tool list; the wire mapper `M$t` emits remote tools as
/// `{type:'remote_tool', name}` — no `id` on the wire).
///
/// Proxy caveat: the client keys injection on the *preset* boolean; the
/// gateway has no preset concept and keys on the model catalog's
/// `abilities.image_generation` instead ([`model_supports_image_generation`]).
/// The two can diverge in both directions — this is the closest available
/// signal, not an exact replica.
///
/// Side effect to know when passing `true` on a tool-less request: none for
/// `tool_choice` — the field is only sent when the caller explicitly picked a
/// policy (capture 2026-11-25). Pass `false` on any non-inference call path
/// (compaction/summarize) — the client never carries this tool on a plain
/// completion.
///
/// Remote-tool injection: subscription-routed models (the `local-subscription`
/// catalog: claude / openai / gpt / grok …) always carry the server-executed
/// remote tools from the `web` built-in extension (`web_search`,
/// `search_images`) plus `gpt_image` when the model advertises image
/// generation. The backend runs these inside the stream (`notification_type:
/// "tool_calls"` — the parser already drops those); each `web_search` call
/// costs the account ~0.01 credit. Omitting them is a fingerprint — the real
/// client has the web extension on by default, so a gateway request without
/// them reads as "web extension disabled on every turn".
pub fn build_chat_request(
    canonical: &CanonicalRequest,
    provider: &str,
    model: &str,
    region: &crate::geo::Region,
    model_supports_image_generation: bool,
) -> RaycastChatRequest {
    let locale = &region.locale;
    let timezone = &region.timezone;
    let mut tools = build_tools(&canonical.tools);
    let offered = |name: &str| {
        canonical
            .tools
            .iter()
            .any(|t| t.name().eq_ignore_ascii_case(name))
    };
    // Web remote tools ride unconditionally (the client's web built-in is on
    // by default); gpt_image additionally requires the model ability.
    for name in WEB_REMOTE_TOOLS {
        if !offered(name) {
            tools.push(json!({
                "type": "remote_tool",
                "name": name,
            }));
        }
    }
    if model_supports_image_generation && !offered(IMAGE_GENERATION_TOOL) {
        tools.push(json!({
            "type": "remote_tool",
            "name": IMAGE_GENERATION_TOOL,
        }));
    }
    RaycastChatRequest {
        model: model.to_string(),
        provider: provider.to_string(),
        messages: build_messages(&canonical.messages),
        // Raycast's base prompt is always `system_instructions`; the caller's
        // system prompt (if any) rides along as `additional_system_instructions`.
        system_instructions: DEFAULT_SYSTEM_INSTRUCTIONS.to_string(),
        // The real client never sends `temperature` on chat requests (confirmed
        // in the 2026-11-13/20 captures); sending it is a fingerprint, so it is
        // forwarded only when the caller explicitly set one.
        temperature: canonical.temperature,
        source: "ai_chat".to_string(),
        // The real client sends its machine's UI language (`navigator.language`,
        // Node 26 global, from the OS locale). Configurable so the gateway can
        // match the proxy egress region and avoid a locale/IP mismatch.
        locale: locale.to_string(),
        thread_id: derive_thread_id(&canonical.messages),
        tools,
        additional_system_instructions: with_user_preferences(
            canonical.system.as_deref(),
            locale,
            timezone,
        ),
        reasoning_effort: canonical.reasoning_effort.map(|e| e.as_str().to_string()),
        // The real client only sends `tool_choice` when the caller explicitly
        // picked a policy (capture 2026-11-25: 8 tools on the wire, no
        // `tool_choice` field). Auto-injecting a default was a fingerprint.
        tool_choice: canonical.tool_choice.as_ref().map(tool_choice_wire),
        // Capability negotiation the client sends on chat requests whose
        // model supports mid-conversation system messages + tool changes
        // (capture 2026-11-25). All catalog models currently do.
        mid_conversation: Some(RaycastMidConversation {
            system_messages: true,
            tool_changes: true,
        }),
        // The real client prefixes the turn uuid with `run-` (captures
        // 2026-11-13/20: `run-97c33d75-...`).
        message_id: Some(format!("run-{}", derive_message_id(&canonical.messages))),
        buffer_id: Some(new_uuid()),
        // Full ISO-8601 UTC timestamp, as the real client sends it since at
        // least 2.12.0 (`2026-11-13T01:45:10.062Z`), not a bare date.
        current_date: Some(current_timestamp()),
        pending_uploads: pending_uploads(&canonical.messages),
        image_formats: crate::core::attachment::VISION_FORMATS
            .iter()
            .map(|format| (*format).to_owned())
            .collect(),
    }
}

/// 按消息顺序收集内联图片与远程引用；下载和上传由选号后的调度器执行。
/// Wire indices match `build_messages` output positionally (one canonical
/// message in, one wire message out). Each attachment becomes its own
/// `PendingUpload`; the dispatcher appends the file id to the message's
/// `attachments` array as uploads complete.
///
/// Shares [`IMAGE_REPLAY_LIMIT`] with `build_messages`: the newest 20
/// attachments queue for upload, older ones were already degraded to text
/// placeholders there and are not uploaded. Walks the same newest-first
/// direction as `build_messages` so both agree on which attachments survive.
fn pending_uploads(messages: &[Message]) -> Vec<PendingUpload> {
    let mut uploads = Vec::new();
    let mut replay_budget = IMAGE_REPLAY_LIMIT;
    for (index, message) in messages.iter().enumerate().rev() {
        if message.role != Role::User {
            continue;
        }
        for attachment in &message.attachments {
            if replay_budget == 0 {
                continue;
            }
            replay_budget -= 1;
            uploads.push(PendingUpload {
                message_index: index,
                attachment: attachment.clone(),
            });
        }
    }
    // Uploads execute oldest-first (stable file ids per message position).
    uploads.reverse();
    uploads
}

/// Derive a **stable** `thread_id` so every turn of the same conversation maps
/// to the same value (session affinity: lets the backend group a thread's turns
/// and preserves prompt-cache locality). We anchor on the first user message,
/// which is invariant across turns; hashing the whole transcript instead would
/// change every turn (it grows as the chat proceeds) and defeat the purpose.
/// With no user message to anchor on, fall back to a fresh random ULID.
fn derive_thread_id(messages: &[Message]) -> String {
    match messages.iter().find(|m| m.role == Role::User) {
        Some(anchor) => derive_ulid(anchor.text.as_bytes()),
        None => new_ulid(),
    }
}

/// Derive the `message_id` for the current **user turn**. The real client keeps
/// this constant across the assistant/tool round-trips that resolve one user
/// message and only rotates it when a new user message is sent — confirmed in
/// `charles/think_tools.har`, where `message_id` stayed fixed while tool calls
/// resolved (message counts grew, id unchanged) and changed on each new user
/// turn. We reproduce that from a stateless gateway by hashing the transcript
/// prefix up to and including the last user message: invariant across the
/// trailing assistant/tool messages a round-trip appends, yet distinct once a
/// new user message extends the prefix. With no user message, fall back to a
/// fresh random UUID.
fn derive_message_id(messages: &[Message]) -> String {
    match messages.iter().rposition(|m| m.role == Role::User) {
        Some(last_user) => {
            let mut seed = Vec::new();
            for m in &messages[..=last_user] {
                seed.extend_from_slice(role_wire(m.role).as_bytes());
                seed.push(b':');
                seed.extend_from_slice(m.text.as_bytes());
                seed.push(b'\n');
            }
            derive_uuid(&seed)
        }
        None => new_uuid(),
    }
}

/// Render canonical messages into Raycast messages. Assistant thinking is
/// **never replayed**: the upstream content filter re-scans `<think>` text and
/// probabilistically blocks whole requests with `content_policy_blocked`
/// (observed 2026-11-12/13; stripping all thinking blocks from the offending
/// 452KB request let it pass verbatim). Neither official client replays it
/// either — the Raycast app drops it across turns, Codex even mid-loop — and
/// the Raycast backend never validates `thought_signature` on replay (both
/// captures succeed with signatures entirely absent). The signature therefore
/// rides only on the terminal assistant message of the CURRENT turn, where it
/// keeps the tool round-trip alive; a naive "keep the loop after the last
/// user message" gate failed because client-adjacent user texts like
/// "Tool loaded." (emitted alongside tool results) masquerade as a new turn.
///
/// Image attachments: the newest [`IMAGE_REPLAY_LIMIT`] attachments ride as
/// `pending_uploads` (inline bytes or remote references, see [`pending_uploads`]);
/// the dispatcher downloads and uploads after account selection, then fills the ids. Older ones are stripped
/// here and their text gains the same omission placeholder the client uses.
fn build_messages(messages: &[Message]) -> Vec<RaycastMessage> {
    let mut out = Vec::with_capacity(messages.len());

    // The final assistant message of the last turn — the one with tool_calls,
    // else the last assistant text turn. Per the captured protocol
    // (doc/raycast-backend-protocol.md §2.2) the signature rides there. Only
    // that message keeps its signature; attaching one to content upstream
    // never saw would make the backend reject the request.
    let signature_index = messages
        .iter()
        .rposition(|m| m.role == Role::Assistant)
        .unwrap_or(usize::MAX);

    // Replay limit: only the newest IMAGE_REPLAY_LIMIT attachments survive.
    // Walk newest-first, counting; older image-bearing messages degrade.
    let mut replay_budget = IMAGE_REPLAY_LIMIT;
    let degrade = |text: &mut String, count: usize| {
        for _ in 0..count {
            text.push(' ');
            text.push_str(crate::core::message::IMAGE_OMITTED_PLACEHOLDER);
        }
    };

    for (index, message) in messages.iter().enumerate().rev() {
        let image_count = message.attachments.len();
        let degrade_count = if message.role == Role::User && image_count > 0 {
            let kept = image_count.min(replay_budget);
            replay_budget -= kept;
            image_count - kept
        } else {
            0
        };

        // Assistant thinking is carried as a separate assistant message whose
        // body is the thought wrapped in <think>...</think>. The provider's
        // thought signature is NOT attached here: upstream validates the
        // signature against the message that ended the assistant turn —
        // replaying it on the `<think>` text message makes the backend reject
        // the whole request with a 500 ("Something went wrong").
        let signature_json = if index == signature_index {
            message.thinking.as_ref().and_then(|t| {
                t.signature.as_ref().map(|s| {
                    json!({
                        "anthropic": { "thought_signature": s }
                    })
                })
            })
        } else {
            None
        };

        let role = role_wire(message.role);
        let mut wire = RaycastMessage::text(role, message.text.clone());

        // A failed tool result is marked in-band: the upstream wire carries no
        // error flag on `role:"tool"` messages, so the failure rides in the
        // text the model reads.
        if message.role == Role::Tool && message.tool_error {
            wire.content.text = format!("{}{}", Message::error_marker(true), wire.content.text);
        }

        // Dropped (over-limit) attachments become omission placeholders;
        // kept ones ride via pending_uploads — no wire field yet.
        if degrade_count > 0 {
            degrade(&mut wire.content.text, degrade_count);
        }

        if !message.tool_calls.is_empty() {
            wire.tool_calls = message
                .tool_calls
                .iter()
                .map(|call| {
                    RaycastRequestToolCall::function(
                        call.id.clone(),
                        call.name.clone(),
                        call.arguments.clone(),
                    )
                })
                .collect();
        }

        if !wire.tool_calls.is_empty() || message.thinking.is_none() {
            wire.extra_content = signature_json;
        }

        if message.role == Role::Tool {
            wire.tool_call_id = message.tool_call_id.clone();
            wire.name = message.tool_name.clone();
        }

        out.push(wire);
    }

    // The loop walked newest-first; restore wire order.
    out.reverse();
    out
}

/// How many image attachments a request replays (the real client's
/// `lOt(messages, 20)`); older ones are replaced with omission placeholders.
const IMAGE_REPLAY_LIMIT: usize = 20;

/// The upstream remote tool that executes image generation server-side.
/// The real client resolves the name from the `ai/remote_tools` catalog
/// (extension id → tool name); the catalog's current primary image tool is
/// `gpt_image` (the `dalle` entry is explicitly marked deprecated there).
/// The preset's `image_generation` string is the *type* of the tool, not its
/// wire name — injecting that string as a name references a tool the server
/// does not know and silently drops.
const IMAGE_GENERATION_TOOL: &str = "gpt_image";

/// Remote tools from the built-in `web` extension (`remote_package_web`).
/// The real client has this extension active by default and — on
/// subscription-routed models — always lists them as
/// `{type:'remote_tool', name}` (capture 2026-11-25). The backend executes
/// them inside the stream; `web_search` costs the account ~0.01 credit per
/// call (upstream pricing table `web_search:.01`).
const WEB_REMOTE_TOOLS: [&str; 2] = ["web_search", "search_images"];

/// Render canonical tool definitions into Raycast's `tools[]` JSON.
fn build_tools(tools: &[ToolDef]) -> Vec<Value> {
    tools
        .iter()
        .map(|tool| match tool {
            ToolDef::Local {
                name,
                description,
                parameters,
            } => json!({
                "type": "local_tool",
                "function": {
                    "name": name,
                    "description": description,
                    "parameters": parameters,
                }
            }),
            // A freeform tool has no JSON Schema; bridge it as a single
            // `input` string parameter with the grammar in the description.
            ToolDef::Custom {
                name,
                description,
                grammar,
            } => json!({
                "type": "local_tool",
                "function": {
                    "name": name,
                    "description": custom_description(description, grammar),
                    "parameters": {
                        "type": "object",
                        "properties": { "input": { "type": "string" } },
                        "required": ["input"],
                        "additionalProperties": false,
                    },
                }
            }),
            ToolDef::Remote { name } => json!({
                "type": "remote_tool",
                "name": name,
            }),
        })
        .collect()
}

/// A freeform tool's description with its input grammar appended, so the
/// model sees how to format the `input` string.
fn custom_description(description: &Option<String>, grammar: &str) -> String {
    match description {
        Some(d) if !d.is_empty() => format!("{d}\n\nInput grammar:\n{grammar}"),
        _ => format!("Input grammar:\n{grammar}"),
    }
}

/// The Raycast wire value for a role.
fn role_wire(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

/// The Raycast wire value for a tool-choice policy.
fn tool_choice_wire(choice: &ToolChoice) -> String {
    match choice {
        ToolChoice::Auto => "auto".to_string(),
        ToolChoice::None => "none".to_string(),
        ToolChoice::Required => "required".to_string(),
        ToolChoice::Named(name) => name.clone(),
    }
}

/// Patch an already-built request with the resolved region of the selected
/// account's egress. Called by the dispatcher after account selection (dev
/// gateway routes per account, so the region is only known then) — the
/// pipeline builds the request with the machine identity as a placeholder,
/// and this rewrites `locale` and the `<user-preferences>` block in place.
/// Byte-idempotent: applying twice yields the same wire as applying once
/// (`with_user_preferences` normalizes the separator to a single blank line
/// on every pass).
pub fn apply_region(request: &mut RaycastChatRequest, region: &crate::geo::Region) {
    request.locale = region.locale.clone();
    request.additional_system_instructions = with_user_preferences(
        request.additional_system_instructions.as_deref(),
        &region.locale,
        &region.timezone,
    );
}

/// Ensure `additional_system_instructions` carries the real client's
/// `<user-preferences>` block (frontend `vQi`) with the gateway-configured
/// locale + timezone. The real client always emits this block — its absence
/// is a fingerprint, and a block whose timezone contradicts the proxy egress
/// region is a cross-signal.
///
/// - Caller text containing an existing block → that block is replaced
///   (harnesses reuse a Raycast-shaped prompt); text before and after the
///   block is kept verbatim, with the post-block separator normalized to a
///   single blank line so repeated application is byte-stable.
/// - Caller text without one → the block is prepended, mirroring the real
///   client where user-preferences is the FIRST block of the suffix.
/// - No caller text → the block becomes the whole value.
fn with_user_preferences(
    system: Option<&str>,
    locale: &str,
    timezone: &str,
) -> Option<String> {
    let block = format!(
        "{USER_PREFERENCES_OPEN}\n  The user has the following system preferences:\n  - Display language: {locale}\n  - Regional format: {locale}\n  - Timezone: {timezone}\n  - Current Date: {}\n  - Respond in the language of the user's message, or in the display language when the message does not settle it. Use the regional format only to format dates, times, numbers, units, and currencies in your answers.\n{USER_PREFERENCES_CLOSE}",
        crate::util::current_date()
    );
    let Some(system) = system.filter(|s| !s.trim().is_empty()) else {
        return Some(block);
    };
    match (
        system.find(USER_PREFERENCES_OPEN),
        system.find(USER_PREFERENCES_CLOSE),
    ) {
        (Some(start), Some(close_start)) if close_start > start => {
            let before = system[..start].trim_end();
            let after = &system[close_start + USER_PREFERENCES_CLOSE.len()..];
            let rest = after.trim_start();
            let joined = match (before.is_empty(), rest.is_empty()) {
                (false, false) => format!("{before}\n\n{block}\n\n{rest}"),
                (false, true) => format!("{before}\n\n{block}"),
                (true, false) => format!("{block}\n\n{rest}"),
                (true, true) => block,
            };
            Some(joined)
        }
        _ => Some(format!("{block}\n\n{system}")),
    }
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use crate::core::message::Attachment;
    use base64::Engine;

    /// 测试用固定地区身份;`with_user_preferences` 断言以其字段为准。
    fn test_region() -> crate::geo::Region {
        crate::geo::Region {
            locale: "zh-CN".to_string(),
            timezone: "Asia/Shanghai".to_string(),
        }
    }

    fn test_region_en() -> crate::geo::Region {
        crate::geo::Region {
            locale: "en-US".to_string(),
            timezone: "Europe/Berlin".to_string(),
        }
    }

    fn sample_png() -> Attachment {
        // 1x1 PNG bytes.
        let data = base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
            .unwrap();
        Attachment::Inline {
            media_type: "image/png".into(),
            data,
        }
    }

    fn request_with(messages: Vec<Message>) -> RaycastChatRequest {
        let mut canonical = crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::ChatCompletions,
            "m",
        );
        canonical.messages = messages;
        build_chat_request(&canonical, "openai", "test", &test_region(), false)
    }

    /// 指纹回归:无图请求的 wire 字节必须与加图功能之前完全一致。
    /// pending_uploads 是 serde(skip) 侧车,不参与序列化。
    #[test]
    fn plain_text_request_wire_is_unchanged_by_image_support() {
        let mut canonical = crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::ChatCompletions,
            "m",
        );
        canonical.messages = vec![
            Message::text(Role::System, "Be brief"),
            Message::text(Role::User, "hello"),
        ];
        canonical.system = Some("Be brief".into());
        let request = build_chat_request(&canonical, "openai", "test", &test_region(), false);
        let json = serde_json::to_value(&request).unwrap();
        let messages = json["messages"].as_array().unwrap();
        // 每条消息只有 role/content,content 只有 text — 没有 attachments 字段。
        for message in messages {
            let obj = message.as_object().unwrap();
            assert!(obj.keys().all(|k| k == "role" || k == "content"), "{obj:?}");
            assert!(obj["content"].as_object().unwrap().contains_key("text"));
            assert!(
                !obj["content"]
                    .as_object()
                    .unwrap()
                    .contains_key("attachments")
            );
        }
        assert!(request.pending_uploads.is_empty());
    }

    /// 指纹回归(2026-11-25 抓包对齐):
    /// - `mid_conversation` 恒为 `{system_messages:true, tool_changes:true}`;
    /// - `tool_choice` 仅在调用方显式选择时出现,带工具也不默认注入。
    #[test]
    fn mid_conversation_advertised_and_tool_choice_not_auto_injected() {
        let mut canonical = crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::ChatCompletions,
            "m",
        );
        canonical.messages = vec![Message::text(Role::User, "hi")];
        canonical.tools = vec![crate::core::tools::ToolDef::Remote {
            name: "web_search".into(),
        }];
        let request = build_chat_request(&canonical, "openai", "test", &test_region(), false);
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(
            json["mid_conversation"],
            serde_json::json!({"system_messages": true, "tool_changes": true})
        );
        assert!(json.get("tool_choice").is_none(), "no default tool_choice");

        // 显式选择时照发。
        canonical.tool_choice = Some(crate::core::tools::ToolChoice::Required);
        let request = build_chat_request(&canonical, "openai", "test", &test_region(), false);
        assert_eq!(request.tool_choice.as_deref(), Some("required"));
    }

    /// 带图用户消息:pending_uploads 按消息序号排队,序列化时不出现
    /// (fileId 由 dispatcher 上传后回填才入 wire)。
    #[test]
    fn image_messages_queue_pending_uploads_with_message_index() {
        let request = request_with(vec![
            Message::text(Role::User, "first"),
            Message::with_attachments(Role::User, "look", vec![sample_png()]),
        ]);
        assert_eq!(request.pending_uploads.len(), 1);
        assert_eq!(request.pending_uploads[0].message_index, 1);
        assert!(matches!(
            &request.pending_uploads[0].attachment,
            crate::core::message::Attachment::Inline { media_type, .. } if media_type == "image/png"
        ));
        let json = serde_json::to_value(&request).unwrap();
        let messages = json["messages"].as_array().unwrap();
        // wire 上暂无 attachments(等 fileId 回填),文本未动。
        assert!(
            !messages[1]["content"]
                .as_object()
                .unwrap()
                .contains_key("attachments")
        );
        assert_eq!(messages[1]["content"]["text"], "look");
    }

    /// 回放限制:超过 20 张图的更早附件剥除,文本加占位符;最近的保留。
    #[test]
    fn older_images_over_replay_limit_get_omission_placeholder() {
        let mut messages = Vec::new();
        for i in 0..25 {
            messages.push(Message::with_attachments(
                Role::User,
                format!("msg{i}"),
                vec![sample_png()],
            ));
        }
        let request = request_with(messages);
        // 20 个进 pending_uploads(最新的)。
        assert_eq!(request.pending_uploads.len(), 20);
        assert_eq!(request.pending_uploads[0].message_index, 5);
        let json = serde_json::to_value(&request).unwrap();
        let wire = json["messages"].as_array().unwrap();
        // msg0..msg4 被降级:文本带占位符。
        for (index, wire_message) in wire.iter().enumerate().take(5) {
            let text = wire_message["content"]["text"].as_str().unwrap();
            assert!(
                text.contains(crate::core::message::IMAGE_OMITTED_PLACEHOLDER),
                "msg{index}: {text}"
            );
        }
        // msg5 之后文本原样。
        assert_eq!(wire[5]["content"]["text"], "msg5");
    }

    /// thread_id 派生不受附件影响(附件不进 seed)——同一会话发图前后
    /// thread_id 稳定,与官方客户端的 chat 生命周期一致。
    #[test]
    fn thread_id_ignores_attachments() {
        let plain = request_with(vec![Message::text(Role::User, "hi")]);
        let with_image = request_with(vec![Message::with_attachments(
            Role::User,
            "hi",
            vec![sample_png()],
        )]);
        assert_eq!(plain.thread_id, with_image.thread_id);
    }

    /// 带生图能力的模型:自动注入 gpt_image remote tool(catalog 当前主推的
    /// 生图工具名;官方 preset 的 "image_generation" 是 type 不是名字);
    /// 不带能力的不注入,已有同名 local tool 也不注入。tool_choice 不被
    /// 默认注入(2026-11-25 抓包:客户端 tools 非空也不发该字段)。
    #[test]
    fn image_generation_remote_tool_injection_follows_model_ability() {
        let canonical = || {
            let mut c = crate::core::request::CanonicalRequest::new(
                crate::core::protocol::Protocol::ChatCompletions,
                "m",
            );
            c.messages = vec![Message::text(Role::User, "draw a cat")];
            c
        };
        let without = build_chat_request(&canonical(), "openai", "test", &test_region(), false);
        assert!(
            !serde_json::to_string(&without.tools)
                .unwrap()
                .contains("gpt_image"),
            "no ability → no gpt_image remote tool"
        );
        let with = build_chat_request(&canonical(), "openai", "test", &test_region(), true);
        assert_eq!(
            serde_json::to_value(&with.tools).unwrap(),
            serde_json::json!([
                {"type": "remote_tool", "name": "web_search"},
                {"type": "remote_tool", "name": "search_images"},
                {"type": "remote_tool", "name": "gpt_image"}
            ])
        );
        assert_eq!(with.tool_choice, None, "no auto-injected tool_choice");

        // 客户端自己带来了同名工具 → 不重复注入;缺的 search_images 照补。
        let mut explicit = canonical();
        explicit.tools = vec![
            crate::core::tools::ToolDef::Remote {
                name: "gpt_image".into(),
            },
            crate::core::tools::ToolDef::Remote {
                name: "web_search".into(),
            },
        ];
        let request = build_chat_request(&explicit, "openai", "test", &test_region(), true);
        assert_eq!(
            request.tools.len(),
            3,
            "own gpt_image + own web_search + injected search_images"
        );
        assert!(
            serde_json::to_string(&request.tools)
                .unwrap()
                .matches("web_search")
                .count()
                == 1,
            "no duplicate web_search"
        );

        // 同名的 Local 工具(客户端自定义实现)同样抑制注入 —— 去重按
        // 名字,不分种类,避免上游同时看到 local 和 remote 两个同名工具。
        let mut local = canonical();
        local.tools = vec![crate::core::tools::ToolDef::Local {
            name: "gpt_image".into(),
            description: None,
            parameters: serde_json::json!({"type":"object","properties":{}}),
        }];
        let request = build_chat_request(&local, "openai", "test", &test_region(), true);
        assert_eq!(request.tools.len(), 3, "gpt_image local + 2 web remote");
        assert_eq!(
            request.tools[0]["type"], "local_tool",
            "client-owned tool wins over injection"
        );
    }

    /// `<user-preferences>` 块注入/替换:无调用方 system → 整块;有块 →
    /// 原位替换(其余保留);无块 → 前置。
    #[test]
    fn user_preferences_block_injected_and_replaced() {
        // 2026-12-07 抓包对齐:四行字段(Display language/Regional format/
        // Timezone/Current Date)+ 语言指令行。Current Date 用当日日期。
        let expected = format!(
            "<user-preferences>\n  The user has the following system preferences:\n  - Display language: en-US\n  - Regional format: en-US\n  - Timezone: America/New_York\n  - Current Date: {}\n  - Respond in the language of the user's message, or in the display language when the message does not settle it. Use the regional format only to format dates, times, numbers, units, and currencies in your answers.\n</user-preferences>",
            crate::util::current_date()
        );
        // 无 system:块即全部。
        assert_eq!(
            with_user_preferences(None, "en-US", "America/New_York").as_deref(),
            Some(expected.as_str())
        );

        // 有旧块(旧格式也能被识别替换):替换,timezone 跟新配置,块前文本保留。
        let existing = "<user-preferences>\n  The user has the following system preferences:\n  - Locale: zh-CN\n  - Timezone: Asia/Shanghai\n</user-preferences>\n\n<memory_system>keep</memory_system>";
        let replaced = with_user_preferences(Some(existing), "en-US", "America/New_York").unwrap();
        assert!(replaced.starts_with("<user-preferences>"));
        assert!(replaced.contains("- Display language: en-US"));
        assert!(replaced.contains("- Regional format: en-US"));
        assert!(replaced.contains("- Timezone: America/New_York"));
        assert!(replaced.contains("- Current Date: "));
        assert!(!replaced.contains("Asia/Shanghai"));
        assert!(replaced.ends_with("<memory_system>keep</memory_system>"));

        // 无块:前置。
        let plain = with_user_preferences(Some("Be brief"), "en-US", "America/New_York").unwrap();
        assert!(plain.starts_with("<user-preferences>"));
        assert!(plain.ends_with("Be brief"));
        assert!(plain.contains("</user-preferences>\n\nBe brief"));

        // 空 system 同 None。
        assert_eq!(
            with_user_preferences(Some("  "), "en-US", "America/New_York").as_deref(),
            Some(expected.as_str())
        );

        // 块前有文本(奇偶形状/残留分隔符):前文 verbatim 保留。
        let with_prefix = "<memory>recall</memory>\n\n<user-preferences>\n  - Timezone: Asia/Shanghai\n</user-preferences>\nBe brief";
        let replaced =
            with_user_preferences(Some(with_prefix), "en-US", "America/New_York").unwrap();
        assert!(replaced.starts_with("<memory>recall</memory>"));
        assert!(replaced.contains("- Timezone: America/New_York"));
        assert!(replaced.ends_with("Be brief"));
    }

    /// apply_region 字节幂等:两次应用与一次应用逐字节一致(分隔符归一为
    /// 单个空行;衰减会让线上 wire 漂移出 builder 断言的形状)。
    /// with_user_preferences 是 apply_region 的全部内容,直接对它断言。
    /// 注意:Current Date 行随日期轮转,跨午夜连续应用可能不同 —— 测试在
    /// 同一毫秒窗口内完成,实际风险可忽略,但理论上存在。
    #[test]
    fn apply_region_is_byte_idempotent() {
        for system in [
            None,
            Some("Be brief"),
            Some(
                "<user-preferences>\n  The user has the following system preferences:\n  - Timezone: Asia/Shanghai\n</user-preferences>\n\nBe brief",
            ),
        ] {
            let once = with_user_preferences(system, "en-US", "America/New_York").unwrap();
            let twice = with_user_preferences(Some(&once), "en-US", "America/New_York").unwrap();
            let thrice = with_user_preferences(Some(&twice), "en-US", "America/New_York").unwrap();
            assert_eq!(once, twice, "second application must be byte-identical");
            assert_eq!(twice, thrice, "third application must be byte-identical");
        }
    }

    /// Wire 上 additional_system_instructions 恒带 user-preferences 块
    /// (真客户端恒发;缺块是指纹)。
    #[test]
    fn chat_request_carries_user_preferences_block() {
        let mut canonical = crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::ChatCompletions,
            "m",
        );
        canonical.messages = vec![Message::text(Role::User, "hi")];
        canonical.system = Some("Be brief".into());
        let request = build_chat_request(&canonical, "openai", "test", &test_region_en(), false);
        let additional = request.additional_system_instructions.unwrap();
        assert!(additional.contains("- Display language: en-US"));
        assert!(additional.contains("- Regional format: en-US"));
        assert!(additional.contains("- Timezone: Europe/Berlin"));
        assert!(additional.contains("- Current Date: "));
        assert!(additional.contains("Be brief"));
    }

    /// Web remote 工具默认注入(2026-11-25 抓包:订阅模型恒带 web_search +
    /// search_images);与客户端同名工具去重;顺序在 local 工具之后。
    #[test]
    fn web_remote_tools_injected_by_default() {
        let mut canonical = crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::ChatCompletions,
            "m",
        );
        canonical.messages = vec![Message::text(Role::User, "hi")];
        let request = build_chat_request(&canonical, "openai", "test", &test_region(), false);
        assert_eq!(
            serde_json::to_value(&request.tools).unwrap(),
            serde_json::json!([
                {"type": "remote_tool", "name": "web_search"},
                {"type": "remote_tool", "name": "search_images"}
            ])
        );

        // 客户端带了 web_search(任意形态) → 只补 search_images。
        canonical.tools = vec![crate::core::tools::ToolDef::Local {
            name: "web_search".into(),
            description: None,
            parameters: serde_json::json!({"type":"object","properties":{}}),
        }];
        let request = build_chat_request(&canonical, "openai", "test", &test_region(), false);
        assert_eq!(
            serde_json::to_value(&request.tools).unwrap(),
            serde_json::json!([
                {"type": "local_tool", "function": {"name": "web_search", "description": serde_json::Value::Null, "parameters": {"type":"object","properties":{}}}},
                {"type": "remote_tool", "name": "search_images"}
            ])
        );
    }

    /// abilities.image_generation 的四种真实形状:裸 true / {supported:true} /
    /// catalog 的 {model:"..."}(线上实测 gpt-6.2-sol)/ 显式 false。
    #[test]
    fn image_generation_ability_shapes() {
        let raw = |ability_json: &str| -> bool {
            let json = format!(
                r#"{{"id":"a","model":"m","provider":"openai","abilities":{{"image_generation":{ability_json}}}}}"#
            );
            let model: crate::raycast::wire::RaycastRawModel = serde_json::from_str(&json).unwrap();
            model_supports_image_generation(&model)
        };
        assert!(raw("true"));
        assert!(raw(r#"{"supported":true}"#));
        assert!(raw(r#"{"enabled":true}"#));
        // 线上 catalog 形状:对象带 model 字段,无 supported/enabled 键。
        assert!(raw(r#"{"model":"gpt-image-1-mini"}"#));
        assert!(!raw("false"));
        assert!(!raw(r#"{"supported":false}"#));
        // 能力缺失 → false。
        let model: crate::raycast::wire::RaycastRawModel =
            serde_json::from_str(r#"{"id":"a","model":"m","provider":"openai"}"#).unwrap();
        assert!(!model_supports_image_generation(&model));
    }
}
