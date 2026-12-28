//! Components ② & ⑤ — the **client-protocol adapters**.
//!
//! Each conversation protocol (OpenAI Chat Completions, Anthropic Messages,
//! and OpenAI Responses) provides two adapters that meet the rest of the
//! gateway at the [canonical model](crate::core):
//!
//! * an [`InboundAdapter`] (②) that normalizes the protocol's request into a
//!   [`CanonicalRequest`], and
//! * an [`OutboundAdapter`] (⑤) that serializes a [`CanonicalResponse`] (or a
//!   stream of [`CanonicalEvent`]s, or a [`GatewayError`]) back into the
//!   protocol's wire shape.
//!
//! [OpenAI Images](images) accepts a single image prompt and encodes downloaded image bytes.
//!
//! Adapters are selected **per route at compile time** — a handler names the
//! concrete adapter types it uses, so there is no dynamic dispatch and the
//! canonical pipeline stays monomorphized.

use axum::response::Response;
use futures_util::Stream;

use crate::core::tools::ToolDef;
use crate::core::{CanonicalEvent, CanonicalRequest, CanonicalResponse};
use crate::error::GatewayError;

pub mod chat_completions;
mod constants;
pub mod images;
pub mod messages;
pub mod responses;
mod validate;

/// Present structured image results using the Markdown shared by the three conversation APIs.
pub(crate) fn chat_content(event: CanonicalEvent) -> CanonicalEvent {
    match event {
        CanonicalEvent::ImageFetched { image, .. } => {
            CanonicalEvent::TextDelta(format!("\n\n![generated image]({})\n\n", image.data_url()))
        }
        CanonicalEvent::ImageGenerated { url } => {
            CanonicalEvent::TextDelta(format!("\n\n![generated image](<{url}>)\n\n"))
        }
        event => event,
    }
}

/// Extract the display query from a web_search call's verbatim arguments
/// string: the first `queries` entry, falling back to `exact_query` /
/// `exploratory_query`. Used by the outbounds' hosted-search wire shapes
/// (`server_tool_use.input.query`, the Responses `web_search_call` action).
pub(crate) fn web_search_query(arguments: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return String::new();
    };
    if let Some(first) = value
        .get("queries")
        .and_then(|queries| queries.as_array())
        .and_then(|queries| queries.iter().find_map(|query| query.as_str()))
    {
        return first.to_string();
    }
    ["exact_query", "exploratory_query"]
        .iter()
        .find_map(|key| value.get(key).and_then(|value| value.as_str()))
        .map(str::to_string)
        .unwrap_or_default()
}

/// Render a web-search citation list as the markdown block shared by the
/// protocols without a wire-native citation shape (Chat Completions) and as
/// the visible source list under Responses' `web_search_call` item.
pub(crate) fn render_references_markdown(
    references: &[crate::core::event::WebReference],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::from("\n\n**Sources:**\n");
    for reference in references {
        let title = reference
            .title
            .replace('\\', "\\\\")
            .replace('[', "\\[")
            .replace(']', "\\]")
            .replace('`', "\\`")
            .replace(['\r', '\n'], " ");
        let url = reference
            .url
            .replace(['\r', '\n', ' '], "")
            .replace('(', "%28")
            .replace(')', "%29");
        let _ = writeln!(out, "- [{title}]({url})");
    }
    out
}

/// ② Normalizes one client protocol's request into a [`CanonicalRequest`].
///
/// The associated [`Request`](InboundAdapter::Request) is the protocol's typed
/// request body (deserialized by the handler's `Json` extractor); `parse`
/// applies the protocol's mapping rules and any request-level validation.
pub trait InboundAdapter {
    /// The protocol's typed request body.
    type Request;

    /// Map a protocol request into the canonical request, or fail with a
    /// client-facing [`GatewayError`].
    fn parse(request: Self::Request) -> Result<CanonicalRequest, GatewayError>;
}

/// ⑤ Serializes canonical output back into one client protocol's wire shape.
///
/// The methods are associated functions (no `self`): an outbound adapter is a
/// zero-sized marker type chosen by the route. `model` is the *client-facing*
/// model id to echo back (not the resolved upstream model).
pub trait OutboundAdapter {
    /// Serialize a fully-aggregated response (the non-streaming path).
    fn render_complete(model: &str, response: &CanonicalResponse) -> Response;

    /// `render_complete` with the request's tool definitions, for protocols
    /// that render freeform (`custom`) tools differently. Defaults to
    /// ignoring the tools.
    fn render_complete_with_tools(
        model: &str,
        tools: &[ToolDef],
        response: &CanonicalResponse,
    ) -> Response {
        let _ = tools;
        Self::render_complete(model, response)
    }

    /// Serialize a stream of canonical events as this protocol's SSE response.
    fn stream<S>(model: &str, events: S) -> Response
    where
        S: Stream<Item = CanonicalEvent> + Send + 'static;

    /// `stream` with the request's tool definitions, for protocols that
    /// render freeform (`custom`) tools differently. Defaults to ignoring
    /// the tools.
    fn stream_with_tools<S>(model: &str, tools: &[ToolDef], events: S) -> Response
    where
        S: Stream<Item = CanonicalEvent> + Send + 'static,
    {
        let _ = tools;
        Self::stream(model, events)
    }

    /// `stream` with the request's tool definitions *and* the request itself,
    /// for protocols that need request context on the way out (the Anthropic
    /// adapter must answer Claude Code auto mode's server-side safety check).
    /// Defaults to [`stream_with_tools`](Self::stream_with_tools).
    fn stream_with_request<S>(model: &str, request: &CanonicalRequest, events: S) -> Response
    where
        S: Stream<Item = CanonicalEvent> + Send + 'static,
    {
        let _ = request;
        Self::stream_with_tools(model, &request.tools, events)
    }

    /// Render a gateway error in this protocol's error shape.
    fn render_error(error: GatewayError) -> Response;
}
