use super::replay::ReplayPlan;
use crate::core::message::{Message, Role};
use crate::raycast::wire::{RaycastMessage, RaycastRequestToolCall};
use crate::util::{derive_ulid, derive_uuid, new_ulid, new_uuid};
use serde_json::json;

/// The client's per-attachment degradation sentence (`ijt`, 2.15.1). When an
/// attachment leaves the replay window the client replaces it with this exact
/// text (joined into the message with `\n\n` via `_6t`, or as the whole text
/// when the message had none) — not the vision-unsupported
/// `[image omitted: ...]` string, which is a different code path (`A6t`).
pub(super) const IMAGE_REPLAY_PLACEHOLDER: &str = "[The earlier image was left out of this request to stay within image limits and is no longer visible. Do not describe it from memory; ask the user to attach it again if you need to see it.]";

/// The client's `_6t` placeholder join: nothing to add → text unchanged; empty
/// text → the placeholders alone (one per line); otherwise text + blank line +
/// placeholders joined by newlines.
pub(super) fn append_placeholders(text: &mut String, placeholders: &[String]) {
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
pub(super) fn strip_generated_image_markdown(text: &str) -> String {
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
pub(super) fn derive_thread_id(messages: &[Message]) -> String {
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
pub(super) fn derive_message_id(messages: &[Message]) -> String {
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
/// captures succeed with signatures entirely absent). The signature is
/// therefore best-effort: whatever the client echoes back rides only on the
/// terminal assistant message of the CURRENT turn (the captured wire shape).
/// The gateway's own Messages stream drops late signatures (`StreamEncoder`),
/// so clients may legitimately send none. A naive "keep the loop after the
/// last user message" gate failed because client-adjacent user texts like
/// "Tool loaded." (emitted alongside tool results) masquerade as a new turn.
///
/// Image attachments: the newest [`super::replay::IMAGE_REPLAY_LIMIT`] attachment identities
/// ride as `pending_uploads` (inline bytes or remote references, see
/// [`super::replay::pending_uploads`]); the dispatcher uploads (or cache-hits) them and fills
/// the ids. Older ones degrade to the client's replay-limit sentence
/// ([`IMAGE_REPLAY_PLACEHOLDER`]), joined the way the client joins it.
pub(super) fn build_messages(messages: &[Message], replay: &ReplayPlan) -> Vec<RaycastMessage> {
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
        // Preserve only the signature attached to the final assistant turn.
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
/// The Raycast wire value for a role.
fn role_wire(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}
