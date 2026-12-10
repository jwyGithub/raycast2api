//! `/v1/imagegen` — 生图管理:控制台直接发起生图,指定图像工具端点。
//!
//! 组装一条单消息合成请求走与推理相同的上游管道,但把图像 remote tools
//! 裁剪到所选端点 —— 上游按声明集选择工具(抓包 2026-12-10 验证:只声明
//! `gpt_image` 时上游必用 gpt_image,URL 形态 `/gpt-image-2.6-sunburst/`)。
//! 结果图片复用 vision 存储(kind=generation),面板查看/删除与客户端生图
//! 记录一致。
use axum::Json;
use axum::extract::State;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use crate::core::message::{Message, Role};
use crate::core::request::CanonicalRequest;
use crate::core::protocol::Protocol;
use crate::error::GatewayError;
use crate::raycast::builder::IMAGE_ENDPOINTS;
use crate::server::pipeline;
use crate::server::state::SharedState;

/// `POST /v1/imagegen/endpoints` — 可选端点 + 有生图能力的模型 + 代理列表。
pub async fn endpoints(
    State(state): State<SharedState>,
) -> Result<Json<ImageEndpoints>, GatewayError> {
    let models = state
        .models()
        .await?
        .into_iter()
        .filter(|model| pipeline::model_supports_image_generation_public(model))
        .map(|model| model.id)
        .collect();
    let proxies = state
        .proxies
        .list()?
        .into_iter()
        .map(|item| item.proxy.id)
        .collect();
    Ok(Json(ImageEndpoints {
        endpoints: IMAGE_ENDPOINTS,
        models,
        proxies,
    }))
}

#[derive(Debug, Serialize)]
pub struct ImageEndpoints {
    pub endpoints: &'static [&'static str],
    pub models: Vec<String>,
    /// 可选代理 ID(空列表 = 未配置代理)。
    pub proxies: Vec<String>,
}

/// `POST /v1/imagegen/run` 请求体。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunParams {
    /// 图像工具端点:上游只见这一个图像工具,必用它生图。
    pub endpoint: String,
    /// 生图提示词。
    pub prompt: String,
    /// 目标模型 ID(必须带生图能力)。缺省用列表里第一个。
    pub model: Option<String>,
    /// 代理 ID:只在绑定该代理的账号里选号,chat 与图片下载都走该通道;
    /// 不传 = 直连/账号默认路由。
    pub proxy: Option<String>,
}

