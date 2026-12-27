//! 账号调度:选号、401 续期、流内错误分类与冷却/摘号、换号重试。
//!
//! [`RaycastClient`] 只做带显式 token 的传输,哪个账号发、失败后怎么处置都在
//! 这里决定。本模块依赖 `raycast` 的客户端,而 `raycast` 反过来引用本模块来
//! 查询账号的代理设置,两者的依赖是双向的(见 `account` 模块文档)。

use std::sync::Arc;

use futures_util::stream::Stream;

use crate::account::store::{AccountRow, AccountStore};
/// 限额账号冷却缺省时长(秒):上游未给 `retry_after` 时使用。
pub const DEFAULT_COOLDOWN_SECS: u64 = 600;

/// 冷却时长下限(秒):防止上游异常值导致账号长时间不可用。
pub const MIN_COOLDOWN_SECS: u64 = 60;

/// 冷却时长上限(秒):封顶一天。
pub const MAX_COOLDOWN_SECS: u64 = 24 * 60 * 60;
use crate::core::event::CanonicalEvent;
use crate::error::GatewayError;
use crate::log::context as debug;
use crate::log::store::RequestLogStore;
use crate::raycast::client::RaycastClient;
use crate::raycast::peek::{peek_first_payload, restore_payload};
use crate::raycast::stream::canonical_events_with_retry;
use crate::raycast::wire::{
    RaycastAttachment, RaycastChatRequest, RaycastRawModel, RaycastSseError,
};
use crate::statistics::{Attempt, CallContext, CallType};
use crate::util::{new_device_id, unix_secs};

use super::file_cache::FileIdCache;

/// 邮箱未确认的冷却时长:用户确认邮箱后,下次手动/定时刷新会恢复可用。
const UNCONFIRMED_COOLDOWN_SECS: u64 = 24 * 60 * 60;

/// 200 流内首个错误 payload 对账号池的处置。
#[derive(Debug, PartialEq)]
pub(crate) enum StreamReaction {
    /// 与账号无关(请求内容问题):终止,不换号。
    Abort { note: &'static str },
    /// 冷却该账号 `secs` 秒后换号重试。
    Cooldown {
        secs: u64,
        reason: String,
        note: &'static str,
    },
    /// 摘除该账号并换号重试。
    Remove { reason: String, note: &'static str },
    /// 不是账号类错误:原样交给解析层上报。
    PassThrough,
}

/// 纯函数:把上游流内错误映射为账号动作。
pub(crate) fn classify(err: &RaycastSseError, message: &str) -> StreamReaction {
    if err.is_content_policy_blocked() {
        // 内容策略拦截:换号重试纯属浪费。
        return StreamReaction::Abort {
            note: "upstream content-policy block (request content, not account)",
        };
    }
    if err.is_usage_limit() {
        let secs = err
            .retry_after
            .unwrap_or(DEFAULT_COOLDOWN_SECS)
            .clamp(MIN_COOLDOWN_SECS, MAX_COOLDOWN_SECS);
        return StreamReaction::Cooldown {
            secs,
            reason: format!("限额冷却 {secs}s ({message})"),
            note: "account rate-limited, cooling down and rotating",
        };
    }
    // 风控 / 订阅缺失:token 有效但账号用不了 AI,摘号。
    if err.is_flagged() {
        return StreamReaction::Remove {
            reason: format!("账号被风控 ({message})"),
            note: "account flagged by upstream, removing from pool",
        };
    }
    if err.is_subscription_required() {
        return StreamReaction::Remove {
            reason: format!("订阅缺失/已失效 ({message})"),
            note: "subscription required, removing account and rotating",
        };
    }
    if err.is_unconfirmed() {
        return StreamReaction::Cooldown {
            secs: UNCONFIRMED_COOLDOWN_SECS,
            reason: format!("邮箱未确认 ({message})"),
            note: "email not confirmed, cooling down 24h and rotating",
        };
    }
    StreamReaction::PassThrough
}

/// 池全空的 [`GatewayError::NoAccount`] 充实:查最早已恢复的冷却账号。
/// 有账号在冷却 → [`GatewayError::RateLimited`] (429 + `Retry-After`),
/// harness 读头精确等待并显示 "rate limited until …";全被摘除/池空 →
/// 保持 503 但附 `x-should-retry: false`,harness 立即放弃而不是指数退避
/// 反复打。
fn enrich_no_account(error: GatewayError, accounts: &AccountStore) -> GatewayError {
    let GatewayError::NoAccount(message) = error else {
        return error;
    };
    match accounts.earliest_cooldown_secs() {
        Some(secs) if secs > 0 => {
            let mins = (secs as f64 / 60.0).ceil() as u64;
            GatewayError::RateLimited {
                retry_after_secs: secs,
                message: format!(
                    "all Raycast accounts are rate-limited; earliest recovers in ~{secs}s (~{mins} min)"
                ),
            }
        }
        _ => GatewayError::NoAccount(format!(
            "{message}; no account is in cooldown — every account was removed (flagged/unavailable) or the pool is empty"
        )),
    }
}

/// 生图参考图上传的 vision 日志上下文;`None` = 不落盘。
pub(crate) struct ReferenceVisionLog<'a> {
    pub request_id: &'a str,
    pub requested_model: &'a str,
    pub upstream_model: &'a str,
}

/// 生图参考图上传的调用上下文:绑定传输客户端、目标账号/会话与格式白名单。
/// `account` 传可变借用:若上传触发 401 续期,新 `access_token` 原地写回,
/// 供同一轮后续图片上传与 `generate_image` 复用。
pub(crate) struct ReferenceUpload<'a> {
    pub client: &'a RaycastClient,
    pub account: &'a mut AccountRow,
    pub device_id: &'a str,
    pub thread_id: &'a str,
    /// 目标模型接受的媒体类型(abilities.vision.formats)。
    pub image_formats: &'a [String],
}

