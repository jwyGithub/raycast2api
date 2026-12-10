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

/// `POST /v1/imagegen/endpoints` — 可选端点 + 有生图能力的模型列表。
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
    Ok(Json(ImageEndpoints {
        endpoints: IMAGE_ENDPOINTS,
        models,
    }))
}

#[derive(Debug, Serialize)]
pub struct ImageEndpoints {
    pub endpoints: &'static [&'static str],
    pub models: Vec<String>,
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

    // 合成单消息请求:与推理同管道(stream=false 聚合),工具在 events()
    // 里按端点裁剪。
    let mut request = CanonicalRequest::new(Protocol::ChatCompletions, &model.id);
    request.messages = vec![Message::text(Role::User, &prompt)];
    request.stream = false;

    // 与推理请求同源:dashboard 请求也过 request_logging 中间件,task-local
    // REQUEST_ID 已就位;vision 记录与请求日志共用这个 id。
    let events = pipeline::events(
        &state,
        &request,
        &model,
        "inference",
        None,
        None,
        Some(&params.endpoint),
    )
    .await?;

    // 消费事件:收 text(过渡语)、图片 URL、Finish(usage)。
    use futures_util::StreamExt;
    let mut events = std::pin::pin!(events);
    let mut text = String::new();
    let mut image_url: Option<String> = None;
    let mut usage_json: Option<serde_json::Value> = None;
    while let Some(event) = events.as_mut().next().await {
        match event {
            crate::core::event::CanonicalEvent::TextDelta(delta) => text.push_str(&delta),
            crate::core::event::CanonicalEvent::ImageGenerated { url } => {
                image_url = Some(url);
            }
            crate::core::event::CanonicalEvent::Finish { usage, .. } => {
                usage_json = Some(serde_json::json!({
                    "input_tokens": usage.input_tokens,
                    "output_tokens": usage.output_tokens,
                    "cached_tokens": usage.cached_tokens,
                }));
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

    // 图片落盘 + vision 记录(kind=generation)。文件字节复用直连客户端
    // 下载 —— stream 层同样的兜底逻辑,失败退回裸 URL。
    let fetch = crate::proxies::direct_client(std::time::Duration::from_secs(60));
    let (media_type, bytes) = download_image(&fetch, &url).await?;
    let cost = estimate_cost(&usage_json);
    state.vision.record(
        crate::vision::NewVisionLog {
            request_id: &crate::log::context::current_request_id(),
            account_email: "dashboard",
            requested_model: Some(&model.id),
            upstream_model: Some(&model.model),
            kind: "generation",
            arguments: Some(&serde_json::to_string(&serde_json::json!({
                "endpoint": params.endpoint,
                "prompt": prompt,
                "via": "dashboard",
                "cost_estimate_usd": cost,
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
        "request_id": crate::log::context::current_request_id(),
        "text": text,
        "cost_estimate_usd": cost,
        "usage": usage_json,
    })))
}

/// 下载生图结果(直连;stream 层对同源 URL 用同样的兜底)。
async fn download_image(
    client: &reqwest::Client,
    url: &str,
) -> Result<(String, Vec<u8>), GatewayError> {
    let response = client
        .get(url)
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .map_err(GatewayError::from)?
        .error_for_status()?;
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
    let bytes = response
        .bytes()
        .await
        .map_err(GatewayError::from)?
        .to_vec();
    Ok((media_type, bytes))
}

/// 本地花费估算:usage 帧的 cost 字段被 wire 层丢弃,这里按上游价格表
/// (token 用量)粗估美元值,仅作展示参考 —— 精确值以 credits 扣减为准。
fn estimate_cost(usage: &Option<serde_json::Value>) -> f64 {
    const INPUT_PER_MTOK: f64 = 2.0;
    const OUTPUT_PER_MTOK: f64 = 10.0;
    let Some(usage) = usage else { return 0.0 };
    let input = usage["input_tokens"].as_f64().unwrap_or(0.0);
    let output = usage["output_tokens"].as_f64().unwrap_or(0.0);
    input / 1_000_000.0 * INPUT_PER_MTOK + output / 1_000_000.0 * OUTPUT_PER_MTOK
}
