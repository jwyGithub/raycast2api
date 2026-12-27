//! Consume a single image-tool invocation, retaining image references and the original usage.
use std::sync::Arc;

use futures_util::{Stream, StreamExt};
use serde_json::Value;

use super::Transport;
use super::client::RaycastClient;
use super::image::{ImageConsumer, fetch_upstream_image};
use super::transport::SendContext;
use super::{parser::parse_frame, sse::SseDecoder};
use crate::core::event::CanonicalEvent;
use crate::core::image::ImageData;
use crate::error::GatewayError;
use crate::log::store::RequestLogStore;
use crate::statistics::{Attempt, CallContext};

pub(crate) enum ImageUpdate {
    Ping,
    Preparing,
    Generating {
        size: Option<String>,
        count: Option<u32>,
    },
    Available(String),
    Complete(Generation),
}

#[derive(Default)]
pub(crate) struct Generation {
    urls: Vec<String>,
    pub created: u64,
    pub text: String,
    pub usage: Option<Value>,
    pub arguments: Option<String>,
    /// 上游本轮按顺序发起的全部生图工具调用 `{id, arguments, status, error?}`;
    /// 模型被拦截后会自行改写重试,`arguments` 只保留最后一次。
    pub calls: Vec<Value>,
    pub finished: bool,
    pub attempt: Option<Arc<Attempt>>,
}

impl Generation {
    pub(crate) async fn download(
        &self,
        client: &RaycastClient,
        consumer: ImageConsumer,
    ) -> Result<(String, ImageData), GatewayError> {
        let url = self.urls.last().ok_or_else(|| GatewayError::Upstream {
            status: 502,
            message: "Image backend returned no image.".into(),
        })?;
        // Workbench previews the last result. Public single-image requests require a terminal frame and one distinct image.
        if matches!(consumer, ImageConsumer::OpenAiImages)
            && (!self.finished || self.urls.iter().any(|other| other != url))
        {
            return Err(GatewayError::Upstream {
                status: 502,
                message: "Image backend did not complete a single-image result.".into(),
            });
        }
        let channels = client.fetch_clients(Transport::ChatFetch)?;
        let image = fetch_upstream_image(&channels, url, consumer).await?;
        Ok((url.clone(), image))
    }

    fn observe_usage(&mut self, usage: Value, attempt: Option<&Attempt>) {
        // Cost, credits and token counts can arrive on separate frames.
        match (&mut self.usage, usage) {
            (Some(Value::Object(previous)), Value::Object(fields)) => previous.extend(fields),
            (slot, usage) => *slot = Some(usage),
        }
        if let (Some(attempt), Some(usage)) = (attempt, &self.usage) {
            attempt.observe_usage(usage.clone());
        }
    }
}

impl RaycastClient {
    pub(crate) async fn generate_image<'a>(
        &self,
        token: &str,
        body: &str,
        log: &'a RequestLogStore,
        request_id: &'a str,
        inference: Option<(&CallContext, &str)>,
    ) -> Result<impl Stream<Item = Result<ImageUpdate, GatewayError>> + Send + use<'a>, GatewayError>
    {
        let context = match inference {
            Some((call, email)) => SendContext::Inference {
                call,
                email,
                reserved: None,
            },
            None => SendContext::Dashboard {
                log,
                id: request_id,
            },
        };
        let request = self
            .build_chat_post(token, &crate::util::new_device_id(), body)
            .build()?;
        let mut response = self
            .send(request, Transport::ChatFetch, context)
            .await
            .map_err(|error| match error {
                GatewayError::Upstream { status: 504, .. } if inference.is_none() => {
                    GatewayError::Upstream {
                        status: 504,
                        message: "等待上游响应头超时".into(),
                    }
                }
                error => error,
            })?;
        let attempt = response.extensions_mut().remove::<Arc<Attempt>>();
        Ok(read_generation(
            response,
            log,
            request_id,
            attempt,
            inference.is_none(),
            self.config.get().upstream_timeout(),
        ))
    }
}

