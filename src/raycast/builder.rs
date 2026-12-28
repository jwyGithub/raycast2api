//! Assemble the Raycast chat request from canonical messages and model capabilities.
mod messages;
mod replay;
mod request;
pub use request::{PendingUpload, RaycastChatRequest};
mod tools;

pub use super::capabilities::{ModelAbilities, model_supports_image_generation};
pub use super::wire::RaycastMidConversation;
pub use replay::{ReplayPlan, attachment_identity, inline_identity, remote_identity, replay_plan};
pub use tools::{IMAGE_ENDPOINTS, IMAGE_TOOLS, is_image_tool, pin_image_tool};

use super::constants::IMAGE_REPLAY_LIMIT;
use crate::core::request::CanonicalRequest;
use crate::util::{current_timestamp, new_uuid};
use messages::{build_messages, derive_message_id, derive_thread_id};
use replay::pending_uploads;
use tools::{append_call_descriptions, build_tools, has_host_executed_tools, tool_choice_wire};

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

/// Build a chat body with the resolved model, region and available remote tools.
///
/// `abilities` are the selected model's abilities ([`ModelAbilities::from_model`]).
/// They decide whether the image remote tools are offered and whether — and in
/// which shape — the `mid_conversation` field is sent.
pub fn build_chat_request(
    canonical: &CanonicalRequest,
    provider: &str,
    model: &str,
    region: &crate::geo::Region,
    abilities: ModelAbilities,
) -> RaycastChatRequest {
    let locale = &region.locale;
    let timezone = &region.timezone;
    let replay = replay_plan(&canonical.messages, IMAGE_REPLAY_LIMIT);
    let tools = build_tools(&canonical.tools, abilities.image_generation);
    // The client's tool-call-description instruction rides at the end of the
    // addendum whenever a host-executed tool is on the wire.
    let host_executed_tools = has_host_executed_tools(&tools);
    RaycastChatRequest {
        model: model.to_string(),
        provider: provider.to_string(),
        messages: build_messages(&canonical.messages, &replay),
        filters: canonical.filters.clone(),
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
        additional_system_instructions: {
            let instructions = with_user_preferences(canonical.system.as_deref(), locale, timezone);
            if host_executed_tools {
                append_call_descriptions(instructions)
            } else {
                instructions
            }
        },
        reasoning_effort: canonical.reasoning_effort.map(|e| e.as_str().to_string()),
        // The real client only sends `tool_choice` when the caller explicitly
        // picked a policy (capture 2026-11-25: 8 tools on the wire, no
        // `tool_choice` field). Auto-injecting a default was a fingerprint.
        tool_choice: canonical.tool_choice.as_ref().map(tool_choice_wire),
        // Capability negotiation the client sends on chat requests whose model
        // advertises it (bundle `p6r`): both mid-conversation abilities, or
        // just system messages. Models with neither — every Gemini and the
        // older Claude models in the 2026-12-24 catalog — get no field at
        // all, so sending it unconditionally was a fingerprint.
        mid_conversation: abilities.mid_conversation,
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
#[path = "../../tests/unit/raycast/builder.rs"]
mod tests;
