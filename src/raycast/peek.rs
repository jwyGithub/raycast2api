//! Stream peeking: inspects the leading SSE lines of a 200 chat response so
//! the client can detect in-stream rejections (usage limits, unconfirmed
//! email) *before* handing the stream to the caller, rotate accounts, and
//! re-send.
//!
//! The peek must be invisible when there is no error: whatever bytes were read
//! are spliced back in front of the remaining stream via `ByteStream`, and
//! the reconstructed [`reqwest::Response`] is byte-identical to what the
//! caller would have seen without peeking.
//!
//! Real Raycast streams do NOT start with the error payload directly — there
//! can be `event:`/comment keep-alive lines first. So the peek scans the
//! leading lines of the first chunk (stopping at the first `data:` line),
//! which is where a rejection shows up; content streams start with a `data:`
//! text delta instead and pass through untouched.

use futures_util::{Stream, StreamExt};
use std::sync::Arc;

use super::wire::{RaycastSseError, RaycastSsePayload};

/// A peeked in-stream error: the parsed `error` object plus the raw payload
/// (needed to splice it back when the error is *not* handled here).
pub struct PeekedError {
    pub parsed: RaycastSseError,
    pub raw: String,
}

impl PeekedError {
    pub fn message(&self) -> String {
        self.parsed
            .message
            .clone()
            .unwrap_or_else(|| "upstream error (no message provided)".to_string())
    }
}

/// Peek the leading SSE lines of a 200 stream for an error payload. Scans
/// every line of the first chunk until (and including) the first `data:` line
/// — rejections arrive before any content — and returns `Some` when that
/// payload carries an `error` object. Without an error the response is rebuilt
/// with every byte back in place, byte-identical to not peeking at all.
pub async fn peek_first_payload(
    mut response: reqwest::Response,
    timeout: std::time::Duration,
) -> (Option<PeekedError>, reqwest::Response) {
    let attempt = response
        .extensions_mut()
        .remove::<Arc<crate::statistics::Attempt>>();
    let (error, mut response) = peek_payload(response, timeout, attempt.as_deref()).await;
    if let Some(attempt) = attempt {
        response.extensions_mut().insert(attempt);
    }
    (error, response)
}

async fn peek_payload(
    response: reqwest::Response,
    timeout: std::time::Duration,
    attempt: Option<&crate::statistics::Attempt>,
) -> (Option<PeekedError>, reqwest::Response) {
    let status = response.status();
    let mut bytes = response.bytes_stream();
    let mut captured = Vec::new();
    let mut decoder = super::sse::SseDecoder::new();
    let mut error = None;
    let mut error_raw = String::new();
    let mut consumed = 0;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        match tokio::time::timeout_at(deadline, bytes.next()).await {
            Ok(Some(Ok(chunk))) => {
                captured.extend_from_slice(&chunk);
                if captured.len() > super::constants::MAX_PEEK_BYTES {
                    break;
                }
                if let Some(payload) = decoder.push_bytes(&chunk).into_iter().next() {
                    if let Some(attempt) = attempt {
                        let frame = super::parser::parse_frame(&payload, &mut Vec::new());
                        if let Some(usage) = frame.raw_usage {
                            attempt.observe_usage(usage);
                        }
                        for event in frame.events {
                            match event {
                                // The stream holds an empty finish until late usage or EOF.
                                crate::core::event::CanonicalEvent::Finish { usage, .. }
                                    if !usage.is_empty() =>
                                {
                                    attempt.finish("completed", None)
                                }
                                crate::core::event::CanonicalEvent::Error { message, .. } => {
                                    attempt.finish("failed", Some(&message))
                                }
                                _ => {}
                            }
                        }
                    }
                    if let Ok(parsed) = serde_json::from_str::<RaycastSsePayload>(&payload) {
                        error = parsed.error;
                        error_raw = payload;
                    }
                    // Consume only through the first data line; preserve subsequent payloads.
                    for line in captured.split_inclusive(|b| *b == b'\n') {
                        consumed += line.len();
                        if line.starts_with(b"data:") {
                            break;
                        }
                    }
                    break;
                }
            }
            Ok(Some(Err(error))) => {
                let replay =
                    futures_util::stream::iter([Ok(ByteChunk::from(captured)), Err(error)])
                        .chain(bytes);
                return (None, rebuild(status, replay, None));
            }
            Ok(None) => break,
            Err(_) => {
                let replay = futures_util::stream::iter([
                    Ok(ByteChunk::from(captured)),
                    Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "upstream first payload timeout",
                    )),
                ]);
                let response = axum::http::Response::builder()
                    .status(status)
                    .body(reqwest::Body::wrap_stream(replay))
                    .unwrap();
                return (None, reqwest::Response::from(response));
            }
        }
    }
    if let Some(parsed) = error {
        // 是流内错误:消费已扫描字节(错误行含前面的事件行),剩余接回流前端。
        let rest = &captured[consumed..];
        let chunk = (!rest.is_empty()).then(|| ByteChunk::copy_from_slice(rest));
        return (
            Some(PeekedError {
                parsed,
                raw: error_raw,
            }),
            rebuild(status, bytes, chunk),
        );
    }

    // 不是错误流:整个 chunk 原样放回。
    (
        None,
        rebuild(status, bytes, Some(ByteChunk::from(captured))),
    )
}

