//! Bridges the Raycast SSE transport to the canonical event stream.
//!
//! `canonical_events_with_retry` owns the upstream [`reqwest::Response`] and yields a
//! provider-agnostic [`CanonicalEvent`] stream: it feeds the raw byte chunks
//! through the [`SseDecoder`], then maps each decoded `data:` payload with the
//! [`parser`](super::parser). This is the single place the byte transport meets
//! component ⑦, so every consumer — the streaming outbound adapters and the
//! non-streaming aggregation alike — observes exactly the same event sequence.
//!
//! Missing terminal events are distinguished from explicit upstream errors so
//! callers can retry a truncated response once, but only before any output is delivered.

use crate::error::GatewayError;
use async_stream::stream;
use futures_util::{Stream, StreamExt, future::BoxFuture};

use crate::core::event::CanonicalEvent;
use crate::core::response::FinishReason;
use crate::core::usage::Usage;
use crate::log::context as debug;
use crate::log::format::{DeltaLogBuffer, truncate_for_log};
use crate::log::store::RequestLogStore;

use super::image::{ImageConsumer, fetch_upstream_image};
use super::parser::{late_usage, parse_frame};
use super::sse::SseDecoder;

use std::sync::Arc;

fn premature_error() -> CanonicalEvent {
    CanonicalEvent::Error {
        status: 502,
        message: "upstream stream ended prematurely without finish_reason; any partial output has been preserved. Send a new request to continue.".into(),
    }
}

/// Retry unexpected SSE truncation once only if no output has been delivered;
/// `resend` re-issues the identical upstream request.
/// Drive one upstream chat SSE to canonical events, retrying an identical
/// request at most once when the stream truncates before any output.
///
/// 生成图片下载复用该响应已选账号的出口。发生重试换号时，从新响应更新客户端。
/// 直连账号只使用直连；代理账号只使用其指定代理，勾选回退后才可尝试直连。
/// `resend` re-issues the identical upstream request on retry.
pub(crate) fn canonical_events_with_retry(
    response: reqwest::Response,
    log: Arc<RequestLogStore>,
    timeout: std::time::Duration,
    resend: impl FnOnce() -> BoxFuture<'static, Result<reqwest::Response, GatewayError>>
    + Send
    + 'static,
) -> impl Stream<Item = CanonicalEvent> + Send + 'static {
    let id = debug::current_request_id();
    let first = decode_events(response, log.clone(), timeout);
    stream! {
        let mut output_started = false;
        let mut first = std::pin::pin!(first);
        let mut truncated = false;
        while let Some(result) = first.next().await {
            match result {
                Ok(event) => {
                    let terminal = matches!(event, CanonicalEvent::Finish { .. } | CanonicalEvent::Error { .. });
                    if !matches!(&event, CanonicalEvent::WebSearchReferences(references) if references.is_empty()) {
                        output_started = true;
                    }
                    yield event;
                    if terminal { return; }
                }
                Err(()) => { truncated = true; break; }
            }
        }
        if !truncated { return; }
        // Replaying generation cannot reliably reproduce text, reasoning, signatures or tool calls.
        if output_started {
            crate::trace_warn!("stream", "upstream SSE truncated after output started — preserving partial output, not retrying");
            yield premature_error();
            return;
        }
        crate::trace_warn!("stream", "upstream SSE truncated before output — retrying identical request once");
        let retry_started = std::time::Instant::now();
        crate::trace_trace!("stream", "SSE retry: sending identical request before any output (attempt=1 max=1)");
        let response = match resend().await {
            Ok(response) => {
                crate::trace_trace!("stream", "SSE retry: response received attempt=1 status={} elapsed={}ms", response.status(), retry_started.elapsed().as_millis());
                response
            }
            Err(error) => {
                crate::trace_trace!("stream", "SSE retry: request failed attempt=1 elapsed={}ms error={} — no retries remaining", retry_started.elapsed().as_millis(), error);
                let (status, message) = error.status_and_message();
                yield CanonicalEvent::Error { status: status.as_u16(), message };
                return;
            }
        };
        let retry = debug::REQUEST_ID.scope(id.clone(), async { decode_events(response, log, timeout) }).await;
        let mut retry = std::pin::pin!(retry);
        while let Some(result) = retry.next().await {
            let event = match result {
                Ok(event) => event,
                Err(()) => {
                    crate::trace_trace!("stream", "SSE retry: stream truncated again attempt=1 elapsed={}ms — no retries remaining", retry_started.elapsed().as_millis());
                    crate::trace_error!("stream", "upstream SSE retry also truncated — request failed");
                    yield premature_error();
                    return;
                }
            };
            if let CanonicalEvent::Error { status, message } = &event {
                crate::trace_trace!("stream", "SSE retry: upstream reported failure attempt=1 status={} message={} elapsed={}ms — no retries remaining", status, message, retry_started.elapsed().as_millis());
                yield event;
                return;
            }
            let terminal = matches!(event, CanonicalEvent::Finish { .. });
            if terminal {
                crate::trace_trace!("stream", "SSE retry: completed successfully attempt=1 elapsed={}ms", retry_started.elapsed().as_millis());
            }
            yield event;
            if terminal { return; }
        }
    }
}

