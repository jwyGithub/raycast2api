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

use crate::core::event::{CanonicalEvent, WebSearch};
use crate::core::message::ToolCall;
use crate::core::response::FinishReason;
use crate::core::usage::Usage;
use crate::log::context as debug;
use crate::log::format::{DeltaLogBuffer, truncate_for_log};
use crate::log::store::RequestLogStore;

use super::image::{ImageConsumer, fetch_upstream_image};
use super::parser::{late_usage, parse_frame};
use super::sse::SseDecoder;
use super::usage::{CachePricing, usd_nanos};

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
    let pricing = response.extensions().get::<CachePricing>().copied();
    let first = decode_events(response, log.clone(), timeout, pricing);
    stream! {
        let mut output_started = false;
        let mut first = std::pin::pin!(first);
        let mut truncated = false;
        while let Some(result) = first.next().await {
            match result {
                Ok(event) => {
                    let terminal = matches!(event, CanonicalEvent::Finish { .. } | CanonicalEvent::Error { .. });
                    if !matches!(&event, CanonicalEvent::WebSearchReferences(web_search)
                        if web_search.references.is_empty())
                    {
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
        let retry = debug::REQUEST_ID.scope(id.clone(), async { decode_events(response, log, timeout, pricing) }).await;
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
    mut pricing: Option<CachePricing>,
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
    let aliases = response
        .extensions_mut()
        .remove::<crate::filter::ToolAliases>();
    // Vision 日志捕获上下文(选号后由 dispatcher 挂上):store + 账号 + 模型。
    // 重试换号后随新响应更新。
    let vision = response
        .extensions_mut()
        .remove::<crate::vision::VisionCapture>();

    stream! {
        let mut alias_growth = crate::filter::MAX_GROWTH;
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
        // web_search 往返捕获(对齐真实客户端回放形态,见
        // charles/extracted_sonnet/8-req.json):上游把一次搜索拆成三个帧 —
        //   tool_calls(调用 id + verbatim arguments) → references(引用列表)
        //   → tool_completed(冒号 key 的结果 JSON 串)。
        // parser 把首尾两个帧放进 Frame 元数据;这里做跨帧关联:
        // - pending_web_call:最近一次 tool_calls 帧的调用,配给下一个
        //   references 事件;
        // - held_web_search:references 事件挂起,等它的 tool_completed
        //   结果串到了再合并下发(终帧/流尾强制冲刷,防丢);
        // - orphan_raw_result:tool_completed 先于 references 到达(罕见),
        //   挂起配给下一个 references 事件。
        let mut pending_web_call: Option<ToolCall> = None;
        let mut held_web_search: Option<WebSearch> = None;
        let mut orphan_raw_result: Option<String> = None;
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
                if frame.model_updated {
                    pricing = None;
                }
                if frame.image_arguments.is_some() { image_arguments = frame.image_arguments; }
                let late = if held_finish.is_some() {
                    frame.raw_usage.as_ref().and_then(late_usage)
                } else { None };
                let bill = pricing.and_then(|prices| {
                    let cost = usd_nanos(frame.raw_usage.as_ref()?.get("input_cost")?)?;
                    Some((prices, cost))
                });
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

                // web_search 跨帧关联:见 held_web_search 声明处的注释。
                if frame.web_search_call.is_some() {
                    pending_web_call = frame.web_search_call.clone();
                }
                if frame.tool_failed.is_some() {
                    // 搜索失败没有 references:挂着的调用/孤儿串作废,免得
                    // 串到流里后面的搜索上。
                    pending_web_call = None;
                    orphan_raw_result = None;
                }
                // 合并好的往返(web_search 已带 raw_result)。不能直接插回
                // events — 下面的暂扣步骤会把它当成新的 references 载荷再
                // 扣一次;必须等暂扣步骤跑完再插到最前。
                let mut merged: Option<WebSearch> = None;
                if let Some(web_search) = held_web_search.take() {
                    // references 事件还在等它的 tool_completed 结果帧。
                    if let Some(raw) = frame.web_search_result.clone() {
                        // 到了:合并 raw_result,在本帧(tool_completed 帧,
                        // 紧跟 references 帧)下发。
                        let mut web_search = web_search;
                        web_search.raw_result = Some(raw);
                        merged = Some(web_search);
                    } else {
                        held_web_search = Some(web_search);
                    }
                } else if let Some(raw) = frame.web_search_result.clone()
                    && (pending_web_call.is_some() || held_web_search.is_some())
                {
                    // tool_completed 先于 references 到达(罕见乱序):挂起,
                    // 配给下一个 references 事件。仅在流里确有 web_search 往返
                    // 时暂存 — 上游对其他 remote 工具也会发 tool_completed,
                    // 其 content 不能被误配给 web_search 的回放。
                    orphan_raw_result = Some(raw);
                }
                for event in &mut events {
                    if let CanonicalEvent::ToolCall(call) = event
                        && let Some(aliases) = &aliases
                        && let Err(error) = aliases.restore(call, &mut alias_growth)
                    {
                        *event = CanonicalEvent::Error { status: 502, message: error.to_string() };
                    }
                    if let CanonicalEvent::WebSearchReferences(web_search) = event
                        && !web_search.references.is_empty()
                    {
                        // call 已有就不覆盖:乱序时前一个往返的 references
                        // 事件刚被冲回 events,不能把新调用配给它。
                        if web_search.call.is_none()
                            && let Some(call) = pending_web_call.take()
                        {
                            web_search.call = Some(call);
                        }
                        if let Some(raw) = orphan_raw_result.take() {
                            web_search.raw_result = Some(raw);
                        }
                    }
                }
                // 非空的 references 载荷暂扣,等它的 tool_completed;空标记
                // (tool_calls 帧发的事件)直接透传,维持 output_started 语义。
                // 槽位被新事件顶掉前,先把还挂着的前一个按原样冲刷 —
                // 它的 tool_completed 没来,不能静默丢引用列表。
                if let Some(position) = events.iter().position(|event| {
                    matches!(event, CanonicalEvent::WebSearchReferences(web_search)
                        if !web_search.references.is_empty())
                }) {
                    let incoming = match events.remove(position) {
                        CanonicalEvent::WebSearchReferences(web_search) => web_search,
                        _ => unreachable!(),
                    };
                    if let Some(unfinished) = held_web_search.replace(incoming) {
                        events.insert(
                            position,
                            CanonicalEvent::WebSearchReferences(unfinished),
                        );
                    }
                }
                // 合并完成的往返在本帧下发(hold 步骤已跑完,不会被二次暂扣)。
                if let Some(web_search) = merged {
                    events.insert(0, CanonicalEvent::WebSearchReferences(web_search));
                }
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
                // 终帧冲刷:tool_completed 没来就不能让 Finish/Error 抢先
                // 结束流(下游适配器见 Finish 即停轮询)。必须在 held_finish
                // 处理之后跑 — 迟到 usage 补发的 Finish 也是在这里才进
                // events 的,先跑会漏掉那条路径。
                if held_web_search.is_some()
                    && let Some(position) = events.iter().position(|event| {
                        matches!(
                            event,
                            CanonicalEvent::Finish { .. } | CanonicalEvent::Error { .. }
                        )
                    })
                {
                    let web_search = held_web_search.take().unwrap();
                    events.insert(position, CanonicalEvent::WebSearchReferences(web_search));
                }
                for mut event in events {
                    if let (Some((prices, cost)), CanonicalEvent::Finish { usage, .. }) = (bill, &mut event) {
                        usage.cache_write_tokens = prices.write_tokens(usage, cost).unwrap_or(0);
                    }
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
                        CanonicalEvent::WebSearchReferences(web_search) => {
                            text_log.flush(&id);
                            crate::trace_info!(
                                "stream",
                                "web_search references: {} items{}{}",
                                web_search.references.len(),
                                web_search
                                    .call
                                    .as_ref()
                                    .map(|call| format!(" (call {})", call.id))
                                    .unwrap_or_default(),
                                if web_search.raw_result.is_some() {
                                    " (+tool_completed content)"
                                } else {
                                    ""
                                },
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

        // 挂起的 references(流尾也没等到它的 tool_completed 结果帧):按
        // 已有的内容冲刷;raw_result 缺失由 outbound 的回退路径兜底。
        if let Some(web_search) = held_web_search.take() {
            yield Ok(CanonicalEvent::WebSearchReferences(web_search));
        }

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
