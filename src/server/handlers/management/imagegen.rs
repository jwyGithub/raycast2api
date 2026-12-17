//! Image-generation workbench routes and management responses.
use axum::Json;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::response::{
    IntoResponse, Response, Sse,
    sse::{Event, KeepAlive},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::convert::Infallible;

use crate::core::image::ImagePrompt;
use crate::error::GatewayError;
use crate::raycast::builder::IMAGE_ENDPOINTS;
use crate::raycast::capabilities::{
    model_supports_image_generation, model_vision_formats, reasoning_effort_declaration,
};
use crate::server::image_generation::{GenerationEvent, GenerationMode, generate};
use crate::server::state::SharedState;

/// 单次工作台请求最多允许携带的参考图张数(与前端 `MAX_REFERENCE_COUNT` 对齐,
/// 也低于 `IMAGE_REPLAY_LIMIT = 20`,避免静默触发回放降级)。
pub(crate) const MAX_REFERENCE_IMAGES: usize = 10;

/// `POST /v1/images/endpoints` — 可选端点 + 有生图能力的模型 + 可用账号。
pub async fn endpoints(
    State(state): State<SharedState>,
) -> Result<Json<ImageEndpoints>, GatewayError> {
    let models = state
        .models()
        .await?
        .into_iter()
        .filter(model_supports_image_generation)
        .map(|model| {
            let (default, efforts) = reasoning_effort_declaration(&model);
            ImageModel {
                id: model.id,
                default: default.unwrap_or_else(|| efforts.first().cloned().unwrap_or_default()),
                efforts,
            }
        })
        .collect();
    let accounts = state
        .accounts
        .usable_accounts()
        .into_iter()
        .map(|row| AccountOption {
            email: row.email,
            proxy: row.proxy,
        })
        .collect();
    Ok(Json(ImageEndpoints {
        endpoints: IMAGE_ENDPOINTS,
        models,
        accounts,
    }))
}

#[derive(Debug, Serialize)]
pub struct ImageModel {
    pub id: String,
    /// 目录声明的默认强度(缺省取第一个选项，不支持推理时为空串)。
    pub default: String,
    /// 该模型的推理强度选项(abilities.reasoning_effort.options);空 = 不支持。
    pub efforts: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct AccountOption {
    pub email: String,
    /// 账号绑定的代理("direct" = 直连);通道选择由它决定,与 chat 一致。
    pub proxy: String,
}

#[derive(Debug, Serialize)]
pub struct ImageEndpoints {
    pub endpoints: &'static [&'static str],
    pub models: Vec<ImageModel>,
    /// 可用账号;选谁就按谁的代理通道走,与 chat 一致。
    pub accounts: Vec<AccountOption>,
}

/// `POST /v1/images/workbench/generations` 请求体。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunParams {
    /// 图像工具端点:上游只见这一个图像工具,必用它生图。
    pub endpoint: String,
    /// 生图提示词。
    pub prompt: String,
    /// 参考图(图生图):`data:<mime>;base64,<payload>` 形式的内联图片,
    /// 可多张,按顺序挂到用户消息的 attachments;空/缺省 = 纯文生图。
    /// 与 chat 协议同一解码路径。
    #[serde(default)]
    pub images: Vec<String>,
    /// 目标模型 ID(必须带生图能力)。缺省用列表里第一个。
    pub model: Option<String>,
    /// 发起账号 email。缺省用可用账号列表的第一个;账号配置了代理则
    /// chat 与图片下载都走该代理,没配置则直连 —— 与 chat 路由一致。
    pub account: Option<String>,
    /// 推理强度。必须在该模型 abilities.reasoning_effort.options 里;
    /// None = 不发送(上游按模型默认)。
    pub effort: Option<String>,
}

