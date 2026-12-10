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
        // Client parity (capture 2026-12-10): the real client declares every
        // image-capable remote tool after `search_images` returns the
        // catalog; the model picks per prompt (`flux` in the capture).
        // Declaring only `gpt_image` pins generation to one model — a
        // fingerprint and a capability loss.
        for name in IMAGE_REMOTE_TOOLS {
            if !offered(name) {
                tools.push(json!({
                    "type": "remote_tool",
                    "name": name,
                }));
            }
        }
    }
    let replay = replay_plan(&canonical.messages, IMAGE_REPLAY_LIMIT);
    RaycastChatRequest {
        model: model.to_string(),
        provider: provider.to_string(),
        messages: build_messages(&canonical.messages, &replay),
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
        timezone: timezone.to_string(),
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
        pending_uploads: pending_uploads(&canonical.messages, &replay),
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
/// Aligns with the real client 2.15.1 (`rjt` + `h6t`): the replay selection is
/// shared with [`build_messages`] through [`ReplayPlan`] so both agree exactly
/// on which attachments survive and which degrade.
fn pending_uploads(messages: &[Message], plan: &ReplayPlan) -> Vec<PendingUpload> {
    let mut uploads = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if message.role != Role::User {
            continue;
        }
        for (position, attachment) in message.attachments.iter().enumerate() {
            if plan.kept.contains(&(index, position)) {
                uploads.push(PendingUpload {
                    message_index: index,
                    attachment: attachment.clone(),
                });
            }
        }
    }
    // Oldest-first (wire order); stable per message position.
    uploads
}

// --- Replay selection (client 2.15.1 `rjt` alignment) ----------------------

/// Stable identity of inline attachment **bytes** across turns. The real
/// client dedupes by its server-assigned attachment `id` (`rjt`'s
/// `r.has(e.id)`); a stateless gateway re-derives the identity from content —
/// the same image re-sent on a later turn hashes to the same identity, so the
/// dedupe and count semantics match the client. The media type is
/// deliberately not part of the hash (it never varies for the same bytes in
/// practice, and excluding it keeps the dispatcher's cache key computable
/// before download sniffing).
pub fn inline_identity(data: &[u8]) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"inline:");
    hasher.update(data);
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

/// Stable identity of a remote image **URL**. Caveat (divergence from the
/// inline scheme, documented here for the next reader): the dispatcher's
/// fileId cache keys on the *downloaded bytes*, so the same image delivered as
/// a URL on one turn and inline bytes on another is one cache entry but two
/// replay identities — a rotating signed URL likewise counts each rotation
/// against the replay budget. The real client never faces this (its
/// attachments carry stable server ids); OpenAI-protocol clients send URLs
/// only for remote-hosted images, so the gateway treats URL identity as the
/// best available stand-in, matching the wire-shape fidelity the URL itself
/// preserves.
pub fn remote_identity(url: &str) -> String {
    use base64::Engine;
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"remote:");
    hasher.update(url.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

/// Identity of any attachment form; thin dispatcher-facing wrapper over
/// [`inline_identity`] / [`remote_identity`].
pub fn attachment_identity(attachment: &crate::core::message::Attachment) -> String {
    match attachment {
        crate::core::message::Attachment::Inline { data, .. } => inline_identity(data),
        crate::core::message::Attachment::Remote { url } => remote_identity(url),
    }
}

/// How many image attachments a request replays — the real client's default
/// (`rjt(e, 20)`), shrunk to `floor(limit/4)` when the upstream rejects an
/// oversized request with 413 (see the client's retry loop). The gateway keeps
/// the default; the 413 path is not implemented (the upstream has not produced
/// it for the gateway's shapes).
const IMAGE_REPLAY_LIMIT: usize = 20;

/// Which attachments survive the replay limit. Mirrors the client's `rjt`:
/// newest-first unique identities fill a budget of [`IMAGE_REPLAY_LIMIT`] **ids**
/// (not messages); when overflow exists, the oldest overflowed ids degrade in
/// whole batches of `max(1, ceil(limit / 2))`, so a 25-image history drops the
/// oldest 10 (not 5) — exactly the client's batch shape.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayPlan {
    /// (message_index, attachment_position) pairs that stay visible.
    pub kept: std::collections::BTreeSet<(usize, usize)>,
    /// (message_index, attachment_position) pairs degraded to placeholders,
    /// in wire order (oldest-first) — `build_messages` iterates it to place
    /// one sentence per degraded attachment.
    pub dropped: Vec<(usize, usize)>,
}

