//! Component ⑥ (streaming form) — **Canonical Events**.
//!
//! The Raycast SSE parser (⑦) turns each upstream event into one of these
//! provider-agnostic deltas. Streaming outbound adapters (⑤) translate them
//! into their protocol's SSE event sequence; the non-streaming path folds them
//! into a [`CanonicalResponse`].
//!
//! [`CanonicalResponse`]: crate::core::response::CanonicalResponse

use serde::Serialize;

use super::message::ToolCall;
use super::response::FinishReason;
use super::usage::Usage;

/// One reference (web-search citation) surfaced by the upstream's server-side
/// web search: a page the search consulted, with its title and URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebReference {
    pub title: String,
    pub url: String,
    /// Short content excerpt, when the upstream provides one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// One server-side `web_search` round-trip, as the upstream delivers it across
/// three SSE payloads (`tool_calls` → `references` → `tool_completed`).
///
/// `call` and `raw_result` are the *replay* wire data: the real Raycast client
/// echoes the call (id + verbatim arguments string) and the `tool_completed`
/// content string back upstream as an assistant `tool_calls` + `role:"tool"`
/// pair on the next turn. The gateway captures both so its outbound adapters
/// can hand clients a block pair that round-trips into the identical shape
/// (see `charles/extracted_sonnet/8-req.json`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WebSearch {
    /// The reference list from the `references` payload.
    pub references: Vec<WebReference>,
    /// The call as the `tool_calls` notification delivered it — its id is the
    /// `tool_call_id` the replay must carry, and `arguments` is the verbatim
    /// JSON string.
    pub call: Option<ToolCall>,
    /// The `tool_completed` payload's `content` string (colon-keyed references
    /// JSON), replayed verbatim as the tool message's `content.text`.
    pub raw_result: Option<String>,
}

impl WebSearch {
    /// A payload from the reference list alone, without call/result metadata.
    pub fn from_references(references: Vec<WebReference>) -> Self {
        Self {
            references,
            call: None,
            raw_result: None,
        }
    }
}

/// One increment of a completion, normalized across providers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalEvent {
    /// A chunk of reasoning/thinking text (think models only).
    ReasoningDelta(String),
    /// The provider's thought signature, emitted once reasoning ends.
    ThoughtSignature(String),
    /// A chunk of assistant body text.
    TextDelta(String),
    /// A complete tool call (Raycast delivers these whole, not char-by-char).
    ToolCall(ToolCall),
    /// References (web-search citations) from the upstream's server-side web
    /// search. One event per search: the upstream delivers the reference list
    /// in its own payload, which the stream layer holds until the search's
    /// `tool_completed` result arrives, merging the call/result replay
    /// metadata (see [`WebSearch`]) into the same event. An event with empty
    /// `references` is a marker recording that a search ran (usage-clamp
    /// signal), not a deliverable payload — outbounds skip it.
    WebSearchReferences(WebSearch),
    /// The upstream started generating an image (`generating_image`
    /// notification). Carries the requested size/count when present.
    ImageGenerationStarted {
        size: Option<String>,
        count: Option<u32>,
    },
    /// Upstream image location, also usable as a fallback when the download fails.
    ImageGenerated { url: String },
    /// Downloaded image and its original location, before protocol presentation.
    ImageFetched {
        url: String,
        image: super::image::ImageData,
    },
    /// The terminating event carrying the finish reason and usage.
    Finish { reason: FinishReason, usage: Usage },
    /// An upstream failure delivered *inside* a 200 SSE stream (e.g. a
    /// usage-limit rejection). Raycast reports some errors this way instead of
    /// an HTTP error status, so the parser surfaces them as a first-class event
    /// that no adapter may swallow.
    Error { status: u16, message: String },
}
