use crate::server::handlers::inference::InferenceRoute;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::StreamExt;
use std::net::SocketAddr;
use std::time::Instant;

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
/// 入站数据提交到有界队列，由日志线程按顺序写库。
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
            None,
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
    capture(
        state,
        request,
        next,
        crate::server::handlers::inference::MAX_BODY_BYTES,
        Some(permit),
    )
    .await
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
        received_at: Instant::now(),
        api_key: key.clone(),
        managed_key_id: request.extensions().get::<crate::key::KeyId>().cloned(),
        api_key_masked: key.as_deref().map(util::mask_api_key),
        request_ip: peer.map(|ip| ip.to_string()),
        client_session: crate::statistics::client_session_from_headers(request.headers()),
    }
}

async fn capture(
    state: SharedState,
    request: Request,
    next: Next,
    limit: usize,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
) -> Response {
    let context = request_context(&request);
    let timing = BodyTiming {
        id: context.request_id.clone(),
        started: context.received_at,
        outcome: "dropped",
    };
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
    let response = REQUEST_CONTEXT
        .scope(context, log_completion(id, request, next))
        .await;
    let (parts, body) = response.into_parts();
    let stream = async_stream::stream! {
        let _permit = permit;
        let mut timing = timing;
        let mut chunks = body.into_data_stream();
        while let Some(chunk) = chunks.next().await {
            if chunk.is_err() { timing.outcome = "body_error"; }
            yield chunk;
        }
        if timing.outcome == "dropped" { timing.outcome = "drained"; }
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

struct BodyTiming {
    id: String,
    started: Instant,
    outcome: &'static str,
}

impl Drop for BodyTiming {
    fn drop(&mut self) {
        // 包括客户端未轮询响应体就断开的情形。
        debug::take_channel(&self.id);
        let elapsed_us = self.started.elapsed().as_micros() as u64;
        tracing::info!(request_id = %self.id, module = "http", outcome = self.outcome, elapsed_us,
            "[{}] - [http] - body {} elapsed_us={elapsed_us}", self.id, self.outcome);
    }
}

/// 推理和代理测试共用控制台完成日志；无需读取或保存请求正文。
async fn log_completion(id: String, request: Request, next: Next) -> Response {
    let received = REQUEST_CONTEXT
        .try_with(|context| context.received_at)
        .unwrap_or_else(|_| Instant::now());
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    REQUEST_ID.scope(id.clone(), async {
        let capture_us = received.elapsed().as_micros();
        let response = next.run(request).await;
        let status = response.status();
        let channel = debug::take_channel(&id).unwrap_or_else(|| "-".into());
        let headers_us = received.elapsed().as_micros();
        if status.is_success() {
            crate::trace_info!("http", "{method} {path} status={} via={channel} capture_us={capture_us} headers_us={headers_us}",status.as_u16());
        } else {
            crate::trace_warn!("http", "{method} {path} status={} via={channel} capture_us={capture_us} headers_us={headers_us}",status.as_u16());
        }
        response
    }).await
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
                "deferred stream via={} elapsed={:?}",
                channel,
                self.1.elapsed()
            );
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/server/middleware/request_logging.rs"]
mod tests;