/// 单张参考图上传结果:带回上游 fileId 与内联字节/格式,供调用方在账号
/// 真正发出请求后再记 Vision 日志(避免换号重试残留失败账号的日志行)。
pub(crate) struct UploadedReference {
    pub id: String,
    pub media_type: String,
    pub data: Vec<u8>,
    pub cache_hit: bool,
}

/// 账号池 + 上游传输。克隆代价低(内部均为 `Arc`/句柄)。
#[derive(Clone)]
pub struct AccountDispatcher {
    accounts: Arc<AccountStore>,
    /// 传输层;额度刷新、token 换新等需要显式 token 的调用直接用它。
    pub(crate) client: RaycastClient,
    /// 出口地区解析器:选号后按账号出口(direct / 账号代理)解析
    /// locale + timezone,写回请求体。`None` 时保持请求体原样(测试)。
    regions: Option<Arc<crate::geo::EgressResolver>>,
    /// 上传附件的 (账号, 会话, 内容哈希) → fileId 持久缓存:同一会话的同一张
    /// 图只上传一次,后续轮次直接引用缓存 id(真客户端 2.15.1 行为)。`None`
    /// 时退化为每轮重传(测试)。
    file_cache: Option<Arc<FileIdCache>>,
    /// Vision 日志:识图附件在这里落记录(账号已选定,字节已就绪)。
    vision: Option<Arc<crate::vision::VisionStore>>,
}

impl AccountDispatcher {
    pub fn new(accounts: Arc<AccountStore>, client: RaycastClient) -> Self {
        Self {
            accounts,
            client,
            regions: None,
            file_cache: None,
            vision: None,
        }
    }

    /// Attach the persistent uploaded-file cache (called at startup).
    pub fn with_file_cache(mut self, cache: Arc<FileIdCache>) -> Self {
        self.file_cache = Some(cache);
        self
    }

    /// Attach the vision log store (called at startup).
    pub fn with_vision(mut self, vision: Arc<crate::vision::VisionStore>) -> Self {
        self.vision = Some(vision);
        self
    }

    /// Attach the request-log store (called at startup, after construction).
    pub fn with_log(mut self, log: Arc<RequestLogStore>) -> Self {
        self.client.log = Some(log);
        self
    }

    /// Attach the egress region resolver (called at startup).
    pub fn with_regions(mut self, regions: Arc<crate::geo::EgressResolver>) -> Self {
        self.regions = Some(regions);
        self
    }

    /// 用当前账号的 refresh_token 换新并写回 `account.access_token`。
    async fn renew(&self, account: &mut AccountRow) -> Result<(), GatewayError> {
        crate::trace_info!(
            "renewal",
            "{} -> token expired, renewing via refresh_token",
            account.email
        );
        account.access_token =
            crate::account::token_renewal::auto_renew(&self.accounts, &self.client, account)
                .await?;
        Ok(())
    }