/// Compute the replay plan for a message list (client `rjt` + `h6t` behavior).
///
/// Client algorithm, verbatim in spirit:
/// 1. walk messages newest-first, attachments within a message newest-first,
///    collecting **unique** attachment identities (the budget counts distinct
///    ids — the same image attached to several turns replays everywhere but
///    counts once);
/// 2. if the unique count fits the limit, everything replays;
/// 3. otherwise the oldest `ceil(overflow / batch)`-batches worth of
///    identities degrade, where `batch = max(1, ceil(limit / 2))`.
pub fn replay_plan(messages: &[Message], limit: usize) -> ReplayPlan {
    // 1. Unique identities, oldest-last order (the client pushes newest first,
    //    so its array is newest→oldest; ours is oldest→newest of first
    //    appearance — position within it matches by reversal).
    let mut order: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut positions: Vec<(usize, usize, String)> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        // The canonical contract (core/message.rs) keeps attachments on User
        // messages only; an Assistant/Tool attachment would be silently
        // dropped here — the debug_assert makes the invariant cheap to catch
        // in tests instead of losing images without a trace.
        debug_assert!(
            message.attachments.is_empty() || message.role == Role::User,
            "only User messages carry attachments (canonical contract)"
        );
        if message.role != Role::User {
            continue;
        }
        for (position, attachment) in message.attachments.iter().enumerate() {
            let identity = attachment_identity(attachment);
            positions.push((index, position, identity.clone()));
            if seen.insert(identity.clone()) {
                order.push(identity);
            }
        }
    }
    let unique = order.len();
    let mut plan = ReplayPlan::default();
    if unique <= limit {
        plan.kept = positions
            .into_iter()
            .map(|(index, position, _)| (index, position))
            .collect();
        return plan;
    }
    // 2. Batch degradation of the oldest overflow identities (client:
    //    batch = max(1, ceil(limit/2)), dropped = ceil(overflow/batch) * batch
    //    capped at the unique count — `o = min(n, ceil((n - i) / a) * a)`).
    let batch = limit.div_ceil(2).max(1);
    let overflow = unique - limit;
    let dropped_ids = (overflow.div_ceil(batch) * batch).min(unique);
    let degrade: std::collections::HashSet<&String> = order[..dropped_ids].iter().collect();
    for (index, position, identity) in positions {
        if degrade.contains(&identity) {
            plan.dropped.push((index, position));
        } else {
            plan.kept.insert((index, position));
        }
    }
    plan
}

/// The client's per-attachment degradation sentence (`ijt`, 2.15.1). When an
/// attachment leaves the replay window the client replaces it with this exact
/// text (joined into the message with `\n\n` via `_6t`, or as the whole text
/// when the message had none) — not the vision-unsupported
/// `[image omitted: ...]` string, which is a different code path (`A6t`).
const IMAGE_REPLAY_PLACEHOLDER: &str = "[The earlier image was left out of this request to stay within image limits and is no longer visible. Do not describe it from memory; ask the user to attach it again if you need to see it.]";

/// The client's `_6t` placeholder join: nothing to add → text unchanged; empty
/// text → the placeholders alone (one per line); otherwise text + blank line +
/// placeholders joined by newlines.
fn append_placeholders(text: &mut String, placeholders: &[String]) {
    if placeholders.is_empty() {
        return;
    }
    let joined = placeholders.join("\n");
    if text.trim().is_empty() {
        *text = joined;
    } else {
        text.push_str("\n\n");
        text.push_str(&joined);
    }
}