/// Err(()) marks missing Finish/Error, distinct from an explicit upstream error.
fn decode_events(
    mut response: reqwest::Response,
    log: Arc<RequestLogStore>,
    timeout: std::time::Duration,
) -> impl Stream<Item = Result<CanonicalEvent, ()>> + Send + 'static {
    // Grab the correlation id *here*: the task-local REQUEST_ID scope is only
    // valid inside the handler, while the stream below is polled outside it.
    // The stream! block is an async move, so both are moved into it.
    let id = debug::current_request_id();
    // A retry may select a different account; image downloads follow that response.
    let fetch_clients = response
        .extensions_mut()
        .remove::<Vec<reqwest::Client>>()
        .unwrap_or_default();
    let attempt = response
        .extensions_mut()
        .remove::<Arc<crate::statistics::Attempt>>();
    // Vision 日志捕获上下文(选号后由 dispatcher 挂上):store + 账号 + 模型。
    // 重试换号后随新响应更新。
    let vision = response
        .extensions_mut()
        .remove::<crate::vision::VisionCapture>();

    stream! {
        let mut payloads = String::new();
        let mut payload_count = 0;
        let mut image_arguments = None;
        let mut bytes = response.bytes_stream();
        let mut decoder = SseDecoder::new();
        let mut text_log = DeltaLogBuffer::default();
        let mut notifications = Vec::new();
        // Vision 摘要截取 TextDelta 的前缀，在终结时回填本次识图记录。
        // 带图轮(agentic)多为过渡语,单轮识图即完整回答;仅诊断用。
        let mut vision_answer = String::new();
        let mut preview_remaining = if vision.as_ref().is_some_and(|capture| capture.capture_answer) {
            crate::vision::ANSWER_PREVIEW_CHARS
        } else { 0 };
        // 流是否以 Finish/Error 事件正常终结;断流时用来发合成错误。
        let mut stream_terminated = false;
        // 已打印过的通知数:每次增量打印新通知,避免重复刷屏。
        let mut seen_notifications = 0;

        // 读循环的退出原因:EOF / 读超时 / 传输错误,断流时写进日志和 attempt。
        let mut exit_reason = String::from("EOF (upstream closed the connection)");
        // 已解析但暂缓下发的 Finish(reason, usage):finish 帧缺 usage 时挂起,
        // 等迟到 usage 帧或流结束再补发,保证统计拿到完整 token 数。
        let mut held_finish: Option<(FinishReason, Usage)> = None;
        loop {
            let chunk = match tokio::time::timeout(timeout, bytes.next()).await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(_) => {
                    exit_reason = format!("read timeout (no data for {}s)", timeout.as_secs());
                    break;
                }
            };
            let Ok(chunk) = chunk else {
                // 上游传输层断连(连接重置/代理掐断):流没有 error payload、
                // 没有 finish 就直接没了。必须留痕,否则排查时终端日志
                // 看起来像"正常结束但没内容"。
                let err = crate::error::error_chain(&chunk.unwrap_err());
                crate::trace_error!(
                    "stream",
                    "upstream transport error: {} — stream ended prematurely after {} payloads (no finish_reason seen)",
                    err,
                    payload_count
                );
                exit_reason = format!("transport error: {err}");
                break;
            };
            for payload in decoder.push_bytes(&chunk) {
                if payload_count != 0 { payloads.push('\n'); }
                payloads.push_str(&payload);
                payload_count += 1;
                // ponytail: 打印原始 SSE 数据用于调试
                crate::trace_debug!("stream", "upstream SSE payload: {}", payload);
                let frame = parse_frame(&payload, &mut notifications);
                if frame.image_arguments.is_some() { image_arguments = frame.image_arguments; }
                let late = if held_finish.is_some() {
                    frame.raw_usage.as_ref().and_then(late_usage)
                } else { None };
                if let (Some(attempt), Some(usage)) = (&attempt, frame.raw_usage) {
                    attempt.observe_usage(usage);
                }

                // 上游通知(降级/限额提示等)挂在 notifications 里,只在
                // 出错时才被拼进错误消息。这里把新增的捞出来打到终端,
                // 否则"账号被降级到 luna"这种关键信息终端上完全不可见。
                if notifications.len() > seen_notifications {
                    for n in &notifications[seen_notifications..] {
                        crate::trace_warn!("stream", "upstream notification: {}", n);
                    }
                    seen_notifications = notifications.len();
                }

                let mut events = frame.events;
                // A finish frame without usage is held back: some providers
                // (gemini, captured 2026-12-07) ride the token accounting on a
                // later frame — the `{"complete":true}` sentinel, a dedicated
                // usage frame, or any other trailing payload. While a finish
                // is held, no Finish event may reach the adapters (they stop
                // at Finish and would end the stream before the late usage).
                if held_finish.is_none() {
                    let mut held_now = false;
                    for event in &events {
                        match event {
                            CanonicalEvent::Finish { reason, usage } if usage.is_empty() => {
                                held_finish = Some((*reason, *usage));
                                held_now = true;
                            }
                            CanonicalEvent::Finish { .. } => {
                                if let Some(attempt) = &attempt {
                                    attempt.finish("completed", None);
                                }
                            }
                            CanonicalEvent::Error { message, .. } => {
                                if let Some(attempt) = &attempt {
                                    attempt.finish("failed", Some(message));
                                }
                            }
                            _ => {}
                        }
                    }
                    if held_now {
                        events.retain(|event| {
                            !matches!(event, CanonicalEvent::Finish { usage, .. } if usage.is_empty())
                        });
                    }
                } else {
                    // A finish is already held. Terminal accounting moves out of
                    // the branch split below only for the held frame, so any
                    // stray events here must still be accounted: an Error after
                    // the finish frame still fails the Attempt (it is what the
                    // adapters see first), and an empty-usage Finish must be
                    // dropped — letting it through would end the stream on the
                    // wrong reason (e.g. Stop instead of the held ToolCalls)
                    // and leave the Attempt to be recorded as cancelled.
                    for event in &events {
                        if let CanonicalEvent::Error { message, .. } = event
                            && let Some(attempt) = &attempt
                        {
                            attempt.finish("failed", Some(message));
                        }
                    }
                    events.retain(
                        |event| !matches!(event, CanonicalEvent::Finish { usage, .. } if usage.is_empty()),
                    );
                    // Merge the late usage into the held finish: a usage frame,
                    // or a finish-shaped frame that carries usage (e.g. the
                    // `{"complete":true,"usage":{...}}` sentinel). The held
                    // frame's reason (tool_calls/stop/...) is authoritative.
                    let late = events.iter().find_map(|event| match event {
                        CanonicalEvent::Finish { usage, .. } if !usage.is_empty() => Some(*usage),
                        _ => None,
                    })
                    .or(late);
                    if let Some(late) = late {
                        let (reason, _) = held_finish.take().unwrap();
                        events.retain(
                            |event| !matches!(event, CanonicalEvent::Finish { .. }),
                        );
                        events.push(CanonicalEvent::Finish { reason, usage: late });
                        if let Some(attempt) = &attempt {
                            attempt.finish("completed", None);
                        }
                    }
                }
                for event in events {
                    // The outbound adapters stop polling the stream at `Finish`,
                    // so this generator's tail code never runs on the streaming
                    // path — record as soon as the terminating payload is seen.
                    // Anything after it is `[DONE]` / notifications.
                    if matches!(
                        event,
                        CanonicalEvent::Finish { .. } | CanonicalEvent::Error { .. }
                    ) {
                        stream_terminated = true;
                        log.update_response(&id, &payloads);
                        // Vision 摘要回填:与请求日志同步,在终结帧处执行
                        // (adapters 在 Finish 停止轮询,流尾代码不会跑)。
                        if let Some(capture) = &vision {
                            capture.store.fill_answer_preview(&id, &vision_answer);
                        }
                    }
                    // 打印解析后的规范事件:碎片 delta 攒行,其余逐条。
                    match &event {
                        CanonicalEvent::TextDelta(text) => {
                            text_log.push("text", text, &id);
                        if preview_remaining > 0 {
                                for ch in text.chars().take(preview_remaining) {
                                    vision_answer.push(ch);
                                    preview_remaining -= 1;
                                }
                            }
                        }
                        CanonicalEvent::ReasoningDelta(text) => {
                            text_log.push("reasoning", text, &id)
                        }
                        CanonicalEvent::ThoughtSignature(sig) => {
                            text_log.flush(&id);
                            crate::trace_info!("stream", "thought_signature: {}", truncate_for_log(sig));
                        }
                        CanonicalEvent::ToolCall(call) => {
                            text_log.flush(&id);
                            crate::trace_info!("stream", "tool_call: {} (id: {})", call.name, call.id);
                        }
                        CanonicalEvent::WebSearchReferences(references) => {
                            text_log.flush(&id);
                            crate::trace_info!(
                                "stream",
                                "web_search references: {} items",
                                references.len()
                            );
                        }
                        CanonicalEvent::ImageGenerationStarted { size, count } => {
                            crate::trace_info!("stream", "image_generation started size={:?} count={:?}", size, count);
                        }
                        CanonicalEvent::ImageGenerated { url } => {
                            text_log.flush(&id);
                            crate::trace_info!("stream", "image generated: {}", url);
                            match fetch_upstream_image(&fetch_clients, url, ImageConsumer::Chat).await {
                                Ok(image) => {
                                    if let Some(capture) = &vision {
                                        capture.record_generation(&id, url, image_arguments.as_deref(), &image);
                                    }
                                    yield Ok(CanonicalEvent::ImageFetched { url: url.clone(), image });
                                }
                                Err(error) => {
                                    crate::trace_warn!("stream", "image fetch failed, falling back to raw URL: {}", error);
                                    yield Ok(event);
                                }
                            }
                            continue;
                        }
                        CanonicalEvent::ImageFetched { .. } => {}
                        CanonicalEvent::Finish { reason, usage } => {
                            text_log.flush(&id);
                            crate::trace_info!("stream", "finish reason={:?} tokens={{input: {}, output: {}, cached: {}}}", reason, usage.input_tokens, usage.output_tokens, usage.cached_tokens);
                        }
                        CanonicalEvent::Error { status, message } => {
                            text_log.flush(&id);
                            crate::trace_error!("stream", "upstream error status={} message={}", status, message);
                        }
                    }
                    yield Ok(event);
                }
            }
        }

        // 流结束:刷出残留的缓冲。
        text_log.flush(&id);

        // 挂起的 Finish(缺 usage 的 finish 帧等到了流尾也没等来 usage 帧):
        // 原样补发,token 数为零,语义与改动前的立即下发一致。
        if let Some((reason, usage)) = held_finish {
            if let Some(attempt) = &attempt {
                attempt.finish("completed", None);
            }
            log.update_response(&id, &payloads);
            if let Some(capture) = &vision {
                capture.store.fill_answer_preview(&id, &vision_answer);
            }
            yield Ok(CanonicalEvent::Finish { reason, usage });
            return;
        }

        // 断流检测:整个流里既没有 Finish 也没有 Error 事件,就是上游
        // 静默掐断(连接被代理/上游重置)。发一个合成 Error 事件,让
        // 下游适配器能如实把失败传给客户端(Responses 会发
        // `response.failed` 而不是谎报 completed)。
        if !stream_terminated {
            if let Some(attempt) = &attempt {
                attempt.finish(
                    "interrupted",
                    Some(&format!("upstream stream ended without a terminal event: {exit_reason}")),
                );
            }
            crate::trace_error!(
                "stream",
                "upstream stream ended without finish: {} — synthesizing error event (payloads={})",
                exit_reason,
                payload_count
            );
            log.update_response(&id, &payloads);
            yield Err(());
        }

        // One raw `data:` payload per line, exactly as the upstream sent it
        // (non-streaming aggregation path polls the stream to completion).
        log.update_response(&id, &payloads);
    }
}

#[cfg(test)]
#[path = "../../tests/unit/raycast/stream.rs"]
mod tests;