/// Splice an error payload back to the front of a stream so the downstream
/// parser still sees it (as [`CanonicalEvent::Error`]) — used for in-stream
/// errors that are *not* handled by account rotation.
///
/// [`CanonicalEvent::Error`]: crate::core::event::CanonicalEvent::Error
pub fn restore_payload(mut response: reqwest::Response, raw: &str) -> reqwest::Response {
    let attempt = response
        .extensions_mut()
        .remove::<Arc<crate::statistics::Attempt>>();
    let status = response.status();
    // 拼回完整 `data:` 行 —— 下游 SseDecoder 只认带前缀的 payload。
    let prefix = ByteChunk::from(format!("data: {raw}\n").into_bytes());
    let mut response = rebuild(status, response.bytes_stream().boxed(), Some(prefix));
    if let Some(attempt) = attempt {
        response.extensions_mut().insert(attempt);
    }
    response
}

/// Rebuild a [`reqwest::Response`] over a replaced byte stream, keeping the
/// original status. The SSE content type is the only header downstream code
/// cares about.
fn rebuild<S>(
    status: reqwest::StatusCode,
    stream: S,
    prefix: Option<ByteChunk>,
) -> reqwest::Response
where
    S: Stream<Item = reqwest::Result<ByteChunk>> + Send + 'static,
{
    let stream: ByteStream = match prefix {
        Some(prefix) => ByteStream::prefixed(stream.boxed(), prefix),
        None => ByteStream::plain(stream.boxed()),
    };
    let http_response = axum::http::Response::builder()
        .status(status)
        .header("content-type", "text/event-stream")
        .body(reqwest::Body::wrap_stream(stream))
        .expect("valid http response");
    reqwest::Response::from(http_response)
}

/// One chunk of a response byte stream.
type ByteChunk = axum::body::Bytes;

/// A byte stream with an optional buffer spliced in front: after a peek, the
/// read bytes are put back so the downstream [`SseDecoder`] never notices.
///
/// [`SseDecoder`]: super::sse::SseDecoder
struct ByteStream {
    inner: futures_util::stream::BoxStream<'static, reqwest::Result<ByteChunk>>,
    /// 待放回的缓冲;`None` = 已放完,直接透传 inner。
    prefix: Option<ByteChunk>,
}

impl Stream for ByteStream {
    type Item = reqwest::Result<ByteChunk>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        if let Some(prefix) = self.prefix.take() {
            return std::task::Poll::Ready(Some(Ok(prefix)));
        }
        std::pin::Pin::new(&mut self.inner).poll_next(cx)
    }
}

impl ByteStream {
    /// 把 `prefix` 拼在 `inner` 前面(空缓冲等价于 [`ByteStream::plain`])。
    fn prefixed(
        inner: futures_util::stream::BoxStream<'static, reqwest::Result<ByteChunk>>,
        prefix: impl Into<ByteChunk>,
    ) -> Self {
        let prefix: ByteChunk = prefix.into();
        Self {
            inner,
            prefix: (!prefix.is_empty()).then_some(prefix),
        }
    }

    /// 无前缀,直接透传。
    fn plain(inner: futures_util::stream::BoxStream<'static, reqwest::Result<ByteChunk>>) -> Self {
        Self {
            inner,
            prefix: None,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/raycast/peek.rs"]
mod tests;