// --- Generated-image replay stripping (client 2.15.1 alignment) ------------

/// The markdown shape `decode_events` injects for a generated image (the
/// `![generated image](...)` delta, with either an inline data URL or the
/// angle-bracket raw-URL fallback). Stripping keys on this exact prefix so
/// ordinary markdown images the caller wrote themselves are untouched.
const GENERATED_IMAGE_MARKDOWN_PREFIX: &str = "![generated image](";

/// Remove generated-image markdown segments from replayed assistant text.
///
/// Reverse-engineered (2.15.1 bundle, 2026-12-09): the real client stores a
/// generated image as a standalone `image-generation` history item and the
/// seed codec (`Eli`) drops it on the next turn — `case "image_generation"`:
/// count and break, no message. The wire serializer (`h6t`) has no assistant
/// image slot at all, and the dropped-event set (`Uhn`) lists
/// `image-generation` explicitly. The second-turn model never sees the old
/// image URL; "optimize the picture" works via upstream-side state plus the
/// new instruction.
///
/// The gateway has no such item type: the stream layer folds the image into
/// the assistant text as markdown, which inbound adapters replay verbatim.
/// Stripping that exact markdown here restores the client's behavior: the
/// upstream never sees a stale generated-image URL on the next turn. Text
/// before/after the segment survives (the client keeps surrounding text).
fn strip_generated_image_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;
    while let Some(start) = rest.find(GENERATED_IMAGE_MARKDOWN_PREFIX) {
        out.push_str(&rest[..start]);
        // The segment ends at the first `)` after the prefix. The data-URL
        // form closes normally; the angle-bracket fallback closes with `>)`.
        let after = &rest[start + GENERATED_IMAGE_MARKDOWN_PREFIX.len()..];
        let Some(end_rel) = after.find(')') else {
            // Unbalanced — treat as ordinary text (not ours) and stop.
            out.push_str(GENERATED_IMAGE_MARKDOWN_PREFIX);
            rest = after;
            break;
        };
        rest = &after[end_rel + 1..];
        changed = true;
    }
    out.push_str(rest);
    if changed {
        // The segment was surrounded by blank lines (`\n\n…\n\n` from the
        // stream layer); removing it would leave doubled blanks. Collapse the
        // joins so the seam reads as one paragraph break.
        let trimmed = out.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let mut collapsed = String::with_capacity(trimmed.len());
        let mut pending_blank = false;
        for line in trimmed.split('\n') {
            let is_blank = line.trim().is_empty();
            if is_blank {
                pending_blank |= !collapsed.is_empty();
            } else {
                if pending_blank {
                    collapsed.push_str("\n\n");
                    pending_blank = false;
                } else if !collapsed.is_empty() {
                    collapsed.push('\n');
                }
                collapsed.push_str(line);
            }
        }
        collapsed
    } else {
        out
    }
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
/// Image attachments: the newest [`IMAGE_REPLAY_LIMIT`] attachment identities
/// ride as `pending_uploads` (inline bytes or remote references, see
/// [`pending_uploads`]); the dispatcher uploads (or cache-hits) them and fills
/// the ids. Older ones degrade to the client's replay-limit sentence
/// ([`image_omitted_replay_placeholder`]), joined the way the client joins it.
fn build_messages(messages: &[Message], replay: &ReplayPlan) -> Vec<RaycastMessage> {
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

    // Replay degradation: placeholders ride per degraded attachment, in wire
    // order (the client collects them newest-first then joins; the join text
    // is order-insensitive beyond line order, and oldest-last matches the
    // message order the model reads).
    let mut placeholders: Vec<Vec<String>> = vec![Vec::new(); messages.len()];

    for (index, _position) in &replay.dropped {
        placeholders[*index].push(IMAGE_REPLAY_PLACEHOLDER.to_string());
    }

    for (index, message) in messages.iter().enumerate() {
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
        // Generated-image markdown is stripped from assistant text: the real
        // client drops image-generation artifacts on replay (see
        // [`strip_generated_image_markdown`]). Tool results keep their text —
        // the client's tool-result path never carries generated markdown.
        let text = if message.role == Role::Assistant {
            strip_generated_image_markdown(&message.text)
        } else {
            message.text.clone()
        };
        let mut wire = RaycastMessage::text(role, text);

        // A failed tool result is marked in-band: the upstream wire carries no
        // error flag on `role:"tool"` messages, so the failure rides in the
        // text the model reads.
        if message.role == Role::Tool && message.tool_error {
            wire.content.text = format!("{}{}", Message::error_marker(true), wire.content.text);
        }

        // Dropped (over-limit) attachments become the client's replay-limit
        // sentence; kept ones ride via pending_uploads — no wire field yet.
        append_placeholders(&mut wire.content.text, &placeholders[index]);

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

    out
}

/// The upstream remote tool that executes image generation server-side.
/// The real client resolves the name from the `ai/remote_tools` catalog
/// (extension id → tool name); the preset's `image_generation` string is the
/// *type* of the tool, not its wire name — injecting that string as a name
/// references a tool the server does not know and silently drops.
const IMAGE_GENERATION_TOOL: &str = "gpt_image";

/// Image-capable remote tools the real client declares on a generation turn.
/// Capture 2026-12-10 (`charles/生图-gpt-6-2-sol.chlz`, req3): after
/// `search_images` returns the image-tool catalog, the client declares all
/// eight — the model then picks one per prompt (it chose `flux` there, whose
/// output arrives as a Replicate proxy URL instead of the
/// `/gpt-image-2.6-sunburst/...` native form). Declaring only `gpt_image`
/// pins every gateway generation to that model — a fingerprint, and it
/// denies the model the cheaper/better-suited variants. Names must match
/// [`crate::raycast::parser::IMAGE_TOOLS`] so vision logging captures
/// whichever tool the model executes.
const IMAGE_REMOTE_TOOLS: [&str; 5] = [
    "dalle",
    "stable_diffusion",
    "nano_banana",
    "flux",
    "nano_banana_lite",
];

/// All image-generation endpoints (primary + variants), for the dashboard's
/// 生图管理 picker. Matches [`crate::raycast::parser::IMAGE_TOOLS`].
pub const IMAGE_ENDPOINTS: &[&str] = &[
    "gpt_image",
    "dalle",
    "stable_diffusion",
    "nano_banana",
    "flux",
    "nano_banana_lite",
];

/// Whether a wire tool object is one of the image-generation remote tools.
pub fn is_image_tool(tool: &serde_json::Value) -> bool {
    tool.get("type").and_then(|t| t.as_str()) == Some("remote_tool")
        && tool
            .get("name")
            .and_then(|n| n.as_str())
            .is_some_and(|name| {
                name == IMAGE_GENERATION_TOOL
                    || IMAGE_REMOTE_TOOLS.contains(&name)
            })
}

/// Pin the request to a single image-generation tool (dashboard 生图管理):
/// strip every other image remote tool so the upstream can only use the
/// selected endpoint. Capture-verified: the model picks per declared set —
/// `gpt_image`-only requests always produce the
/// `/gpt-image-2.6-sunburst/...` URL form. Invalid endpoint names keep all
/// tools (fail-open: a typo must not silently disable generation).
pub fn pin_image_tool(tools: &mut Vec<serde_json::Value>, endpoint: &str) {
    let valid = endpoint == IMAGE_GENERATION_TOOL || IMAGE_REMOTE_TOOLS.contains(&endpoint);
    if !valid {
        return;
    }
    tools.retain(|tool| {
        !is_image_tool(tool) || tool.get("name").and_then(|n| n.as_str()) == Some(endpoint)
    });
}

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
    request.timezone = region.timezone.clone();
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
fn with_user_preferences(system: Option<&str>, locale: &str, timezone: &str) -> Option<String> {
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
        Attachment::Inline {
            media_type: "image/png".into(),
            data: sample_png_data(),
        }
    }

    fn sample_png_data() -> Vec<u8> {
        // 1x1 PNG bytes.
        base64::engine::general_purpose::STANDARD
            .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
            .unwrap()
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

    /// 回放选择对齐真客户端 `rjt`(2.15.1):
    /// - 唯一身份计数 ≤ 20 → 全部保留;
    /// - 溢出时最老身份按批降级,batch = ceil(20/2) = 10;
    /// - 同一身份(同内容)跨多条消息只计一次(`r.has(e.id)`)。
    #[test]
    fn replay_plan_mirrors_client_rjt() {
        // 25 张不同的图:溢出 5 → 降级 ceil(5/10)*10 = 10 张(最老的)。
        let mut messages = Vec::new();
        for i in 0..25 {
            let mut data = sample_png_data();
            data.push(i as u8);
            messages.push(Message::with_attachments(
                Role::User,
                format!("msg{i}"),
                vec![Attachment::Inline {
                    media_type: "image/png".into(),
                    data,
                }],
            ));
        }
        let plan = replay_plan(&messages, IMAGE_REPLAY_LIMIT);
        assert_eq!(plan.kept.len(), 15, "25 unique, drop 10 (batch)");
        assert_eq!(plan.dropped.len(), 10);
        // 最老的 10 个 (msg0..msg9) 被降级。
        for i in 0..10 {
            assert!(plan.dropped.contains(&(i, 0)), "msg{i} must degrade");
        }
        for i in 10..25 {
            assert!(plan.kept.contains(&(i, 0)), "msg{i} must stay");
        }

        // 同一张图贴 25 轮:唯一身份只有 1,全部保留(客户端按 id 去重)。
        let same: Vec<_> = std::iter::repeat_with(|| {
            Message::with_attachments(Role::User, "same", vec![sample_png()])
        })
        .take(25)
        .collect();
        let plan = replay_plan(&same, IMAGE_REPLAY_LIMIT);
        assert_eq!(plan.kept.len(), 25);
        assert!(plan.dropped.is_empty());
    }

    /// 回放限制:超过 20 张唯一图的更早附件按批降级,文本带客户端 2.15.1
    /// 的回放占位句(`ijt`),不是 vision-unsupported 的 `[image omitted:...]`。
    #[test]
    fn older_images_over_replay_limit_get_replay_placeholder() {
        let mut messages = Vec::new();
        for i in 0..25 {
            let mut data = sample_png_data();
            data.push(i as u8);
            messages.push(Message::with_attachments(
                Role::User,
                format!("msg{i}"),
                vec![Attachment::Inline {
                    media_type: "image/png".into(),
                    data,
                }],
            ));
        }
        let request = request_with(messages);
        // 15 个进 pending_uploads(10 个按批降级)。
        assert_eq!(request.pending_uploads.len(), 15);
        assert_eq!(request.pending_uploads[0].message_index, 10);
        let json = serde_json::to_value(&request).unwrap();
        let wire = json["messages"].as_array().unwrap();
        let sentence = IMAGE_REPLAY_PLACEHOLDER;
        // msg0..msg9 被降级:文本 = 原文本 + 空行 + 占位句(客户端 `_6t` 拼接)。
        for (index, wire_message) in wire.iter().enumerate().take(10) {
            let text = wire_message["content"]["text"].as_str().unwrap();
            assert_eq!(text, format!("msg{index}\n\n{sentence}"), "msg{index}");
        }
        // msg10 之后文本原样。
        assert_eq!(wire[10]["content"]["text"], "msg10");
    }

    /// `_6t` 拼接语义:空文本 → 占位句即全部;非空 → `\n\n` 接续;无降级
    /// → 原文不动。
    #[test]
    fn placeholder_join_matches_client() {
        let sentence = IMAGE_REPLAY_PLACEHOLDER;
        // 空文本:占位句即全部(多条占位一句一行,对应客户端 `_6t` join)。
        let mut text = String::new();
        append_placeholders(&mut text, &[sentence.to_string(), sentence.to_string()]);
        assert_eq!(text, format!("{sentence}\n{sentence}"));
        // 非空文本:`\n\n` 接续。
        let mut body = "look".to_string();
        append_placeholders(&mut body, &[sentence.to_string()]);
        assert_eq!(body, format!("look\n\n{sentence}"));
        // 无降级:原文不动。
        let mut untouched = "plain".to_string();
        append_placeholders(&mut untouched, &[]);
        assert_eq!(untouched, "plain");
    }

    /// 生图 markdown 剥除(2.15.1 对齐):真客户端下一轮不回放生成图工件
    /// (seed codec `Eli` 的 image_generation case 只计数、不产生消息)。
    /// 网关的 assistant 文本里生图以 `![generated image](...)` 存在,builder
    /// 序列化 assistant 时剥掉。
    #[test]
    fn generated_image_markdown_is_stripped_from_replayed_assistant_text() {
        // 数据 URL 形式(stream 层下载成功):剥除,前后文本保留。
        let with_data = "Here is your icon:\n\n![generated image](data:image/png;base64,iVBOR)\n\nAnything else?";
        assert_eq!(
            strip_generated_image_markdown(with_data),
            "Here is your icon:\n\nAnything else?"
        );
        // 角括号 URL 形式(下载失败回退):同样剥除。
        let with_url = "\n\n![generated image](<https://cdn.example.com/a b.png>)\n\n";
        assert_eq!(strip_generated_image_markdown(with_url), "");
        // 多段生图一次剥净。
        let multiple =
            "![generated image](data:image/png;base64,A) and ![generated image](<https://x/y.png>)";
        assert_eq!(strip_generated_image_markdown(multiple), "and");
        // 普通 markdown 图片(调用方自己写的)不动。
        let ordinary = "![logo](https://example.com/logo.png) ![x](data:image/gif;base64,R0)";
        assert_eq!(strip_generated_image_markdown(ordinary), ordinary);
        // 未闭合的生图前缀:按普通文本保留(不是我们注入的形状)。
        let unbalanced = "text ![generated image](no close";
        assert_eq!(strip_generated_image_markdown(unbalanced), unbalanced);
        // wire 级回归:assistant 历史里的生图 markdown 不进上游请求,
        // user 消息里同样的文本不动(真客户端只丢 assistant 侧工件)。
        let mut canonical = crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::ChatCompletions,
            "m",
        );
        canonical.messages = vec![
            Message::text(Role::User, "draw an icon"),
            Message::text(
                Role::Assistant,
                "done\n\n![generated image](data:image/png;base64,iVBOR)",
            ),
            Message::text(
                Role::User,
                "optimize it ![generated image](data:image/png;base64,iVBOR)",
            ),
        ];
        let request = build_chat_request(&canonical, "openai", "test", &test_region(), false);
        assert_eq!(request.messages[1].content.text, "done");
        assert!(
            request.messages[2]
                .content
                .text
                .contains("![generated image](")
        );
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

    /// 带生图能力的模型:自动注入全部图像 remote tools(gpt_image + 其余
    /// 变体,对齐真客户端生图轮;2026-12-10 抓包:模型按 prompt 自选,该轮
    /// 选了 flux);不带能力的不注入,已有同名 local tool 也不注入。
    /// tool_choice 不被默认注入(2026-11-25 抓包:客户端 tools 非空也不发
    /// 该字段)。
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
                {"type": "remote_tool", "name": "gpt_image"},
                {"type": "remote_tool", "name": "dalle"},
                {"type": "remote_tool", "name": "stable_diffusion"},
                {"type": "remote_tool", "name": "nano_banana"},
                {"type": "remote_tool", "name": "flux"},
                {"type": "remote_tool", "name": "nano_banana_lite"}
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
