//! Execute one image-tool request. Streaming previews and buffered protocols share the same account, download and accounting logic.
use super::state::SharedState;
use crate::{
    core::{
        CanonicalRequest, Message, Protocol, Role,
        image::{ImageData, ImagePrompt},
    },
    error::GatewayError,
    key::Accounting,
    raycast::{
        builder::{build_chat_request, pin_image_tool},
        generation::ImageUpdate,
        image::{ImageConsumer, fetch_upstream_image},
        wire::RaycastRawModel,
    },
    statistics::{CallContext, CallType},
    vision::VisionCapture,
};
use futures_util::{Stream, StreamExt, TryStreamExt};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;

pub(super) enum GenerationMode<'a> {
    Inference(Option<Accounting>),
    Workbench {
        account: Option<&'a str>,
        effort: Option<&'a str>,
    },
}

#[derive(Serialize)]
pub(super) struct ImageSummary {
    pub image_url: String,
    pub account: String,
    pub request_id: String,
    pub text: String,
    pub usage: Option<Value>,
    pub total_cost_usd: Option<f64>,
    pub created: u64,
}

pub(super) enum GenerationEvent {
    Progress(Value),
    Preview {
        image_url: String,
        upstream_url: String,
        account: String,
    },
    Complete(ImageSummary, Option<ImageData>),
}

fn can_retry(error: &GatewayError) -> bool {
    match error {
        GatewayError::Upstream { status, message } => {
            !message.contains(crate::raycast::parser::content_policy_hint())
                && (error.is_account_dead() || matches!(status, 401 | 407 | 408 | 429 | 500..=599))
        }
        GatewayError::TokenInvalid { .. } | GatewayError::RateLimited { .. } => true,
        _ => false,
    }
}

/// A JSON response requires the downloaded bytes and complete usage data.
pub(super) async fn collect_image(
    events: impl Stream<Item = Result<GenerationEvent, GatewayError>>,
) -> Result<(ImageSummary, ImageData), GatewayError> {
    let mut events = std::pin::pin!(events);
    while let Some(event) = events.try_next().await? {
        if let GenerationEvent::Complete(summary, Some(bytes)) = event {
            return Ok((summary, bytes));
        }
    }
    Err(GatewayError::Internal(
        "generation ended without image data".into(),
    ))
}

pub(super) fn generate(
    state: SharedState,
    target: RaycastRawModel,
    input: ImagePrompt,
    endpoint: String,
    mode: GenerationMode<'_>,
) -> Result<
    impl Stream<Item = Result<GenerationEvent, GatewayError>> + Send + 'static + use<>,
    GatewayError,
