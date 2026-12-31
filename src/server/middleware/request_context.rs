//! 鉴权之后建立请求作用域。全局并发名额随响应体结束或丢弃而释放。

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use std::net::SocketAddr;
use std::time::Instant;
use tokio::sync::OwnedSemaphorePermit;

use crate::log::context::{self as debug, REQUEST_ID};
use crate::server::handlers::inference::InferenceRoute;
use crate::server::state::SharedState;
use crate::statistics::{REQUEST_CONTEXT, RequestContext};
use crate::util;

use super::auth::extract_api_key;

pub(in crate::server) async fn request_context(
    State(state): State<SharedState>,
    request: Request,
    next: Next,
) -> Response {
    in_context(&state, request, |request| next.run(request)).await
}

pub(super) async fn in_context<F: Future<Output = Response>>(
    state: &SharedState,
    request: Request,
    run: impl FnOnce(Request) -> F,
) -> Response {
    let path = request.uri().path();
    let route = InferenceRoute::from_path(path).filter(|route| request.method() == route.method());
    let permit = match route {
        Some(InferenceRoute::Generate | InferenceRoute::Messages) => {
            let Ok(permit) = state.inference_slots.clone().try_acquire_owned() else {
                let message = "gateway concurrency limit reached";
                if route == Some(InferenceRoute::Messages) {
                    return crate::protocol::messages::error::overloaded(message);
                }
                return (
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    axum::Json(
                        serde_json::json!({"error":{"message":message,"type":"overloaded_error"}}),
                    ),
                )
                    .into_response();
            };
            Some(permit)
        }
        // 工作台复用请求 ID 和统计上下文，不占推理接口的全局名额。
        _ if path == "/v1/images/workbench/generations" => None,
        _ => return run(request).await,
    };
    let context = from_request(&request);
    let guard = ResponseGuard {
        id: context.request_id.clone(),
        started: context.received_at,
        outcome: "dropped",
        _permit: permit,
    };
    let response = REQUEST_ID
        .scope(
            guard.id.clone(),
            REQUEST_CONTEXT.scope(context, run(request)),
        )
        .await;
    let (parts, body) = response.into_parts();
    let stream = async_stream::stream! {
        let mut guard = guard;
        let mut chunks = body.into_data_stream();
        while let Some(chunk) = chunks.next().await {
            if chunk.is_err() { guard.outcome = "body_error"; }
            yield chunk;
        }
        if guard.outcome == "dropped" { guard.outcome = "drained"; }
    };
    Response::from_parts(parts, Body::from_stream(stream))
}

fn from_request(request: &Request) -> RequestContext {
    let key = extract_api_key(request.headers());
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.ip());
    RequestContext {
        request_id: util::new_ulid(),
        requested_at: util::unix_secs() as i64,
        received_at: Instant::now(),
        api_key_masked: key.as_deref().map(util::mask_api_key),
        api_key: key,
        managed_key_id: request.extensions().get::<crate::key::KeyId>().cloned(),
        request_ip: peer.map(|ip| ip.to_string()),
        client_session: crate::statistics::client_session_from_headers(request.headers()),
    }
}

struct ResponseGuard {
    _permit: Option<OwnedSemaphorePermit>,
    id: String,
    started: Instant,
    outcome: &'static str,
}

impl Drop for ResponseGuard {
    fn drop(&mut self) {
        // 包括客户端未轮询响应体就断开的情形。
        debug::take_channel(&self.id);
        let elapsed_us = self.started.elapsed().as_micros() as u64;
        tracing::info!(request_id = %self.id, module = "http", outcome = self.outcome, elapsed_us,
            "[{}] - [http] - body {} elapsed_us={elapsed_us}", self.id, self.outcome);
    }
}

/// Deferred upstream requests run while the body is polled, after the HTTP handler's task locals have exited.
pub(in crate::server) fn scoped_body<S: futures_util::Stream>(
    frames: S,
) -> impl futures_util::Stream<Item = S::Item> {
    let channel = RequestChannel(debug::current_request_id(), Instant::now());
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

// 延迟上游请求在响应头发出后才登记出口，流结束或取消时再读取。
struct RequestChannel(String, Instant);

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
#[path = "../../../tests/unit/server/middleware/request_context.rs"]
mod tests;