fn read_generation<'a>(
    response: reqwest::Response,
    log: &'a RequestLogStore,
    request_id: &'a str,
    attempt: Option<Arc<Attempt>>,
    workbench: bool,
    timeout: std::time::Duration,
) -> impl Stream<Item = Result<ImageUpdate, GatewayError>> + Send + 'a {
    async_stream::stream! {
        let status = response.status();
        let mut chunks = response.bytes_stream();
        let mut decoder = SseDecoder::new();
        let mut notifications = Vec::new();
        let mut raw = Vec::new();
        let mut result = Generation::default();
        let mut failure = None;
        // 不设生图总时长上限:前端通过中止请求停止生图。两次收到数据之间的
        // 等待有上限:直连客户端不带读取超时,所以在这里等每一帧;超过上游
        // 超时仍没有数据,就按读取失败处理。账号代理的客户端另有自己的读取
        // 超时,两者取先到的那一个。
        loop {
            let chunk = match tokio::time::timeout(timeout, chunks.next()).await {
                Ok(Some(Ok(bytes))) => Some(bytes),
                Ok(None) => None,
                Ok(Some(Err(error))) => {
                    failure = Some(GatewayError::Upstream { status: 502, message: format!("读取上游响应失败: {error}") });
                    break;
                }
                Err(_) => {
                    failure = Some(GatewayError::Upstream {
                        status: 502,
                        message: format!(
                            "读取上游响应失败: 上游在 {} 秒内没有返回新的数据",
                            timeout.as_secs()
                        ),
                    });
                    break;
                }
            };
            // Flush the final data line even if the upstream omitted the newline.
            let bytes = match &chunk {
                Some(bytes) => { raw.extend_from_slice(bytes); bytes.as_ref() }
                None => b"\n",
            };
            if status.is_success() {
                for payload in decoder.push_bytes(bytes) {
                    crate::trace_debug!("imagegen", "upstream SSE payload: {}", payload);
                    let frame = parse_frame(&payload, &mut notifications);
                    if let Some(usage) = frame.raw_usage { result.observe_usage(usage, attempt.as_deref()); }
                    if workbench && frame.ping { yield Ok(ImageUpdate::Ping); }
                    if let Some((id, message)) = frame.tool_failed
                        && let Some(call) = result.calls.iter_mut().find(|call| call["id"] == id)
                    {
                        call["status"] = "failed".into();
                        call["error"] = message.into();
                    }
                    if let Some(args) = frame.image_arguments {
                        result.calls.push(serde_json::json!({
                            "id": frame.image_call_id,
                            "arguments": serde_json::from_str(&args).unwrap_or_else(|_| Value::String(args.clone())),
                            "status": "started",
                        }));
                        result.arguments = Some(args);
                        if workbench { yield Ok(ImageUpdate::Preparing); }
                    }
                    for event in frame.events {
                        match event {
                            CanonicalEvent::ImageGenerationStarted { size, count } if workbench => {
                                yield Ok(ImageUpdate::Generating { size, count });
                            }
                            CanonicalEvent::TextDelta(delta) => result.text.push_str(&delta),
                            CanonicalEvent::ImageGenerated { url } if failure.is_none() => {
                                result.created = crate::util::unix_secs();
                                result.urls.push(url.clone());
                                if let Some(call) = result.calls.iter_mut().rev().find(|call| call["status"] == "started") {
                                    call["status"] = "completed".into();
                                }
                                yield Ok(ImageUpdate::Available(url));
                            }
                            CanonicalEvent::Finish { .. } => result.finished = true,
                            CanonicalEvent::Error { status, message } => failure = Some(GatewayError::Upstream { status, message }),
                            _ => {}
                        }
                    }
                }
            }
            if chunk.is_none() { break; }
        }
        let raw = String::from_utf8_lossy(&raw);
        log.update_response(request_id, &raw);
        if !status.is_success() {
            let message: String = raw.chars().take(300).collect();
            failure = Some(if status == reqwest::StatusCode::UNAUTHORIZED {
                GatewayError::TokenInvalid { message }
            } else {
                GatewayError::Upstream { status: status.as_u16(), message }
            });
        } else if failure.is_none() && result.urls.is_empty() && !(workbench && result.finished) {
            failure = Some(GatewayError::Upstream { status: 502, message: "上游未返回图片(工具未执行或被拒)".into() });
        }
        if let Some(error) = failure {
            if let Some(attempt) = attempt { attempt.fail(&error); }
            yield Err(error);
        } else {
            if result.usage.is_none() && !result.urls.is_empty() {
                crate::trace_warn!("imagegen", "generation succeeded but no usage frame found in upstream response");
            }
            result.attempt = attempt;
            yield Ok(ImageUpdate::Complete(result));
        }
    }
}