/// `POST /v1/images/workbench/generations` — 以 SSE 流式交付图片地址和费用。
pub async fn run(
    State(state): State<SharedState>,
    Json(params): Json<RunParams>,
) -> Result<Response, GatewayError> {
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
                .find(|model| model_supports_image_generation(model))
                .map(|model| model.id.clone())
                .ok_or_else(|| GatewayError::BadRequest("没有带生图能力的模型".into()))?
        }
    };
    // 校验模型存在且带生图能力(别名照常生效)。
    let model = state.resolve_model(&model_id).await?;
    if !model_supports_image_generation(&model) {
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
    // 推理强度:必须在该模型目录声明的 options 里(与抓包一致,如
    // reasoning_effort: "high");不在则拒绝,避免对上游发未声明值。
    if let Some(effort) = &params.effort {
        let (_, options) = reasoning_effort_declaration(&model);
        if !options.iter().any(|option| option == effort) {
            let options_text = if options.is_empty() {
                "(不支持推理)".to_owned()
            } else {
                options.join("/")
            };
            return Err(GatewayError::BadRequest(format!(
                "模型 {model_id} 不支持推理强度 '{effort}':可选 {options_text}"
            )));
        }
    }

    // 参考图解码与前置校验:
    // 1. 张数上限(对齐前端 MAX_REFERENCE_COUNT,避免静默触发回放降级);
    // 2. 与 chat 协议共用 resolve_data_url(刻意只收 data URL);
    // 3. 校验所选模型确实具备 vision 能力并接受该媒体类型。
    if params.images.len() > MAX_REFERENCE_IMAGES {
        return Err(GatewayError::BadRequest(format!(
            "参考图最多 {MAX_REFERENCE_IMAGES} 张"
        )));
    }
    let accepted_formats = if params.images.is_empty() {
        Vec::new()
    } else {
        let formats = model_vision_formats(&model);
        if formats.is_empty() {
            return Err(GatewayError::BadRequest(format!(
                "模型 {model_id} 不支持参考图（无视觉能力）"
            )));
        }
        formats
    };
    let mut reference_images = Vec::with_capacity(params.images.len());
    for url in &params.images {
        match crate::core::attachment::resolve_data_url(url) {
            Some(attachment) => {
                let media_type = match &attachment {
                    crate::core::message::Attachment::Inline { media_type, .. } => media_type,
                    crate::core::message::Attachment::Remote { .. } => {
                        unreachable!("resolve_data_url only produces Inline attachments")
                    }
                };
                if !accepted_formats.contains(&media_type.as_str()) {
                    return Err(GatewayError::BadRequest(format!(
                        "参考图格式 {media_type} 不受支持:可选 {}",
                        accepted_formats.join("/")
                    )));
                }
                reference_images.push(attachment);
            }
            None => {
                return Err(GatewayError::BadRequest(
                    "参考图必须是 data:image/*;base64,... 形式".into(),
                ));
            }
        }
    }
    let input = ImagePrompt {
        model: model.id.clone(),
        prompt,
        reference_images,
    };
    let model_id = model.id.clone();
    let events = generate(
        state,
        model,
        input,
        params.endpoint.clone(),
        GenerationMode::Workbench {
            account: params.account.as_deref(),
            effort: params.effort.as_deref(),
        },
    )?;
    let request_id = crate::log::context::current_request_id();
    let frames = async_stream::stream! {
        yield Ok::<_, Infallible>(Event::default().event("started").data(json!({
            "request_id":request_id,"endpoint":params.endpoint,"model":model_id
        }).to_string()));
        let mut events = std::pin::pin!(events);
        while let Some(event) = events.next().await {
            match event {
                Ok(GenerationEvent::Progress(progress)) => {
                    yield Ok(Event::default().event("progress").data(progress.to_string()));
                }
                Ok(GenerationEvent::Preview { image_url, upstream_url, account }) => {
                    yield Ok(Event::default().event("image").data(json!({ "image_url":image_url, "upstream_url":upstream_url, "account":account }).to_string()));
                }
                Ok(GenerationEvent::Complete(summary, _)) => {
                    yield Ok(Event::default().event("completed").json_data(summary).expect("image summary serializes"));
                    break;
                }
                Err(error) => {
                    let (status, message) = error.status_and_message();
                    yield Ok(Event::default().event("error").data(json!({"code":status.as_u16(),"message":message}).to_string()));
                    break;
                }
            }
        }
    };
    let mut response = Sse::new(crate::server::middleware::scoped_body(frames))
        .keep_alive(KeepAlive::default())
        .into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

#[cfg(test)]
#[path = "../../../../tests/unit/server/handlers/management/imagegen.rs"]
mod tests;