> {
    let mut request = CanonicalRequest::new(Protocol::Images, &input.model);
    request
        .messages
        .push(Message::text(Role::User, &input.prompt));
    let region = state.regions.machine_identity();
    let mut upstream = build_chat_request(&request, &target.provider, &target.model, &region, true);
    pin_image_tool(&mut upstream.tools, &endpoint);
    let (accounts, call, stream) = match mode {
        GenerationMode::Inference(accounting) => {
            let mut call = CallContext::new(
                &request,
                &target.provider,
                &target.model,
                CallType::Inference,
            );
            call.accounting = accounting;
            call.upstream_region = Some(region);
            (vec![state.accounts.next_available()?], Some(call), false)
        }
        GenerationMode::Workbench { account, effort } => {
            let mut accounts = state.accounts.usable_accounts();
            if let Some(email) = account {
                let index = accounts
                    .iter()
                    .position(|row| row.email == email)
                    .ok_or_else(|| {
                        GatewayError::BadRequest(format!("账号 {email} 不可用或不存在"))
                    })?;
                accounts[..=index].rotate_right(1);
            }
            if accounts.is_empty() {
                return Err(GatewayError::NoAccount(
                    "no available Raycast account".into(),
                ));
            }
            upstream.reasoning_effort = effort.map(str::to_owned);
            (accounts, None, true)
        }
    };
    let body = serde_json::to_string(&upstream)?;
    let request_id = crate::log::context::current_request_id();
    Ok(async_stream::try_stream! {
        let mut last_error = GatewayError::NoAccount("no available Raycast account".into());
        'accounts: for (index, account) in accounts.into_iter().enumerate() {
            if stream {
                yield GenerationEvent::Progress(json!({"stage":"waiting", "attempt":index+1, "account":account.email}));
            }
            let client = match state.dispatcher.client.for_account(&account) {
                Ok(client) => client, Err(error) => { last_error = error; continue; }
            };
            crate::trace_info!("imagegen", "generation attempt account={} endpoint={} model={} route={}", account.email, endpoint, target.model, account.proxy);
            let updates = match client.generate_image(&account.access_token, &body, &state.log, &request_id,
                    call.as_ref().map(|call| (call, account.email.as_str()))).await {
                Ok(updates) => updates,
                Err(error) if stream && !can_retry(&error) => Err(error)?,
                Err(error) => { last_error = error; continue; }
            };
            let mut updates = std::pin::pin!(updates);
            let mut previews = HashMap::new();
            let mut current_preview = None;
            let mut tool_started = false;
            let capture = VisionCapture { store:state.vision.clone(), account_email:account.email.clone(),
                requested_model:input.model.clone(), upstream_model:target.model.clone() };
            let mut arguments = json!({
                "via": if call.is_some() { "images" } else { "dashboard" }, "endpoint":endpoint,
                "prompt":input.prompt,"effort":upstream.reasoning_effort,"account":account.email,
                "account_proxy":account.proxy,"total_cost_usd":null,"usage":null,
            });
            while let Some(update) = updates.next().await {
                match update {
                    // Once the tool starts, a second attempt could bill for another image.
                    Err(error) if stream && (tool_started || current_preview.is_some() || !can_retry(&error)) => Err(error)?,
                    Err(error) => { last_error = error; continue 'accounts; }
                    Ok(ImageUpdate::Ping) => yield GenerationEvent::Progress(json!({"stage":"ping"})),
                    Ok(ImageUpdate::Preparing) => {
                        tool_started = true;
                        yield GenerationEvent::Progress(json!({"stage":"preparing"}));
                    }
                    Ok(ImageUpdate::Generating { size, count }) => {
                        tool_started = true;
                        yield GenerationEvent::Progress(json!({"stage":"generating", "size":size, "count":count}));
                    }
                    Ok(ImageUpdate::Available(url)) if stream => {
                        if current_preview.as_ref() == Some(&url) { continue; }
                        let preview = if let Some(hash) = previews.get(&url) { hash } else {
                            let channels = client.fetch_clients(crate::proxies::Transport::ChatFetch)?;
                            yield GenerationEvent::Progress(json!({"stage":"downloading"}));
                            let image = fetch_upstream_image(&channels, &url, ImageConsumer::Dashboard).await?;
                            let hash = capture.record_generation(&request_id,&url,Some(&arguments.to_string()),&image)
                                .ok_or_else(|| GatewayError::Internal("无法保存生成的图片供工作台预览".into()))?;
                            previews.entry(url.clone()).or_insert(hash)
                        };
                        current_preview = Some(url.clone());
                        yield GenerationEvent::Preview { image_url:format!("/v1/vision/images/{preview}"), upstream_url:url, account:account.email.clone() };
                    }
                    Ok(ImageUpdate::Available(_)) => {}
                    Ok(ImageUpdate::Complete(generation)) => {
                        if stream && current_preview.is_none() {
                            let text = generation.text.trim();
                            let message = if text.is_empty() {
                                "上游已结束，但没有返回图片。".to_owned()
                            } else {
                                format!("模型未生成图片，回复如下\n{}", text.chars().take(1000).collect::<String>())
                            };
                            Err(GatewayError::Upstream { status:502, message })?;
                        }
                        if stream && !generation.finished {
                            Err(GatewayError::Upstream { status:502, message:"上游生图流在完成前中断".into() })?;
                        }
                        let total_cost_usd = generation.usage.as_ref().and_then(|usage| usage["total_cost"].as_f64());
                        arguments["total_cost_usd"] = json!(total_cost_usd);
                        arguments["usage"] = json!(generation.usage);
                        if let Some(raw) = &generation.arguments {
                            arguments["upstream_arguments"] = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.clone()));
                        }
                        let (image_url, image) = if let Some(url) = current_preview.take() {
                            state.vision.finish_generation(&request_id, &arguments.to_string());
                            (format!("/v1/vision/images/{}", previews[&url]), None)
                        } else {
                            let consumer = if call.is_some() { ImageConsumer::OpenAiImages } else { ImageConsumer::Dashboard };
                            let (url, image) = generation.download(&client, consumer).await.inspect_err(|error| {
                                if let Some(attempt) = &generation.attempt { attempt.fail(error); }
                                if call.is_some() { state.health.mark_failed(); }
                            })?;
                            capture.record_generation(&request_id, &url, Some(&arguments.to_string()), &image);
                            (url, Some(image))
                        };
                        if let Some(attempt) = &generation.attempt { attempt.finish("completed", None); }
                        if call.is_some() { state.health.mark_working(); }
                        crate::trace_info!("imagegen", "generation complete account={} endpoint={} cost={:?}", account.email, endpoint, total_cost_usd);
                        yield GenerationEvent::Complete(ImageSummary { image_url, account:account.email, request_id:request_id.clone(),
                            created:generation.created, text:generation.text, usage:generation.usage, total_cost_usd }, image);
                        return;
                    }
                }
            }
        }
        if call.is_some() && !matches!(last_error, GatewayError::UsageTrackingUnavailable) { state.health.mark_failed(); }
        Err(last_error)?;
    })
}
