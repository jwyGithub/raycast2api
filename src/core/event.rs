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
    /// search. The upstream delivers one payload per search with the full
    /// reference list; the parser passes each list through as one event.
    WebSearchReferences(Vec<WebReference>),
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
