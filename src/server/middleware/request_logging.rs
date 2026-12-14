use crate::server::handlers::inference::InferenceRoute;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::StreamExt;
use std::net::SocketAddr;

use crate::log::context::{self as debug, REQUEST_ID};
use crate::statistics::{REQUEST_CONTEXT, RequestContext};
use crate::util;

use super::super::state::SharedState;
use super::auth::extract_api_key;

/// Buffer the inbound request body so it can be recorded in the request-log
/// store, then run the rest of the stack inside a [`REQUEST_ID`] scope so the
/// upstream and response writes correlate with it.
///
/// 数据库请求日志只记录推理接口；代理测试复用请求 ID 与控制台完成日志。
/// 数据库写入在阻塞区执行，失败不影响请求。
pub async fn request_logging(
    State(state): State<SharedState>,
    request: Request,
    next: Next,
) -> Response {
    // Only inference requests are logged (see the request-log spec): probe
    // endpoints must not write rows, and read routes (models/accounts/logs)
    // would pollute the log and shift pagination under the reader.
    //
    // count_tokens is answered locally and never touches upstream; the harness
    // calls it before every turn with the same conversation body the following
    // `/v1/messages` row already records, so capturing it would double the
    // stored rows, the buffered bodies, and the concurrency permits. It still
    // gets a completion console log (probe-style) and keeps auth.
    let path = request.uri().path();
    // 生图工作台:和推理一样缓存入站请求体并进入 REQUEST_ID scope ——
    // handler 里的 update_upstream / update_response / vision 记录都以
    // current_request_id() 为键,没有 scope 时全部落在 "-" 上,日志面板
    // 与 Vision 管理都查不到这次生图。
    if path == "/v1/images/workbench/generations" {
        return capture(
            state,
            request,
            next,
            crate::server::handlers::management::imagegen::MAX_BODY_BYTES,
        )
        .await;
    }
    let route = InferenceRoute::from_path(path).filter(|route| request.method() == route.method());
    if route == Some(InferenceRoute::CountTokens) {
        return log_completion(util::new_ulid(), request, next).await;
    }
    if route != Some(InferenceRoute::Generate) {
        if matches!(
            path,
            "/v1/proxies/test" | "/v1/proxies/test-config" | "/v1/proxies/exit-details"
        ) {
            return log_completion(util::new_ulid(), request, next).await;
        }
        return next.run(request).await;
    }

    let permit = match state.inference_slots.clone().try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            use axum::response::IntoResponse;
            return (axum::http::StatusCode::SERVICE_UNAVAILABLE, axum::Json(serde_json::json!({"error":{"message":"gateway concurrency limit reached","type":"overloaded_error"}}))).into_response();
        }
    };
    let response = capture(
        state,
        request,
        next,
        crate::server::handlers::inference::MAX_BODY_BYTES,
    )
    .await;
    let (parts, body) = response.into_parts();
    let stream = async_stream::stream! {
        let _permit = permit;
        let mut chunks = body.into_data_stream();
        while let Some(chunk) = chunks.next().await { yield chunk; }
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

fn request_context(request: &Request) -> RequestContext {
    let key = extract_api_key(request.headers());
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip());
    RequestContext {
        request_id: util::new_ulid(),
        requested_at: util::unix_secs() as i64,
        api_key: key.clone(),
        managed_key_id: request.extensions().get::<crate::key::KeyId>().cloned(),
        api_key_masked: key.as_deref().map(util::mask_api_key),
        request_ip: peer.map(|ip| ip.to_string()),
        client_session: crate::statistics::client_session_from_headers(request.headers()),
    }
}

