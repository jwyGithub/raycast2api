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
use crate::core::protocol::Protocol;
use crate::core::request::CanonicalRequest;
use crate::error::GatewayError;
use crate::raycast::builder::{IMAGE_ENDPOINTS, build_chat_request, pin_image_tool};
use crate::raycast::parser::parse_events;
use crate::raycast::sse::SseDecoder;
use crate::server::pipeline;
use crate::server::state::SharedState;
use crate::signature::calculate_signature_v2;
use crate::util::{new_device_id, unix_secs};

/// 模型目录里的推理强度声明:`abilities.reasoning_effort`(default + options)。
/// 上游原样给出;不支持推理的模型两值皆 None。
fn reasoning_effort_declaration(
    extra: &serde_json::Map<String, serde_json::Value>,
) -> (Option<String>, Vec<String>) {
    let declaration = extra
        .get("abilities")
        .and_then(|a| a.get("reasoning_effort"));
    let options = declaration
        .and_then(|e| e.get("options"))
        .and_then(|o| o.as_array())
        .map(|options| {
            options
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let default = declaration
        .and_then(|e| e.get("default"))
        .and_then(|d| d.as_str())
        .filter(|d| options.iter().any(|option| option == d))
        .map(str::to_owned);
    (default, options)
}

/// `POST /v1/images/endpoints` — 可选端点 + 有生图能力的模型 + 可用账号。
pub async fn endpoints(
    State(state): State<SharedState>,
) -> Result<Json<ImageEndpoints>, GatewayError> {
    let models = state
        .models()
        .await?
        .into_iter()
        .filter(pipeline::model_supports_image_generation_public)
        .map(|model| {
            let (default, efforts) = reasoning_effort_declaration(&model.extra);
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
    /// 目录声明的默认强度(缺省回落 options[0];不支持推理时为空串)。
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

/// `POST /v1/images/generations` 请求体。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunParams {
    /// 图像工具端点:上游只见这一个图像工具,必用它生图。
    pub endpoint: String,
    /// 生图提示词。
    pub prompt: String,
    /// 目标模型 ID(必须带生图能力)。缺省用列表里第一个。
    pub model: Option<String>,
    /// 发起账号 email。缺省用可用账号列表的第一个;账号配置了代理则
    /// chat 与图片下载都走该代理,没配置则直连 —— 与 chat 路由一致。
    pub account: Option<String>,
    /// 推理强度。必须在该模型 abilities.reasoning_effort.options 里;
    /// None = 不发送(上游按模型默认)。
    pub effort: Option<String>,
}

/// `POST /v1/images/generations` — 发起一次生图,返回图片 data URL 与花费。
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
    // 推理强度:必须在该模型目录声明的 options 里(与抓包一致,如
    // reasoning_effort: "high");不在则拒绝,避免对上游发未声明值。
    if let Some(effort) = &params.effort {
        let (_, options) = reasoning_effort_declaration(&model.extra);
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

    // 组请求体:单消息合成请求,builder 纯函数 + 端点裁剪。region 用本机
    // 身份占位;真实出口按账号代理在 build 时通过 apply_region 对齐 ——
    // 但 apply_region 需要 Region,代理账号的出口在选号后由 geo 解析,与
    // dispatcher 相同;这里简化用本机身份,locale 与真客户端一样来自机器。
    let mut request = CanonicalRequest::new(Protocol::ChatCompletions, &model.id);
    request.messages = vec![Message::text(Role::User, &prompt)];
    request.stream = false;
    let region = state.machine_identity();
    let mut raycast_request =
        build_chat_request(&request, &model.provider, &model.model, &region, true);
    // 推理强度注入:canonical 侧未设置(builder 输出 null),工作台显式
    // 指定时写进请求体 —— 与真客户端的 reasoning_effort 字段同位同形。
    if let Some(effort) = &params.effort {
        raycast_request.reasoning_effort = Some(effort.clone());
    }
    pin_image_tool(&mut raycast_request.tools, &params.endpoint);
    let body = serde_json::to_string(&raycast_request)?;

    // 选号:可用账号快照里挑用户指定的(或第一个);账号的 proxy 字段决定
    // 通道 —— 配了代理走代理,没配直连,与 chat 完全一致(for_account)。
    let mut accounts = state.accounts.usable_accounts();
    if let Some(email) = &params.account {
        if let Some(index) = accounts.iter().position(|a| &a.email == email) {
            let chosen = accounts.remove(index);
            accounts.insert(0, chosen);
        } else {
            return Err(GatewayError::BadRequest(format!(
                "账号 {email} 不可用或不存在"
            )));
        }
    }
    if accounts.is_empty() {
        return Err(GatewayError::NoAccount(
            "no available Raycast account".into(),
        ));
    }

    // 逐账号尝试:for_account 路由(chat + 图片下载同通道),签名直发,
    // 账号级失败(401/403/流内错误)换下一个。
    let request_id = crate::log::context::current_request_id();
    let log = &state.log;
    let mut last_error: Option<GatewayError> = None;
    for account in &accounts {
        let client = match state.dispatcher.client.for_account(account) {
            Ok(client) => client,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        let chat_client = &client.chat_http;
        let fetch_clients = match client.fetch_clients(crate::proxies::Transport::ChatFetch) {
            Ok(clients) => clients,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };
        let device_id = new_device_id();
        let timestamp = unix_secs().to_string();
        crate::trace_info!(
            "imagegen",
            "generation attempt account={} endpoint={} model={} route={}",
            account.email,
            params.endpoint,
            model.model,
            account.proxy
        );
        let signature = calculate_signature_v2(
            &timestamp,
            &device_id,
            &body,
            &state.settings.raycast_signature_secret,
        );
        let attempt_started = std::time::Instant::now();
        // 上游请求日志:头 + 体都记(Authorization 随账号变化,所以写在
        // 循环内签名之后),日志面板"上游请求"标签可见 —— 与 chat 路径
        // record_upstream_request 同一存储、同一"每轮尝试覆盖请求侧"语义。
        // 头值全部来自内部常量/签名输出,expect 只可能是逻辑 bug。
        let header = |name: &'static str, value: &str| {
            reqwest::header::HeaderValue::from_str(value)
                .unwrap_or_else(|error| panic!("invalid upstream log header {name}: {error}"))
        };
        let mut upstream_headers = reqwest::header::HeaderMap::new();
        upstream_headers.insert(
            "Authorization",
            header("Authorization", &format!("Bearer {}", account.access_token)),
        );
        upstream_headers.insert(
            "User-Agent",
            reqwest::header::HeaderValue::from_static(crate::config::USER_AGENT_POST),
        );
        upstream_headers.insert(
            "X-Raycast-DeviceId",
            header("X-Raycast-DeviceId", &device_id),
        );
        upstream_headers.insert(
            "X-Raycast-Timestamp",
            header("X-Raycast-Timestamp", &timestamp),
        );
        upstream_headers.insert(
            "X-Raycast-Signature-v2",
            header("X-Raycast-Signature-v2", &signature),
        );
        upstream_headers.insert(
            "X-Raycast-Experimental",
            reqwest::header::HeaderValue::from_static("autoModels"),
        );
        upstream_headers.insert(
            "Content-Type",
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        upstream_headers.insert(
            "Accept",
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        // 真客户端 undici fetch 自动附加的三个头:chat 路径在 base_headers
        // 里显式复刻(imagegen 走同一 chat_http 客户端,reqwest 不会自动补),
        // 生图也必须带上 —— 不然与正常对话的指纹不一致。
        upstream_headers.insert(
            "Accept-Encoding",
            reqwest::header::HeaderValue::from_static(
                crate::proxies::Transport::ChatFetch.accept_encoding(),
            ),
        );
        upstream_headers.insert(
            "Accept-Language",
            reqwest::header::HeaderValue::from_static("*"),
        );
        upstream_headers.insert(
            "Sec-Fetch-Mode",
            reqwest::header::HeaderValue::from_static("cors"),
        );
        log.update_upstream_with_headers(
            &request_id,
            &serde_json::to_value(&raycast_request).unwrap_or_default(),
            &upstream_headers,
        );
        // 超时口径与 chat 路径对齐:上游超时只覆盖"发出请求 → 响应头到
        // 达"(连接建立 + 上游排队);生图流的正文生命周期远超该值(图片
        // 生成 10~60s+),reqwest 的 .timeout() 是总超时,套在这里会把正常
        // 生图流掐死在 20s —— 用 tokio::time::timeout 包 send,正文读取
        // 用独立的生图预算。
        let response = match tokio::time::timeout(
            state.settings.upstream_timeout(),
            chat_client
                .post(RAYCAST_API_URL)
                .headers(upstream_headers.clone())
                .body(body.clone())
                .send(),
        )
        .await
        {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                crate::trace_warn!(
                    "imagegen",
                    "{} -> chat request failed: {}",
                    account.email,
                    error
                );
                last_error = Some(GatewayError::from(error));
                continue;
            }
            // 响应头阶段超时(连接/排队),与 chat 路径的上游超时语义一致。
            Err(_) => {
                crate::trace_warn!(
                    "imagegen",
                    "{} -> timed out waiting for upstream response headers after {}ms",
                    account.email,
                    attempt_started.elapsed().as_millis()
                );
                last_error = Some(GatewayError::Upstream {
                    status: 504,
                    message: "等待上游响应头超时".into(),
                });
                continue;
            }
        };
        let status = response.status();
        // 上游响应头:与 chat 路径同一存储(日志面板"响应头")。
        log.record_response_headers(&request_id, response.headers());
        // 正文读取用独立的生图预算:生成 10~120s+(抓包见过 120s 的
        // yield_time_ms),不能用 20s 的总超时。客户端层的 read_timeout(20s,
        // 帧间空闲超时)仍在生效 —— 上游生成期间会持续吐进度帧(客户端
        // 生图实测未出现 >20s 的静默间隔),一旦违反该不变量会以 502 读错
        // 收场;read_timeout 只能 client 级调整,为保持自包含不再另建客户端。
        const GENERATION_BODY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(150);
        let generation_body_timeout =
            GENERATION_BODY_TIMEOUT.max(state.settings.upstream_timeout());
        let sse_text = match tokio::time::timeout(generation_body_timeout, response.text()).await {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => {
                crate::trace_warn!(
                    "imagegen",
                    "{} -> failed reading upstream body: {}",
                    account.email,
                    error
                );
                last_error = Some(GatewayError::Upstream {
                    status: 502,
                    message: format!("读取上游响应失败: {error}"),
                });
                continue;
            }
            Err(_) => {
                crate::trace_warn!(
                    "imagegen",
                    "{} -> timed out reading upstream body ({}s)",
                    account.email,
                    generation_body_timeout.as_secs()
                );
                last_error = Some(GatewayError::Upstream {
                    status: 504,
                    message: format!(
                        "读取上游响应超时(生图超过 {}s)",
                        generation_body_timeout.as_secs()
                    ),
                });
                continue;
            }
        };
        // 上游响应正文:整段 SSE payload(每行一个 data: 帧),供日志面板
        // "响应正文"逐帧查看。
        log.update_response(&request_id, &sse_text);
        if !status.is_success() {
            crate::trace_warn!(
                "imagegen",
                "{} -> chat http {}: {}",
                account.email,
                status,
                sse_text.chars().take(300).collect::<String>()
            );
            last_error = Some(GatewayError::Upstream {
                status: status.as_u16(),
                message: sse_text.chars().take(300).collect(),
            });
            continue;
        }
        // SSE 解析:与 stream 层同一解码器 + 纯 parser。生图流以
        // `{"complete":true}` 收尾;图片 URL 单独一帧;金额从原始 SSE 文本
        // 里的 usage 对象直接取(含上游 cost 字段)。帧内容逐条打终端,
        // 与 stream 层的 ponytail 调试形态一致。
        let mut decoder = SseDecoder::new();
        let mut notifications = Vec::new();
        let mut text = String::new();
        let mut image_url: Option<String> = None;
        let mut upstream_arguments: Option<String> = None;
        let mut failed: Option<GatewayError> = None;
        for payload in decoder.push_bytes(sse_text.as_bytes()) {
            crate::trace_debug!("imagegen", "upstream SSE payload: {}", payload);
            // 上游实际执行的图像工具参数(resolution/image_description 等):
            // 与客户端生图同源提取,工作台的 prompt 只是入口,上游可能改写。
            if let Some(arguments) = crate::raycast::parser::extract_image_tool_arguments(&payload)
            {
                upstream_arguments = Some(arguments);
            }
            for event in parse_events(&payload, &mut notifications) {
                match event {
                    crate::core::event::CanonicalEvent::TextDelta(delta) => text.push_str(&delta),
                    crate::core::event::CanonicalEvent::ImageGenerated { url } => {
                        crate::trace_info!("imagegen", "image generated: {}", url);
                        image_url = Some(url);
                    }
                    crate::core::event::CanonicalEvent::Error { status, message } => {
                        crate::trace_error!(
                            "imagegen",
                            "upstream error status={} message={}",
                            status,
                            message
                        );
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

        // 图片下载:与账号一致的通道(fetch_clients 多通道轮询,与 stream
        // 层同构;代理账号只走其代理,勾选回退才可直连)。
        let started = std::time::Instant::now();
        let (media_type, bytes) = download_image(&fetch_clients, &url).await?;
        crate::trace_info!(
            "imagegen",
            "image downloaded type={} bytes={} elapsed={}ms",
            media_type,
            bytes.len(),
            started.elapsed().as_millis()
        );

        // 精确金额:usage 帧原始 JSON 带上游 total_cost(美元)。直接从
        // 原始 SSE 文本里找 usage 对象(与 statistics observe_payload 同源,
        // 不依赖 decoder 状态)。注意生图流的帧带 "id:" 前缀行(id: N),
        // 必须逐行剥 "data: ",不能按帧整体 strip_prefix —— chat 流无 id
        // 行所以旧写法碰巧能用,生图流会静默漏掉 usage。
        let raw_usage: Option<serde_json::Value> = sse_text
            .lines()
            .filter_map(|line| line.strip_prefix("data: ").map(str::trim))
            .find_map(|payload| {
                serde_json::from_str::<serde_json::Value>(payload)
                    .ok()
                    .and_then(|value| value.get("usage").filter(|u| u.is_object()).cloned())
            });
        if raw_usage.is_none() && status.is_success() {
            crate::trace_warn!(
                "imagegen",
                "generation succeeded but no usage frame found in upstream response"
            );
        }
        let total_cost = raw_usage
            .as_ref()
            .and_then(|usage| usage["total_cost"].as_f64());
        crate::trace_info!(
            "imagegen",
            "generation complete account={} endpoint={} cost={:?}",
            account.email,
            params.endpoint,
            total_cost
        );

        // vision 记录(kind=generation),与客户端生图同一张表。arguments
        // 分两层:工作台元数据(endpoint/prompt/effort/...)恒有;上游实际
        // 执行的图像工具参数(resolution/image_description 等,与客户端
        // 生图同一提取路径)放在 upsteam_arguments 下,便于对比入口 prompt
        // 与上游改写后的最终参数。
        let request_id = crate::log::context::current_request_id();
        let mut arguments = serde_json::json!({
            "endpoint": params.endpoint,
            "prompt": prompt,
            "effort": params.effort,
            "via": "dashboard",
            "account": account.email,
            "account_proxy": account.proxy,
            "total_cost_usd": total_cost,
            "usage": raw_usage,
        });
        if let Some(upstream) = &upstream_arguments {
            if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(upstream) {
                arguments["upstream_arguments"] = parsed;
            } else {
                arguments["upstream_arguments"] = serde_json::Value::String(upstream.clone());
            }
        }
        state.vision.record(crate::vision::NewVisionLog {
            request_id: &request_id,
            account_email: &account.email,
            requested_model: Some(&model.id),
            upstream_model: Some(&model.model),
            kind: "generation",
            arguments: Some(&serde_json::to_string(&arguments)?),
            media_type: &media_type,
            data: &bytes,
            cache_hit: false,
            upstream_url: Some(&url),
        });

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

/// 下载生图结果:与 stream 层 `fetch_image_data_url` 同构的多通道轮询。
async fn download_image(
    clients: &[reqwest::Client],
    url: &str,
) -> Result<(String, Vec<u8>), GatewayError> {
    const IMAGE_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
    let mut last_error = GatewayError::Internal("no fetch channel configured".into());
    for client in clients {
        let response = match client.get(url).timeout(IMAGE_FETCH_TIMEOUT).send().await {
            Ok(response) => response,
            Err(error) => {
                last_error = GatewayError::from(error);
                continue;
            }
        };
        let Ok(response) = response.error_for_status() else {
            last_error = GatewayError::Upstream {
                status: 502,
                message: "image fetch failed".into(),
            };
            continue;
        };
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
    Err(last_error)
}