    /// 摘号:标记不可用,并清掉该账号的全部上传附件缓存条目(附件 ACL 绑定
    /// 账号,摘号后其 fileId 不再可用,留着只占空间且换新 token 后也不该
    /// 复用)。无缓存时仅标记。
    fn remove_account(&self, email: &str, reason: &str) {
        self.accounts.mark_unavailable(email, reason);
        if let Some(cache) = &self.file_cache {
            cache.purge_account(email);
        }
    }

    /// POST a chat request. Returns the streaming response on success (status
    /// already validated); the caller consumes `bytes_stream()`.
    ///
    /// 账号故障切换:401 续期后重试,续期失败摘号换下一个;200 但流内首
    /// payload 是账号类错误时按 [`classify`] 冷却/摘号再换号重试。池内全部
    /// 不可用时把最后一个真实错误透传给客户端。
    pub(crate) async fn send_chat(
        &self,
        request: &RaycastChatRequest,
        call: &CallContext,
        mut reserved: Option<Arc<Attempt>>,
    ) -> Result<reqwest::Response, GatewayError> {
        let attempts = self.accounts.count_available().max(1);
        let mut last_error: Option<GatewayError> = None;

        // 识图会话粘性选号:请求带图片附件时,优先粘回该会话上次上传图片的
        // 账号 —— fileId 缓存按 (账号, thread, 内容) 隔离,换号必然 miss 重传
        // (fileId 每轮变化,与真客户端"同会话同图恒同 id"可区分)。粘性账号
        // 不可用(摘除/冷却/换号)则照常轮询,丢缓存换可用性,预期行为。
        let sticky_account = (!request.pending_uploads.is_empty())
            .then(|| {
                self.file_cache
                    .as_ref()
                    .and_then(|cache| cache.last_upload_account(&request.thread_id))
            })
            .flatten()
            .and_then(|email| self.accounts.preferred_available(&email));

        for round in 0..attempts {
            let mut account = match (round, &sticky_account) {
                (0, Some(sticky)) => sticky.clone(),
                _ => match self.accounts.next_available() {
                    Ok(account) => account,
                    Err(error) => {
                        // 池空且从未拿到上游错误:用冷却 ETA 充实 503,让客户端
                        // 知道这是限流而非永久故障,以及什么时候能恢复。
                        return Err(
                            last_error.unwrap_or_else(|| enrich_no_account(error, &self.accounts))
                        );
                    }
                },
            };
            // 实验:每次请求动态生成 device_id(64 位小写 hex,与真客户端机器
            // 哈希同形态),替换账号落库值。签名与 X-Raycast-DeviceId 同步使用
            // 同一动态值,保持两者一致。注意:真客户端注册时曾用固定 id 做过
            // pro 试用激活,上游可能把每次换设备视为异常信号 — 本改动仅为测试。
            let device_id = new_device_id();
            crate::trace_info!(
                "dispatcher",
                "using account={} tag={} device={}",
                account.email,
                account.tag.as_deref().unwrap_or("-"),
                &device_id[..8],
            );
            // 图片附件上传:必须在账号选定之后(附件 ACL 绑定账号),且 body
            // 序列化之前(fileId 要进 wire)。上传失败按官方客户端行为降级:
            // 剥附件、文本加占位,请求照发,不让一张图废掉整个推理。
            let client = self.client.for_account(&account)?;
            let mut request = request.clone();
            // geo 出口对齐:选号后按该账号的出口(direct / 账号代理)解析
            // locale + timezone,写回请求体(幂等替换 user-preferences 块)。
            // 真客户端的 locale/timezone 来自运行机器,必须与实际出口 IP 的
            // 地理一致;解析有 TTL 缓存,常态零 IO,失败回落本机身份不阻塞。
            if let Some(regions) = &self.regions {
                let (cache_key, proxy_client) = client.geo_probe_channel()?;
                let region = regions.resolve_for(&cache_key, proxy_client).await;
                crate::trace_info!(
                    "geo",
                    "egress identity locale={} tz={} channel={}",
                    region.locale,
                    region.timezone,
                    cache_key,
                );
                crate::raycast::builder::apply_region(&mut request, &region);
            } else {
                // 忘接解析器的 dispatcher 会静默发出与本机身份绑定的
                // locale/user-preferences——恰是出口对齐要消除的交叉信号。
                crate::log::trace::warn_once(
                    "dispatcher-regions-missing",
                    "dispatcher has no egress region resolver; upstream requests will carry the machine locale (call with_regions at construction)",
                );
            }
            let has_images = !request.pending_uploads.is_empty();
            if has_images {
                self.upload_attachments(&client, &mut request, &account, &device_id, call)
                    .await;
            }
            let body = serde_json::to_string(&request)?;
            let mut attempt_call = call.clone();
            attempt_call.upstream_region = Some(crate::geo::Region {
                locale: request.locale.clone(),
                timezone: request.timezone.clone(),
            });
            let mut result = client
                .chat(
                    &account.email,
                    &account.access_token,
                    &device_id,
                    &body,
                    &attempt_call,
                    reserved.take(),
                )
                .await;
            if matches!(result, Err(GatewayError::TokenInvalid { .. })) {
                result = match self.renew(&mut account).await {
                    Ok(()) => {
                        client
                            .chat(
                                &account.email,
                                &account.access_token,
                                &device_id,
                                &body,
                                &attempt_call,
                                reserved.take(),
                            )
                            .await
                    }
                    Err(error) => Err(error),
                };
            }
            match result {
                Ok(response) => {
                    // 上游部分错误(限额)藏在 200 SSE 流内:偷看首 payload。
                    let (peeked, response) =
                        peek_first_payload(response, self.client.config.get().upstream_timeout())
                            .await;
                    let Some(err) = peeked else {
                        // 行为对齐:首轮对话后异步补发标题请求(真客户端
                        // `ai_chat_title`),后台任务,失败静默。统计/日志记为
                        // call_type="title"(见 send_title_background)。
                        // 挂在 peek 成功后:流内错误轮次不发标题(真客户端
                        // 在 run 失败时同样跳过标题生成)。
                        self.maybe_spawn_title(&client, &request, &account, &device_id, call);
                        let mut response = response;
                        response
                            .extensions_mut()
                            .insert(client.fetch_clients(crate::raycast::Transport::ChatFetch)?);
                        // Vision 日志:生图记录的上下文挂 extensions,stream 层
                        // (ImageGenerated 处)取用;重试换号后随新响应更新。
                        if let Some(vision) = &self.vision {
                            response
                                .extensions_mut()
                                .insert(crate::vision::VisionCapture {
                                    store: vision.clone(),
                                    capture_answer: has_images,
                                    account_email: account.email.clone(),
                                    requested_model: call.requested_model.clone(),
                                    upstream_model: call.upstream_model.clone(),
                                });
                        }
                        return Ok(response);
                    };
                    if let Some(log) = &self.client.log {
                        log.update_response(&call.request.request_id, &err.raw);
                    }
                    let message = err.message();
                    if let Some(attempt) = response.extensions().get::<Arc<Attempt>>() {
                        attempt.observe_payload(&err.raw);
                        attempt.finish("failed", Some(&message));
                    }
                    let status = if err.parsed.http_status != 0 {
                        err.parsed.http_status
                    } else {
                        502
                    };
                    match classify(&err.parsed, &message) {
                        StreamReaction::Abort { note } => {
                            crate::trace_warn!(
                                "dispatcher",
                                "{} -> {}: {}",
                                account.email,
                                note,
                                message
                            );
                            return Err(GatewayError::Upstream {
                                status,
                                message: format!(
                                    "{message}{}",
                                    crate::raycast::parser::content_policy_hint()
                                ),
                            });
                        }
                        StreamReaction::Cooldown { secs, reason, note } => {
                            crate::trace_warn!(
                                "dispatcher",
                                "{} -> {} (cooldown {}s): {}",
                                account.email,
                                note,
                                secs,
                                message
                            );
                            self.accounts.mark_cooldown(
                                &account.email,
                                unix_secs() as i64 + secs as i64,
                                &reason,
                            );
                            last_error = Some(GatewayError::Upstream { status, message });
                        }
                        StreamReaction::Remove { reason, note } => {
                            crate::trace_warn!(
                                "dispatcher",
                                "{} -> {}: {}",
                                account.email,
                                note,
                                message
                            );
                            self.remove_account(&account.email, &reason);
                            // 风控标记(流内形态)与 HTTP 403 同一处置:立即
                            // 终止,不换号;订阅缺失才继续轮换。
                            if err.parsed.is_flagged() {
                                return Err(GatewayError::Upstream { status, message });
                            }
                            last_error = Some(GatewayError::Upstream { status, message });
                        }
                        StreamReaction::PassThrough => {
                            crate::trace_warn!(
                                "dispatcher",
                                "{} -> upstream in-stream error (not rate-limit): {}",
                                account.email,
                                message
                            );
                            // 其他流内错误:还原 payload,交由解析层上报。
                            return Ok(restore_payload(response, &err.raw));
                        }
                    }
                }
                Err(err @ GatewayError::TokenInvalid { .. }) => {
                    self.remove_account(&account.email, "token 失效，无法续期");
                    last_error = Some(err);
                }
                Err(err) => {
                    // HTTP 层错误(非流内):账号本身不可用(风控 403 / 订阅
                    // 缺失 402)则摘号;订阅缺失换下一个,风控标记立即终止。
                    if err.is_account_dead() {
                        crate::trace_warn!(
                            "dispatcher",
                            "{} -> account unusable upstream (HTTP error), removing from pool: {}",
                            account.email,
                            err
                        );
                        self.remove_account(&account.email, &format!("账号不可用 ({err})"));
                        // 403 风控疑似出口/设备级标记:继续换号只会把池内
                        // 其余账号逐个送到同一标记面前(2026-12-23 复盘:
                        // 一次请求的重试链同秒烧掉三个号)。终止本请求,
                        // 剩余账号留给出口恢复后的流量。
                        if err.is_account_flagged() {
                            return Err(err);
                        }
                        last_error = Some(err);
                        continue;
                    }
                    crate::trace_error!(
                        "dispatcher",
                        "{} -> upstream request failed: {}",
                        account.email,
                        err
                    );
                    return Err(err);
                }
            }
        }

        // 池内账号全部 401 / 限额:透传最后一个真实错误。
        crate::trace_error!(
            "dispatcher",
            "all {} available accounts failed; surfacing last error to client",
            attempts
        );
        Err(last_error.unwrap_or_else(|| {
            enrich_no_account(
                GatewayError::NoAccount(
                    "no available Raycast account; add or refresh one via POST /v1/accounts/create"
                        .into(),
                ),
                &self.accounts,
            )
        }))
    }