/// `POST /v1/imagegen/run` — 发起一次生图,返回图片 data URL 与花费。
pub async fn run(
    State(state): State<SharedState>,
    Json(params): Json<RunParams>,
) -> Result<impl IntoResponse, GatewayError> {
    let prompt = params.prompt.trim().to_owned();
    if prompt.is_empty() {
        return Err(GatewayError::BadRequest("提示词不能为空".into()));
    }
    let model_id = match &params.model {
        Some(id) => id.clone(),
        None => {
            let models = state.models().await?;
            models
                .iter()
                .find(|model| pipeline::model_supports_image_generation_public(model))
                .map(|model| model.id.clone())
                .ok_or_else(|| GatewayError::BadRequest("没有带生图能力的模型".into()))?
        }
    };
    // 校验模型存在且带生图能力(别名照常生效)。
    let model = state.resolve_model(&model_id).await?;
    if !pipeline::model_supports_image_generation_public(&model) {
        return Err(GatewayError::BadRequest(format!(
            "模型 {model_id} 不支持生图"
        )));
    }
    if !IMAGE_ENDPOINTS.contains(&params.endpoint.as_str()) {
        return Err(GatewayError::BadRequest(format!(
            "无效的生图端点 '{}':可选 {}",
            params.endpoint,
            IMAGE_ENDPOINTS.join("/")
        )));
    }
    if let Some(proxy) = &params.proxy {
        if state.proxies.get(&proxy.clone()).is_err() {
            return Err(GatewayError::BadRequest(format!(
                "代理 {proxy} 不存在"
            )));
        }
    }

    // 合成单消息请求:与推理同管道(stream=false 聚合),工具在 events()
    // 里按端点裁剪,账号轮询按所选代理过滤。
    let mut request = CanonicalRequest::new(Protocol::ChatCompletions, &model.id);
    request.messages = vec![Message::text(Role::User, &prompt)];
    request.stream = false;

    // 与推理请求同源:dashboard 请求也过 request_logging 中间件,task-local
    // REQUEST_ID 已就位;vision 记录与请求日志共用这个 id。统计 Attempt
    // 与推理一致预留 —— 金额回读靠它写进 statistics.usage_json。
    let reserved = crate::server::pipeline::reserve_attempt(&state, &request, &model, None)
        .unwrap_or(None);
    let events = pipeline::events(
        &state,
        &request,
        &model,
        "inference",
        None,
        reserved,
        Some(&params.endpoint),
        params.proxy.clone(),
    )
    .await?;

    // 消费事件:收 text(过渡语)、图片 URL、账号代理下载通道。
    use futures_util::StreamExt;
    let mut events = std::pin::pin!(events);
    let mut text = String::new();
    let mut image_url: Option<String> = None;
    let mut fetch_clients: Vec<reqwest::Client> = Vec::new();
    while let Some(event) = events.as_mut().next().await {
        match event {
            crate::core::event::CanonicalEvent::TextDelta(delta) => text.push_str(&delta),
            crate::core::event::CanonicalEvent::ImageGenerated { url } => {
                // 事件流不携带 response extensions(聚合消费),但 dispatcher
                // send_chat_on_proxy 的响应已把 fetch_clients 挂 extensions,
                // 这里取不到 —— 从代理/直连重建下载通道:
                // 选了代理 → 该代理的 ChatFetch 客户端;否则直连。
                if fetch_clients.is_empty() {
                    fetch_clients = match &params.proxy {
                        Some(proxy) => state
                            .proxies
                            .clients(proxy, state.settings.upstream_timeout())
                            .map(|(_, chat)| vec![chat])
                            .unwrap_or_default(),
                        None => vec![crate::proxies::direct_client(
                            state.settings.upstream_timeout(),
                        )],
                    };
                }
                image_url = Some(url);
            }
            crate::core::event::CanonicalEvent::Error { status, message } => {
                return Err(GatewayError::Upstream { status, message });
            }
            _ => {}
        }
    }
    let url = image_url
        .ok_or_else(|| GatewayError::Upstream {
            status: 502,
            message: "上游未返回图片(工具未执行或被拒)".into(),
        })?;

    // 图片下载:与 stream 层同源的多通道轮询(代理优先,失败退直连)。
    let (media_type, bytes) = download_image(&fetch_clients, &url).await?;

    // 精确金额:statistics.usage_json 由 Attempt 观察的原始 usage 写入,
    // 含上游 total_cost(美元)/total_credits(积分)。按 request_id 回读。
    let request_id = crate::log::context::current_request_id();
    let usage_json = state
        .statistics
        .usage_json_by_request(&request_id)
        .ok()
        .flatten();
    let total_cost = usage_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
        .and_then(|value| value["total_cost"].as_f64());
    state.vision.record(
        crate::vision::NewVisionLog {
            request_id: &request_id,
            account_email: "dashboard",
            requested_model: Some(&model.id),
            upstream_model: Some(&model.model),
            kind: "generation",
            arguments: Some(&serde_json::to_string(&serde_json::json!({
                "endpoint": params.endpoint,
                "prompt": prompt,
                "via": "dashboard",
                "proxy": params.proxy,
                "total_cost_usd": total_cost,
                "usage": usage_json,
            }))?),
            media_type: &media_type,
            data: &bytes,
            cache_hit: false,
        },
    );

    use base64::Engine;
    Ok(Json(serde_json::json!({
        "image_data_url": format!("data:{media_type};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&bytes)),
        "image_url": url,
        "endpoint": params.endpoint,
        "model": model.id,
        "request_id": request_id,
        "text": text,
        "total_cost_usd": total_cost,
        "usage": usage_json,
    })))
}

/// 下载生图结果:多通道轮询(与 stream 层 `fetch_image_data_url` 同构)。
/// 选了代理时通道是该代理的 ChatFetch 客户端;直连模式是直连客户端。
async fn download_image(
    clients: &[reqwest::Client],
    url: &str,
) -> Result<(String, Vec<u8>), GatewayError> {
    const IMAGE_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
    let mut last_error = GatewayError::Internal("no fetch channel configured".into());
    for client in clients {
        match client
            .get(url)
            .timeout(IMAGE_FETCH_TIMEOUT)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => {
                let media_type = response
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("image/png")
                    .split(';')
                    .next()
                    .unwrap_or("image/png")
                    .trim()
                    .to_owned();
                let bytes = response.bytes().await.map_err(GatewayError::from)?.to_vec();
                return Ok((media_type, bytes));
            }
            Ok(response) => {
                last_error = GatewayError::Upstream {
                    status: response.status().as_u16(),
                    message: "image fetch failed".into(),
                };
            }
            Err(error) => last_error = GatewayError::from(error),
        }
    }
    Err(last_error)
}
