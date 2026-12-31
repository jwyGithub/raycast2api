//! 入站正文采集与响应头日志。生成请求的作用域和并发控制由外层中间件负责。

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use futures_util::StreamExt;
use std::time::Instant;

use crate::log::context::{self as debug, REQUEST_ID};
use crate::server::handlers::inference::InferenceRoute;
use crate::server::state::SharedState;
use crate::statistics::REQUEST_CONTEXT;
use crate::util;

/// 保留单独挂载该中间件时的上下文和准入行为。
pub async fn request_logging(
    State(state): State<SharedState>,
    request: Request,
    next: Next,
) -> Response {
    super::request_context::in_context(&state, request, |request| {
        record(State(state.clone()), request, next)
    })
    .await
}

pub(in crate::server) async fn record(
    State(state): State<SharedState>,
    request: Request,
    next: Next,
) -> Response {
    if let Ok(id) = REQUEST_CONTEXT.try_with(|context| context.request_id.clone()) {
        let request = capture(&state, request, &id).await;
        return log_completion(id, request, next).await;
    }
    // 本地计数和代理测试只记录耗时，不保存正文或占用生成名额。
    let path = request.uri().path();
    if (InferenceRoute::from_path(path) == Some(InferenceRoute::CountTokens)
        && request.method() == InferenceRoute::CountTokens.method())
        || matches!(
            path,
            "/v1/proxies/test" | "/v1/proxies/test-config" | "/v1/proxies/exit-details"
        )
    {
        let id = util::new_ulid();
        return REQUEST_ID
            .scope(id.clone(), log_completion(id, request, next))
            .await;
    }
    next.run(request).await
}

async fn capture(state: &SharedState, request: Request, id: &str) -> Request {
    let (parts, body) = request.into_parts();
    let mut chunks = body.into_data_stream();
    let mut captured = Vec::new();
    let (body, json) = loop {
        match chunks.next().await {
            Some(Ok(chunk)) => {
                captured.extend_from_slice(&chunk);
            }
            Some(Err(error)) => {
                // Hand the original stream back to the protocol extractor for its rejection response.
                let replay = futures_util::stream::iter([Ok(Bytes::from(captured)), Err(error)])
                    .chain(chunks);
                break (Body::from_stream(replay), None);
            }
            None => {
                let json = debug::body_to_value(&captured);
                break (Body::from(captured), Some(json));
            }
        }
    };
    state.log.insert_inbound(
        id,
        parts.method.as_str(),
        parts.uri.path(),
        Some(&parts.headers),
        json.as_ref(),
    );
    Request::from_parts(parts, body)
}

/// 推理和代理测试共用控制台完成日志；无需读取或保存请求正文。
async fn log_completion(id: String, request: Request, next: Next) -> Response {
    let received = REQUEST_CONTEXT
        .try_with(|context| context.received_at)
        .unwrap_or_else(|_| Instant::now());
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let capture_us = received.elapsed().as_micros();
    let response = next.run(request).await;
    let status = response.status();
    let channel = debug::take_channel(&id).unwrap_or_else(|| "-".into());
    let headers_us = received.elapsed().as_micros();
    if status.is_success() {
        crate::trace_info!(
            "http",
            "{method} {path} status={} via={channel} capture_us={capture_us} headers_us={headers_us}",
            status.as_u16()
        );
    } else {
        crate::trace_warn!(
            "http",
            "{method} {path} status={} via={channel} capture_us={capture_us} headers_us={headers_us}",
            status.as_u16()
        );
    }
    response
}

#[cfg(test)]
#[path = "../../../tests/unit/server/middleware/request_logging.rs"]
mod tests;