    /// 复用聊天已选账号的客户端下载远程图片、上传附件并回填文件 ID。
    /// 每次换号重新按该账号的代理设置执行，避免提前使用共享直连出口。
    ///
    /// `chat_id` is the request's `thread_id` — the upstream scopes uploads to
    /// a chat, and the builder already derives it for session affinity.
    ///
    /// Degradation: an attachment that fails to upload is dropped and its
    /// message text gains the client's omission placeholder, mirroring how the
    /// official client handles images it cannot attach. Requests still go out
    /// (text-only) when everything fails.
    ///
    /// 首轮对话成功受理后异步补发会话标题请求(`ai_chat_title`,真客户端
    /// 行为对齐):独立 tokio 任务,失败静默,不影响响应路径。上下文全部
    /// 克隆进任务,持借用直接 spawn 会撞 'static。
    fn maybe_spawn_title(
        &self,
        client: &RaycastClient,
        request: &RaycastChatRequest,
        account: &AccountRow,
        device_id: &str,
        call: &CallContext,
    ) {
        // 仅真实推理调用补标题:compaction/summarize 等内部调用
        // (CallType::Compact)本身不发。压缩后的 inference 请求由
        // is_first_turn 的摘要前缀排除兜住(压缩历史无 assistant 但
        // 不是新会话)。
        if call.call_type != CallType::Inference {
            return;
        }
        if !crate::raycast::title::is_first_turn(request) {
            return;
        }
        let Some(body) = crate::raycast::title::build_title_body(request) else {
            return;
        };
        let client = client.clone();
        let email = account.email.clone();
        let token = account.access_token.clone();
        let device_id = device_id.to_string();
        // 标题请求的统计/日志上下文:直接派生自主请求,不依赖 task-local
        // (spawn 后取不到)。统计行复用主 request_id(与换号重试共享同一
        // request_id 的既有口径一致,COUNT(DISTINCT request_id) 仍是客户端
        // 请求数);日志行因 request_logs.request_id 唯一约束另行加后缀。
        // locale/timezone 取自 region 已应用的请求体(主 call 的 region 尚未
        // 写回,upstream_region 为 None)。
        let mut context = call.request.clone();
        context.requested_at = unix_secs() as i64;
        let title_call = CallContext {
            request: context,
            requested_model: call.requested_model.clone(),
            requested_effort: None,
            requested_thinking_json: None,
            upstream_provider: "openai".into(),
            upstream_model: crate::raycast::title::TITLE_MODEL.into(),
            upstream_effort: None,
            upstream_region: Some(crate::geo::Region {
                locale: request.locale.clone(),
                timezone: request.timezone.clone(),
            }),
            call_type: CallType::Title,
            accounting: None,
        };
        tokio::spawn(async move {
            client
                .send_title_background(title_call, &email, &token, &device_id, &body)
                .await;
        });
    }