async fn capture(state: SharedState, request: Request, next: Next, limit: usize) -> Response {
    let context = request_context(&request);
    let (parts, body) = request.into_parts();
    let mut chunks = body.into_data_stream();
    let mut captured = Vec::new();
    let (body, json) = loop {
        match chunks.next().await {
            Some(Ok(chunk)) if chunk.len() <= limit - captured.len() => {
                captured.extend_from_slice(&chunk);
            }
            Some(chunk) => {
                // Hand the original stream back to the protocol extractor for its rejection response.
                let replay =
                    futures_util::stream::iter([Ok(Bytes::from(captured)), chunk]).chain(chunks);
                break (Body::from_stream(replay), None);
            }
            None => {
                let json = debug::body_to_value(&captured);
                break (Body::from(captured), Some(json));
            }
        }
    };
    let id = context.request_id.clone();
    state.log.insert_inbound(
        &id,
        parts.method.as_str(),
        parts.uri.path(),
        Some(&parts.headers),
        json.as_ref(),
    );
    let request = Request::from_parts(parts, body);
    REQUEST_CONTEXT
        .scope(context, log_completion(id, request, next))
        .await
}

/// 推理和代理测试共用控制台完成日志；无需读取或保存请求正文。
async fn log_completion(id: String, request: Request, next: Next) -> Response {
    let started = std::time::Instant::now();
    let method = request.method().to_string();
    let path = request.uri().path().to_owned();
    // handler 的 Err(GatewayError) 已由 axum 渲染为错误响应,这里只看状态码。
    let response = REQUEST_ID.scope(id.clone(), next.run(request)).await;

    // 请求/响应配对的完成日志:状态码 + 耗时,统一 trace 格式。
    // 上游客户端登记实际使用的账号出口("direct" 或指定的代理 ID),这里一并
    // 输出;未发送上游请求时没有登记。
    let status = response.status();
    let elapsed_ms = started.elapsed().as_millis();
    match debug::take_channel(&id) {
        Some(channel) if status.is_success() => {
            crate::trace_info!(
                "http",
                "{} {} completed status={} via={} elapsed={}ms",
                method,
                path,
                status.as_u16(),
                channel,
                elapsed_ms,
            );
        }
        Some(channel) => {
            crate::trace_warn!(
                "http",
                "{} {} completed status={} via={} elapsed={}ms",
                method,
                path,
                status.as_u16(),
                channel,
                elapsed_ms,
            );
        }
        None if status.is_success() => {
            crate::trace_info!(
                "http",
                "{} {} completed status={} elapsed={}ms",
                method,
                path,
                status.as_u16(),
                elapsed_ms,
            );
        }
        None => {
            crate::trace_warn!(
                "http",
                "{} {} completed status={} elapsed={}ms",
                method,
                path,
                status.as_u16(),
                elapsed_ms,
            );
        }
    }
    response
}

/// Deferred upstream requests run while the body is polled, after the HTTP handler's task locals have exited.
pub(in crate::server) fn scoped_body<S: futures_util::Stream>(
    frames: S,
) -> impl futures_util::Stream<Item = S::Item> {
    let channel = RequestChannel::new(debug::current_request_id());
    let statistics = REQUEST_CONTEXT.try_with(Clone::clone).ok();
    async_stream::stream! {
        let mut frames = std::pin::pin!(frames);
        loop {
            let next = REQUEST_ID.scope(channel.0.clone(), frames.next());
            let item = match &statistics {
                Some(context) => REQUEST_CONTEXT.scope(context.clone(), next).await,
                None => next.await,
            };
            let Some(item) = item else { break; };
            yield item;
        }
    }
}

// The middleware returns before deferred upstream calls register their channel.
// 中间件的 `←` 日志此时读不到通道,所以流结束时在这里补打一行。
struct RequestChannel(String, std::time::Instant);

impl RequestChannel {
    fn new(id: String) -> Self {
        Self(id, std::time::Instant::now())
    }
}

impl Drop for RequestChannel {
    fn drop(&mut self) {
        if let Some(channel) = debug::take_channel(&self.0) {
            crate::trace_info!(
                "http",
                "stream done via={} elapsed={:?}",
                channel,
                self.1.elapsed()
            );
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/server/middleware/request_logging.rs"]
mod tests;
