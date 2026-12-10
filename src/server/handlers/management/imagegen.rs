//! `/v1/imagegen` — 生图管理:控制台直接发起生图,指定图像工具端点与代理。
//!
//! **独立通道**:本模块不经过 dispatcher / pipeline —— 那是给客户端推理
//! 请求的完整链路(选号轮换、统计、重试),生图工作台不需要。这里自组
//! 请求体(builder 的纯函数)、自签名(signature v2)、按代理筛选账号、
//! 直发上游、自解析 SSE。改动保持单文件,回退/演进都不触碰推理路径。
//!
//! 工具端点:builder 恒注入全部图像 remote tools(客户端对齐);本模块
//! 按所选端点裁剪到 1 个 —— 上游按声明集选择工具(抓包 2026-12-10 验证:
//! 只声明 `gpt_image` 时上游必用 gpt_image)。
//!
//! 金额:usage 帧原始 JSON 里带上游的 `total_cost`(美元),直接取用,
//! 不估算。结果图片复用 vision 存储(kind=generation)。
use axum::Json;
use axum::extract::State;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

use crate::config::RAYCAST_API_URL;
use crate::core::message::{Message, Role};
use crate::core::request::CanonicalRequest;
use crate::core::protocol::Protocol;
use crate::error::GatewayError;
use crate::raycast::builder::{IMAGE_ENDPOINTS, build_chat_request, pin_image_tool};
use crate::raycast::parser::parse_events;
use crate::raycast::sse::SseDecoder;
use crate::server::pipeline;
use crate::server::state::SharedState;
use crate::signature::calculate_signature_v2;
use crate::util::{new_device_id, unix_secs};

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
    /// 代理 ID:账号与图片下载都走该代理;不传 = 直连。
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
        state.proxies.get(proxy)?;
    }

    // 组请求体:单消息合成请求,builder 纯函数 + 端点裁剪。region 用本机
    // 身份占位,发送前按账号出口幂等改写(与 dispatcher 同逻辑,但这里
    // 单账号直发,不探测,直接用代理解析结果或本机身份)。
    let mut request = CanonicalRequest::new(Protocol::ChatCompletions, &model.id);
    request.messages = vec![Message::text(Role::User, &prompt)];
    request.stream = false;
    let region = state.machine_identity();
    let mut raycast_request =
        build_chat_request(&request, &model.provider, &model.model, &region, true);
    pin_image_tool(&mut raycast_request.tools, &params.endpoint);
    let body = serde_json::to_string(&raycast_request)?;

    // 选号:绑定所选代理的可用账号快照(直连模式取全部可用),逐个尝试。
    let accounts = state.accounts.usable_accounts(params.proxy.as_deref());
    if accounts.is_empty() {
        return Err(GatewayError::NoAccount(match &params.proxy {
            Some(proxy) => format!("代理 {proxy} 下没有可用账号").into(),
            None => "no available Raycast account".into(),
        }));
    }

    // 图片下载通道:代理模式的 chat 客户端(与账号通道一致);直连模式直连。
    let (chat_client, fetch_client) = match &params.proxy {
        Some(proxy) => {
            let (_, chat) = state
                .proxies
                .clients(proxy, state.settings.upstream_timeout())?;
            (chat.clone(), chat.clone())
        }
        None => {
            let direct = crate::proxies::direct_client(state.settings.upstream_timeout());
            (direct.clone(), direct)
        }
    };

    // 逐账号尝试:签名直发,任何账号级失败(401/403/流内错误)换下一个。
    let mut last_error: Option<GatewayError> = None;
    for account in &accounts {
        let device_id = new_device_id();
        let timestamp = unix_secs().to_string();
        let signature = calculate_signature_v2(
            &timestamp,
            &device_id,
            &body,
            &state.settings.raycast_signature_secret,
        );
        let response = match chat_client
            .post(RAYCAST_API_URL)
            .header("Authorization", format!("Bearer {}", account.access_token))
            .header("User-Agent", crate::config::USER_AGENT_POST)
            .header("X-Raycast-DeviceId", &device_id)
            .header("X-Raycast-Timestamp", &timestamp)
            .header("X-Raycast-Signature-v2", &signature)
            .header("X-Raycast-Experimental", "autoModels")
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(body.clone())
            .timeout(state.settings.upstream_timeout())
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                crate::trace_warn!(
                    "imagegen",
                    "{} -> chat request failed: {}",
                    account.email,
                    error
                );
                last_error = Some(GatewayError::from(error));
                continue;
            }
        };
        let status = response.status();
        let Ok(sse_text) = response.text().await else {
            last_error = Some(GatewayError::Upstream {
                status: 502,
                message: "读取上游响应失败".into(),
            });
            continue;
        };
        if !status.is_success() {
            crate::trace_warn!(
                "imagegen",
                "{} -> chat http {}: {}",
                account.email,
                status,
                &sse_text[..sse_text.len().min(300)]
            );
            last_error = Some(GatewayError::Upstream {
                status: status.as_u16(),
                message: sse_text.chars().take(300).collect(),
            });
            continue;
        }
        // SSE 解析:与 stream 层同一解码器 + 纯 parser。生图流以
        // `{"complete":true}` 收尾;图片 URL 单独一帧;金额从原始 SSE 文本
        // 里的 usage 对象直接取(含上游 cost 字段)。
        let mut decoder = SseDecoder::new();
        let mut notifications = Vec::new();
        let mut text = String::new();
        let mut image_url: Option<String> = None;
        let mut failed: Option<GatewayError> = None;
        for payload in decoder.push_bytes(sse_text.as_bytes()) {
            for event in parse_events(&payload, &mut notifications) {
                match event {
                    crate::core::event::CanonicalEvent::TextDelta(delta) => text.push_str(&delta),
                    crate::core::event::CanonicalEvent::ImageGenerated { url } => {
                        image_url = Some(url);
                    }
                    crate::core::event::CanonicalEvent::Error { status, message } => {
                        failed = Some(GatewayError::Upstream { status, message });
                    }
                    _ => {}
                }
            }
        }
        if let Some(error) = failed {
            last_error = Some(error);
            continue;
        }
        let Some(url) = image_url else {
            last_error = Some(GatewayError::Upstream {
                status: 502,
                message: "上游未返回图片(工具未执行或被拒)".into(),
            });
            continue;
        };

        // 图片下载:走与账号一致的通道。
        let (media_type, bytes) = download_image(&fetch_client, &url).await?;

        // 精确金额:usage 帧原始 JSON 带上游 total_cost(美元)。直接从
        // 原始 SSE 文本里找 usage 对象(与 statistics observe_payload 同源,
        // 不依赖 decoder 状态)。
        let raw_usage: Option<serde_json::Value> = sse_text
            .split("\n\n")
            .filter_map(|frame| frame.strip_prefix("data: ").map(str::trim))
            .find_map(|payload| {
                serde_json::from_str::<serde_json::Value>(payload)
                    .ok()
                    .and_then(|value| value.get("usage").filter(|u| u.is_object()).cloned())
            });
        let total_cost = raw_usage
            .as_ref()
            .and_then(|usage| usage["total_cost"].as_f64());

        // vision 记录(kind=generation),与客户端生图同一张表。
        let request_id = crate::log::context::current_request_id();
        state.vision.record(
            crate::vision::NewVisionLog {
                request_id: &request_id,
                account_email: &account.email,
                requested_model: Some(&model.id),
                upstream_model: Some(&model.model),
                kind: "generation",
                arguments: Some(&serde_json::to_string(&serde_json::json!({
                    "endpoint": params.endpoint,
                    "prompt": prompt,
                    "via": "dashboard",
                    "proxy": params.proxy,
                    "total_cost_usd": total_cost,
                    "usage": raw_usage,
                }))?),
                media_type: &media_type,
                data: &bytes,
                cache_hit: false,
            },
        );

        use base64::Engine;
        return Ok(Json(serde_json::json!({
            "image_data_url": format!("data:{media_type};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&bytes)),
            "image_url": url,
            "endpoint": params.endpoint,
            "model": model.id,
            "account": account.email,
            "request_id": request_id,
            "text": text,
            "total_cost_usd": total_cost,
            "usage": raw_usage,
        })));
    }
    Err(last_error.unwrap_or_else(|| {
        GatewayError::NoAccount("no available Raycast account for image generation".into())
    }))
}

/// 下载生图结果:与 stream 层 `fetch_image_data_url` 同构的通道内下载。
async fn download_image(
    client: &reqwest::Client,
    url: &str,
) -> Result<(String, Vec<u8>), GatewayError> {
    const IMAGE_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
    let response = client
        .get(url)
        .timeout(IMAGE_FETCH_TIMEOUT)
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