    /// 生图参考图上传(图生图工作台):按账号出口解析远程图片,走与 chat
    /// 附件完全相同的 `ai/files` 注册 + 预签名 PUT 流程和 fileId 缓存。
    /// 返回上游文件 id 及图片内容,由调用方在选定账号真正发起请求时落盘
    /// Vision 日志。若 401 续期成功,新 `access_token` 原地写回 `upload.account`。
    /// 续期失败或遇到账号致命错误(402/403)时摘号清缓存。
    pub(crate) async fn upload_image(
        &self,
        upload: ReferenceUpload<'_>,
        attachment: &crate::core::message::Attachment,
    ) -> Result<UploadedReference, GatewayError> {
        let ReferenceUpload {
            client,
            account,
            device_id,
            thread_id,
            image_formats,
        } = upload;
        let attachment = match attachment {
            crate::core::message::Attachment::Remote { url } => {
                let clients = client.fetch_clients(crate::raycast::Transport::Got)?;
                crate::core::attachment::fetch_url(&clients, url)
                    .await
                    .ok_or_else(|| GatewayError::BadRequest("远程图片下载失败".into()))?
            }
            inline => inline.clone(),
        };
        let crate::core::message::Attachment::Inline { media_type, data } = attachment else {
            return Err(GatewayError::BadRequest("图片内容无效".into()));
        };
        if !image_formats.contains(&media_type) {
            return Err(GatewayError::BadRequest("模型不支持该图片格式".into()));
        }
        let content_hash = crate::raycast::builder::inline_identity(&data);
        // 缓存命中:同账号同会话的同一张图,零上传直接引用(真客户端每轮只
        // 回放 fileId 的行为)。
        let (id, fresh) = if let Some(cache) = &self.file_cache
            && let Some(id) = cache.get(&account.email, thread_id, &content_hash)
        {
            crate::trace_info!(
                "dispatcher",
                "{} -> imagegen reference cache hit file={} bytes={}",
                account.email,
                id,
                data.len()
            );
            (id, false)
        } else {
            // 401 续期对齐 send_chat:过期 token 原地换新并写回 account,
            // 供后续参考图与 generate_image 复用;不可恢复则摘号清缓存。
            let filename = crate::core::attachment::upload_filename(&media_type, &data);
            let mut id = client
                .upload_file(
                    &account.access_token,
                    device_id,
                    thread_id,
                    &filename,
                    &media_type,
                    &data,
                )
                .await;
            if let Err(GatewayError::TokenInvalid { .. }) = &id {
                match self.renew(account).await {
                    Ok(()) => {
                        let client = client.for_account(account)?;
                        id = client
                            .upload_file(
                                &account.access_token,
                                device_id,
                                thread_id,
                                &filename,
                                &media_type,
                                &data,
                            )
                            .await;
                    }
                    Err(error) => {
                        id = Err(error);
                    }
                }
            }
            let id = match id {
                Ok(id) => id,
                Err(error @ GatewayError::TokenInvalid { .. }) => {
                    self.remove_account(&account.email, "token 失效，无法续期");
                    return Err(error);
                }
                Err(error) if error.is_account_dead() => {
                    self.remove_account(&account.email, &format!("账号不可用 ({error})"));
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
            // 上传成功后写入缓存;失败仅是下一轮多传一次。
            if let Some(cache) = &self.file_cache {
                cache.put(&account.email, thread_id, &content_hash, &id);
            }
            crate::trace_info!(
                "dispatcher",
                "{} -> imagegen reference uploaded file={} type={} bytes={}",
                account.email,
                id,
                media_type,
                data.len()
            );
            (id, true)
        };
        Ok(UploadedReference {
            id,
            media_type,
            data,
            cache_hit: !fresh,
        })
    }

    /// 供生图路径复用 401 原地续期与致命错误摘号(与 send_chat 对齐)。
    pub(crate) async fn renew_account(&self, account: &mut AccountRow) -> Result<(), GatewayError> {
        self.renew(account).await
    }

    /// 摘除不可用账号并清理该账号的 fileId 缓存。
    pub(crate) fn retire_account(&self, email: &str, reason: &str) {
        self.remove_account(email, reason);
    }

    /// 记录生图参考图的 Vision 日志(失败不阻断生图),返回成功落盘的 content_hash 列表。
    pub(crate) fn record_reference_vision(
        &self,
        log: ReferenceVisionLog<'_>,
        account_email: &str,
        uploaded: &[UploadedReference],
    ) -> Vec<String> {
        let Some(vision) = &self.vision else {
            return Vec::new();
        };
        let mut hashes = Vec::with_capacity(uploaded.len());
        for item in uploaded {
            if let Some(hash) = vision.record(crate::vision::NewVisionLog {
                request_id: log.request_id,
                account_email,
                requested_model: Some(log.requested_model),
                upstream_model: Some(log.upstream_model),
                kind: "vision",
                arguments: None,
                media_type: &item.media_type,
                data: &item.data,
                cache_hit: item.cache_hit,
                upstream_url: None,
            }) {
                hashes.push(hash);
            }
        }
        hashes
    }

    async fn upload_attachments(
        &self,
        client: &RaycastClient,
        request: &mut RaycastChatRequest,
        account: &AccountRow,
        device_id: &str,
        call: &CallContext,
    ) {
        let pending = std::mem::take(&mut request.pending_uploads);
        for upload in pending {
            // 内容身份:缓存键与真客户端 fileId 去重语义对齐(同会话同图只
            // 上传一次)。Remote 先下载再算哈希 —— 下载在缓存查询之前,因为
            // 哈希即身份,URL 变化不影响命中。
            let result = async {
                let attachment = match upload.attachment {
                    crate::core::message::Attachment::Remote { url } => {
                        let clients = client.fetch_clients(crate::raycast::Transport::Got)?;
                        crate::core::attachment::fetch_url(&clients, &url)
                            .await
                            .ok_or_else(|| GatewayError::BadRequest("远程图片下载失败".into()))?
                    }
                    inline => inline,
                };
                let crate::core::message::Attachment::Inline { media_type, data } = attachment
                else {
                    return Err(GatewayError::BadRequest("图片内容无效".into()));
                };
                if !request.image_formats.contains(&media_type) {
                    return Err(GatewayError::BadRequest("模型不支持该图片格式".into()));
                }
                let content_hash = crate::raycast::builder::inline_identity(&data);
                // 缓存命中:同账号同会话的同一张图,零上传直接引用
                // (真客户端每轮只回放 fileId 的行为)。
                if let Some(cache) = &self.file_cache
                    && let Some(id) = cache.get(&account.email, &request.thread_id, &content_hash)
                {
                    crate::trace_info!(
                        "dispatcher",
                        "{} -> attachment cache hit file={} bytes={}",
                        account.email,
                        id,
                        data.len()
                    );
                    return Ok((id, media_type, data, content_hash, false));
                }
                let id = client
                    .upload_file(
                        &account.access_token,
                        device_id,
                        &request.thread_id,
                        &crate::core::attachment::upload_filename(&media_type, &data),
                        &media_type,
                        &data,
                    )
                    .await?;
                Ok((id, media_type, data, content_hash, true))
            }
            .await;
            match result {
                Ok((id, media_type, data, content_hash, fresh)) => {
                    if fresh {
                        crate::trace_info!(
                            "dispatcher",
                            "{} -> attachment uploaded file={} type={} bytes={}",
                            account.email,
                            id,
                            media_type,
                            data.len()
                        );
                        // 上传成功后写入缓存;失败仅是下一轮多传一次。
                        if let Some(cache) = &self.file_cache {
                            cache.put(&account.email, &request.thread_id, &content_hash, &id);
                        }
                    }
                    // Vision 日志:识图附件按内容落盘(含缓存命中轮,与 fileId
                    // 缓存语义一致 —— 每轮的请求记录都能看到图)。失败不阻断。
                    if let Some(vision) = &self.vision {
                        vision.record(crate::vision::NewVisionLog {
                            request_id: &call.request.request_id,
                            account_email: &account.email,
                            requested_model: Some(&call.requested_model),
                            upstream_model: Some(&call.upstream_model),
                            kind: "vision",
                            arguments: None,
                            media_type: &media_type,
                            data: &data,
                            cache_hit: !fresh,
                            upstream_url: None,
                        });
                    }
                    if let Some(message) = request.messages.get_mut(upload.message_index) {
                        message
                            .content
                            .attachments
                            .get_or_insert_with(Vec::new)
                            .push(RaycastAttachment::image(id));
                    }
                }
                Err(error) => {
                    // 下载失败 / 格式不支持 / 内容无效 / 上传失败都走这里:
                    // 降级逻辑一致,日志用中性措辞避免误指原因。
                    crate::trace_warn!(
                        "dispatcher",
                        "{} -> attachment processing failed, dropping image: {}",
                        account.email,
                        error
                    );
                    if let Some(message) = request.messages.get_mut(upload.message_index) {
                        message.content.text.push(' ');
                        message
                            .content
                            .text
                            .push_str(crate::core::message::IMAGE_OMITTED_PLACEHOLDER);
                        if message
                            .content
                            .attachments
                            .as_ref()
                            .is_some_and(Vec::is_empty)
                        {
                            message.content.attachments = None;
                        }
                    }
                }
            }
        }
        // Any message still carrying an empty attachments array had all its
        // uploads fail; strip the field to keep the wire shape honest.
        for message in &mut request.messages {
            if message
                .content
                .attachments
                .as_ref()
                .is_some_and(|ids| ids.is_empty())
            {
                message.content.attachments = None;
            }
        }
    }

    /// 拉模型列表。与 `Self::send_chat` 一致地做 401 续期与账号故障切换:
    /// 当前轮到的账号失效不应让整个模型列表失败。
    pub async fn fetch_models(&self) -> Result<Vec<RaycastRawModel>, GatewayError> {
        let attempts = self.accounts.count_available().max(1);
        let mut last_error: Option<GatewayError> = None;
        for _ in 0..attempts {
            let mut account = match self.accounts.next_available() {
                Ok(account) => account,
                Err(error) => return Err(last_error.unwrap_or(error)),
            };
            let client = self.client.for_account(&account)?;
            let mut result = client.fetch_models(&account.access_token).await;
            if matches!(result, Err(GatewayError::TokenInvalid { .. })) {
                result = match self.renew(&mut account).await {
                    Ok(()) => client.fetch_models(&account.access_token).await,
                    Err(error) => Err(error),
                };
            }
            match result {
                Ok(models) => return Ok(models),
                Err(err @ GatewayError::TokenInvalid { .. }) => {
                    self.remove_account(&account.email, "token 失效，无法续期");
                    last_error = Some(err);
                }
                Err(err) if err.is_account_dead() => {
                    crate::trace_warn!(
                        "dispatcher",
                        "{} -> account unusable upstream (models), removing from pool: {}",
                        account.email,
                        err
                    );
                    self.remove_account(&account.email, &format!("账号不可用 ({err})"));
                    // 与 send_chat 同一策略:风控标记立即终止,不换号。
                    if err.is_account_flagged() {
                        return Err(err);
                    }
                    last_error = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_error
            .unwrap_or_else(|| GatewayError::NoAccount("no available Raycast account".into())))
    }

    /// 把上游响应转成 canonical 事件流;流在输出前被截断时经本调度器重发一次。
    /// 响应携带已选账号的图片下载客户端，重试换号后随新响应更新。
    pub(crate) fn events(
        &self,
        response: reqwest::Response,
        request: RaycastChatRequest,
        log: Arc<RequestLogStore>,
        call: CallContext,
    ) -> impl Stream<Item = CanonicalEvent> + Send + 'static + use<> {
        let id = debug::current_request_id();
        let timeout = self.client.config.get().upstream_timeout();
        let dispatcher = self.clone();
        canonical_events_with_retry(response, log, timeout, move || {
            Box::pin(async move {
                debug::REQUEST_ID
                    .scope(id, dispatcher.send_chat(&request, &call, None))
                    .await
            })
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/account/dispatcher.rs"]
mod tests;
