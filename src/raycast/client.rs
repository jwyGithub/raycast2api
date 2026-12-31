//! Async client for the Raycast AI backend — transport only.
//!
//! Builds signed requests (see [`crate::signature`]) and talks to the upstream
//! endpoints with an *explicit* token. Which account to use, rotation,
//! cooldowns and token renewal belong to [`crate::account::dispatcher`].

use std::sync::Arc;

use reqwest::Client;
use reqwest::header::{HeaderMap, HeaderValue};

use super::constants::{TITLE_BODY_TIMEOUT, TITLE_REQUEST_TIMEOUT};
use super::endpoints::{
    API_USER_AGENT, RAYCAST_AI_CREDITS_DETAILS_URL, RAYCAST_AI_CREDITS_URL, RAYCAST_API_URL,
    RAYCAST_FILES_URL, RAYCAST_ME_URL, RAYCAST_MODELS_URL, RAYCAST_TRIAL_STATUS_URL,
    STREAM_USER_AGENT,
};
use crate::config::Settings;
use crate::error::GatewayError;
use crate::log::store::RequestLogStore;
use crate::signature::calculate_signature_v2;
use crate::statistics::{Attempt, CallContext, store::StatisticsStore};
use crate::util::unix_secs;

use super::parser::content_policy_hint;
use super::wire::{
    FileRegistration, RaycastCredits, RaycastCreditsDetails, RaycastMe, RaycastModelsResponse,
    RaycastRawModel, RaycastSseError, RaycastTrialStatus,
};

use super::transport::SendContext;
pub use crate::proxies::Transport;

/// 当前账号的单个代理及其回退选项，由数据库中的账号设置生成。
#[derive(Clone)]
pub(super) struct AccountProxy {
    pub id: String,
    pub revision: String,
    pub fallback_direct: bool,
    pub http: Client,
    pub chat_http: Client,
}

/// 共享客户端尚未选号；只有 for_account 返回的客户端可以发起账号请求。
#[derive(Clone)]
pub(super) enum AccountRoute {
    Unselected,
    Direct,
    Proxy(AccountProxy),
}

/// Shared direct pools and per-account proxy clients for both upstream transports.
#[derive(Clone)]
pub struct RaycastClient {
    pub(super) http: Client,
    pub(super) account_route: AccountRoute,
    pub(crate) proxy_store: Option<Arc<crate::proxies::store::ProxyStore>>,
    /// chat 专用直连客户端(h2 能力,对齐 undici fetch)。
    pub(super) chat_http: Client,
    pub(crate) settings: Arc<Settings>,
    pub(crate) statistics: Arc<StatisticsStore>,
    pub(crate) log: Option<Arc<RequestLogStore>>,
    #[cfg(test)]
    pub(crate) chat_url: Option<String>,
    #[cfg(test)]
    pub(crate) models_url: Option<String>,
    #[cfg(test)]
    pub(crate) files_url: Option<String>,
    #[cfg(test)]
    pub(crate) oauth_url: Option<String>,
}

impl RaycastClient {
    /// Build shared direct pools; account proxy clients are cached by ProxyStore.
    pub fn new(settings: Arc<Settings>, statistics: Arc<StatisticsStore>) -> Self {
        let timeout = settings.upstream_timeout();
        Self {
            http: crate::proxies::direct_client(timeout),
            account_route: AccountRoute::Unselected,
            proxy_store: None,
            chat_http: crate::proxies::direct_chat_client(timeout),
            settings,
            statistics,
            log: None,
            #[cfg(test)]
            chat_url: None,
            #[cfg(test)]
            models_url: None,
            #[cfg(test)]
            files_url: None,
            #[cfg(test)]
            oauth_url: None,
        }
    }

    pub fn with_proxy_store(mut self, store: Arc<crate::proxies::store::ProxyStore>) -> Self {
        self.proxy_store = Some(store);
        self
    }

    /// 按当前账号的 proxy 和 proxy_fallback_direct 选择出口，不读取全局代理配置。
    /// 指定代理不存在或无法构造客户端时返回错误，不隐式改为直连。
    pub(crate) fn for_account(
        &self,
        account: &crate::account::store::AccountRow,
    ) -> Result<Self, GatewayError> {
        let mut client = self.clone();
        if account.proxy == "direct" {
            client.account_route = AccountRoute::Direct;
        } else {
            let store = self
                .proxy_store
                .as_ref()
                .ok_or_else(|| GatewayError::Internal("proxy store unavailable".into()))?;
            let (revision, (http, chat)) =
                store.clients_with_revision(&account.proxy, self.settings.upstream_timeout())?;
            client.account_route = AccountRoute::Proxy(AccountProxy {
                id: account.proxy.clone(),
                revision,
                fallback_direct: account.proxy_fallback_direct,
                http,
                chat_http: chat,
            });
        }
        Ok(client)
    }

    /// 当前账号的请求出口：直连，或指定代理；仅勾选回退时追加直连。
    /// 共享客户端未选号时拒绝请求，避免绕过账号设置。
    pub(super) fn request_channels(
        &self,
        transport: Transport,
    ) -> Result<Vec<(&str, &Client)>, GatewayError> {
        let direct = match transport {
            Transport::Got => &self.http,
            Transport::ChatFetch => &self.chat_http,
        };
        match &self.account_route {
            AccountRoute::Unselected => Err(GatewayError::Internal(
                "upstream account must be selected before request".into(),
            )),
            AccountRoute::Direct => Ok(vec![("direct", direct)]),
            AccountRoute::Proxy(proxy) => {
                let http = match transport {
                    Transport::Got => &proxy.http,
                    Transport::ChatFetch => &proxy.chat_http,
                };
                let mut channels = vec![(proxy.id.as_str(), http)];
                if proxy.fallback_direct {
                    channels.push(("direct", direct));
                }
                Ok(channels)
            }
        }
    }

    pub(crate) fn fallback_direct(&self) -> bool {
        matches!(&self.account_route, AccountRoute::Proxy(proxy) if proxy.fallback_direct)
    }

    /// 地区缓存版本必须与当前客户端来自同一份代理配置。
    pub(crate) async fn resolve_region(
        &self,
        regions: &crate::geo::EgressResolver,
    ) -> Result<crate::geo::Region, GatewayError> {
        match &self.account_route {
            AccountRoute::Unselected => Err(GatewayError::Internal(
                "upstream account must be selected before geo probe".into(),
            )),
            AccountRoute::Direct => Ok(regions.resolve_for("direct", None).await),
            AccountRoute::Proxy(proxy) => Ok(regions
                .resolve_versioned(&proxy.id, Some(&proxy.revision), Some(&proxy.http))
                .await),
        }
    }

    /// 下载客户端也由已选账号生成。生成图片使用 chat 池，输入图片使用 got 池。
    pub(crate) fn fetch_clients(&self, transport: Transport) -> Result<Vec<Client>, GatewayError> {
        Ok(self
            .request_channels(transport)?
            .into_iter()
            .map(|(_, client)| client.clone())
            .collect())
    }

    /// Common headers shared by every request, aligned to the real client's
    /// transport for this endpoint kind. The chat path (`ChatFetch`) selects
    /// the "x-Windows Version" UA variant, attaches the dispatcher-supplied
    /// DeviceId,
    /// the timestamp/signature pair and the `autoModels` experimental flag,
    /// plus undici fetch's automatic headers. All other endpoints (`Got`) use
    /// the `x-Windows-amd64` UA variant and got's automatic headers; GETs in
    /// the real client carry *no* DeviceId and no signature pair, so
    /// `device_id` is `None` there.
    ///
    /// The `accept-encoding` values are the exact strings the real client's
    /// two stacks send (verified against Charles captures 2026-12-07; the
    /// per-stack derivations are documented on `Transport::accept_encoding`).
    /// They are set explicitly so reqwest sends byte-identical headers; the
    /// tower-http decompression layer only injects its own value when the
    /// header is absent, so responses still get transparently decompressed.
    fn base_headers(
        &self,
        transport: Transport,
        bearer: &str,
        signed_body: Option<(&str, &str)>,
    ) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let bearer = format!("Bearer {bearer}");
        // These values come from config/HMAC output and are always valid header text.
        headers.insert(
            "Authorization",
            HeaderValue::from_str(&bearer).expect("valid bearer header"),
        );
        headers.insert(
            "User-Agent",
            HeaderValue::from_static(match transport {
                Transport::ChatFetch => STREAM_USER_AGENT,
                Transport::Got => API_USER_AGENT,
            }),
        );
        // Automatic headers the real client's HTTP stack adds on top of the
        // ones the application code sets (undici fetch / got defaults).
        headers.insert(
            "Accept-Encoding",
            HeaderValue::from_static(transport.accept_encoding()),
        );
        if transport == Transport::ChatFetch {
            headers.insert("Accept-Language", HeaderValue::from_static("*"));
            headers.insert("Sec-Fetch-Mode", HeaderValue::from_static("cors"));
        }
        if let Some((device_id, body)) = signed_body {
            let timestamp = unix_secs().to_string();
            let signature = calculate_signature_v2(
                &timestamp,
                device_id,
                body,
                &self.settings.raycast_signature_secret,
            );
            headers.insert(
                "X-Raycast-DeviceId",
                // Dispatcher-supplied device id (experiment 2026-12-08: a
                // per-request dynamic id, not the account's stored one); the
                // signature and this header always share the same value.
                HeaderValue::from_str(device_id).expect("valid device id"),
            );
            headers.insert(
                "X-Raycast-Timestamp",
                HeaderValue::from_str(&timestamp).expect("valid timestamp"),
            );
            headers.insert(
                "X-Raycast-Signature-v2",
                HeaderValue::from_str(&signature).expect("valid signature"),
            );
            headers.insert(
                "X-Raycast-Experimental",
                HeaderValue::from_static("autoModels"),
            );
        }
        headers
    }

    /// Build the request from the exact body bytes that will be sent.
    pub(super) fn build_chat_post(
        &self,
        token: &str,
        device_id: &str,
        body: &str,
    ) -> reqwest::RequestBuilder {
        let headers = self.base_headers(Transport::ChatFetch, token, Some((device_id, body)));
        #[cfg(test)]
        let url = self.chat_url.as_deref().unwrap_or(RAYCAST_API_URL);
        #[cfg(not(test))]
        let url = RAYCAST_API_URL;
        self.chat_http
            .post(url)
            .headers(headers)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json")
            .body(body.to_owned())
    }

    /// One signed chat POST with an explicit account (`email` is only used to
    /// label statistics). Status is validated; account rotation, token renewal
    /// and in-stream error handling live in [`crate::account::dispatcher`].
    ///
    /// `device_id` is whatever the dispatcher supplies (experiment 2026-12-08:
    /// a freshly generated 64-hex id per request, not the account's stored
    /// one); the signature and `X-Raycast-DeviceId` must use the same value.
    pub(crate) async fn chat(
        &self,
        email: &str,
        token: &str,
        device_id: &str,
        body: &super::FilteredBody,
        call: &CallContext,
        reserved: Option<Arc<Attempt>>,
    ) -> Result<reqwest::Response, GatewayError> {
        let request = self.build_chat_post(token, device_id, &body.json).build()?;
        let response = self
            .send(
                request,
                Transport::ChatFetch,
                SendContext::Inference {
                    hits: &body.hits,
                    call,
                    email,
                    reserved,
                },
            )
            .await?;
        let attempt = response.extensions().get::<Arc<Attempt>>().cloned();
        let result = ensure_success(
            response,
            self.log
                .as_deref()
                .map(|log| (log, call.request.request_id.as_str())),
        )
        .await;
        if let (Err(error), Some(attempt)) = (&result, attempt) {
            attempt.fail(error);
        }
        result
    }

    /// Background title-generation POST (`source:"ai_chat_title"`), byte-level
    /// mirror of the real client's post-first-turn request (2026-12-07 capture):
    /// same signed chat transport and endpoint as [`Self::chat`], response
    /// retained for logs and statistics only. Errors never fail the caller.
    ///
    /// Recorded as `call_type = "title"` in statistics (same `request_id` as
    /// the originating request, consistent with rotation/retry rows) and as an
    /// independent log row (`<request_id>-title`) with the originating path and
    /// client model, and the title call's own upstream model. The upstream
    /// counts it against the account's daily request quota, so leaving it
    /// invisible makes trial "N/day" burn rates unexplainable. It is never
    /// billed to a gateway API key (`CallType::Title` carries no accounting).
    pub(crate) async fn send_title_background(
        &self,
        call: CallContext,
        email: &str,
        token: &str,
        device_id: &str,
        body: &super::FilteredBody,
    ) {
        // 日志行 id:request_logs.request_id 唯一,与主请求行区分。
        let log_id = format!("{}-title", call.request.request_id);
        let attempt = Attempt::start(self.statistics.clone(), &call, Some(email));
        let request = match self
            .build_chat_post(token, device_id, &body.json)
            .timeout(TITLE_REQUEST_TIMEOUT)
            .build()
        {
            Ok(request) => request,
            Err(error) => {
                crate::log::trace::warn_once(
                    "title-build-failed",
                    &format!("background title request build failed: {error}"),
                );
                if let Some(attempt) = &attempt {
                    attempt.finish("failed", Some(&format!("build failed: {error}")));
                }
                return;
            }
        };
        if let Some(log) = &self.log {
            log.insert_title(&log_id, &call.request.request_id, &call.requested_model);
            log.record_upstream_request(&log_id, &request, &body.hits);
        }
        // Execute once on the account's primary chat channel.
        let channels = match self.request_channels(Transport::ChatFetch) {
            Ok(channels) => channels,
            Err(error) => {
                crate::log::trace::warn_once(
                    "title-channel-failed",
                    &format!("background title request has no channel: {error}"),
                );
                if let Some(attempt) = &attempt {
                    attempt.finish("failed", Some(&format!("no channel: {error}")));
                }
                return;
            }
        };
        let Some((_, client)) = channels.into_iter().next() else {
            if let Some(attempt) = &attempt {
                attempt.finish("failed", Some("no chat channel available"));
            }
            return;
        };
        let started = std::time::Instant::now();
        match tokio::time::timeout(self.settings.upstream_timeout(), client.execute(request)).await
        {
            Ok(Ok(response)) => {
                let status = response.status().as_u16();
                if let Some(log) = &self.log {
                    log.record_response_headers(&log_id, response.headers());
                }
                // Drain (bounded) so the connection returns to the pool; the
                // bytes double as the log row's response body.
                let drained = tokio::time::timeout(TITLE_BODY_TIMEOUT, response.bytes())
                    .await
                    .ok()
                    .and_then(|bytes| bytes.ok())
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
                if let (Some(log), Some(text)) = (&self.log, &drained) {
                    log.update_response(&log_id, text);
                }
                if let Some(attempt) = &attempt {
                    if let Some(text) = &drained {
                        // 标题也可能返回 SSE，usage 可在 finish_reason 之后单独到达。
                        if text.trim_start().starts_with('{') {
                            attempt.observe_payload(text);
                        } else {
                            for payload in text.lines().filter_map(super::sse::data_payload) {
                                attempt.observe_payload(payload);
                            }
                        }
                    }
                    attempt.set_http_status(status);
                    if (200..300).contains(&status) {
                        attempt.finish("completed", None);
                    } else {
                        attempt.finish(
                            "failed",
                            Some(
                                drained
                                    .as_deref()
                                    .unwrap_or("upstream title request rejected"),
                            ),
                        );
                    }
                }
                crate::trace_info!(
                    "title",
                    "background title sent account={email} status={status} elapsed={}ms",
                    started.elapsed().as_millis(),
                );
            }
            Ok(Err(error)) => {
                crate::trace_info!(
                    "title",
                    "background title request failed account={email}: {error}",
                );
                if let Some(attempt) = &attempt {
                    attempt.finish("failed", Some(&format!("upstream request error: {error}")));
                }
            }
            Err(_) => {
                crate::trace_info!(
                    "title",
                    "background title request timed out account={email}",
                );
                if let Some(attempt) = &attempt {
                    attempt.finish("failed", Some("upstream response header timeout"));
                }
            }
        }
    }

    /// Fetch the account's model list and format the gateway model IDs.
    pub async fn fetch_models(&self, token: &str) -> Result<Vec<RaycastRawModel>, GatewayError> {
        #[cfg(test)]
        let url = self.models_url.as_deref().unwrap_or(RAYCAST_MODELS_URL);
        #[cfg(not(test))]
        let url = RAYCAST_MODELS_URL;
        // The real client's `GET /ai/models` (Cjn in backend/index.mjs) carries
        // `X-Raycast-Experimental: autoModels` on every call — omitting it is
        // a fingerprint. Other GETs (`/me`, `/ai/credits`, ...) do not carry it.
        let mut parsed: RaycastModelsResponse = self
            .get_json_with_experimental(url, token, Some("autoModels"))
            .await?;
        // 自动刷新、手动刷新和健康检查都只接受非空的上游目录。
        if parsed.models.is_empty() {
            return Err(GatewayError::Upstream {
                status: 502,
                message: "upstream returned an empty model list".into(),
            });
        }
        let is_id_part = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        };
        for model in &mut parsed.models {
            model
                .extra
                .insert("owned_id".into(), model.id.clone().into());
            if let Some(name) = model.extra.get("name").cloned() {
                model.extra.insert("display_name".into(), name);
            } else {
                model.extra.remove("display_name");
            }
            if let Some((namespace, id)) = model.id.split_once('/')
                && is_id_part(namespace)
                && is_id_part(id)
            {
                model.id = id.to_owned();
            } else if let Some(brand) = model.extra.get("provider_brand").and_then(|v| v.as_str()) {
                model.id = model.id.replacen(&format!("{brand}-"), "", 1);
            }
        }
        Ok(parsed.models)
    }

    /// Register an attachment upload and push the bytes to the presigned
    /// target, returning the upstream file id the chat request then references
    /// (`content.attachments:[{id, type:"file"}]`).
    ///
    /// Mirrors the real client's `ai/files` flow: a signed POST registers the
    /// blob (md5-base64 checksum), the response carries a presigned `direct_upload`
    /// URL + headers, and a raw PUT pushes the bytes there — no signature
    /// headers on the PUT, exactly as the client does it.
    ///
    /// `chat_id` is the conversation's `thread_id` (the client scopes uploads
    /// to the chat). The signed POST uses the same dispatcher-supplied device
    /// id as chat.
    pub(crate) async fn upload_file(
        &self,
        token: &str,
        device_id: &str,
        chat_id: &str,
        filename: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Result<String, GatewayError> {
        let checksum = crate::core::attachment::upload_checksum(bytes);
        let body = serde_json::json!({
            "chat_id": chat_id,
            "blob": {
                "filename": filename,
                "byte_size": bytes.len(),
                "content_type": content_type,
                "checksum": checksum,
            }
        })
        .to_string();

        let mut headers = self.base_headers(Transport::Got, token, Some((device_id, &body)));
        headers.insert("Content-Type", HeaderValue::from_static("application/json"));
        headers.insert("Accept", HeaderValue::from_static("application/json"));

        // Test override (see the `files_url` field); production always hits
        // the real endpoint.
        #[cfg(test)]
        let files_url = self.files_url.as_deref().unwrap_or(RAYCAST_FILES_URL);
        #[cfg(not(test))]
        let files_url = RAYCAST_FILES_URL;
        let request = self
            .http
            .post(files_url)
            .headers(headers)
            .body(body)
            .build()?;
        // No CallContext here: a file upload is not an inference call and must
        // not create a statistics Attempt — send() only finalizes chat-stream
        // attempts, so one started here would be dropped un-finished and
        // recorded as "cancelled / upstream attempt dropped before a terminal
        // event" on every image attachment.
        let response = self
            .send(request, Transport::Got, SendContext::Untracked)
            .await?;
        let registered: FileRegistration = ensure_success(response, None).await?.json().await?;

        // Raw PUT to the presigned URL with exactly the headers the server
        // handed us (they carry the auth). The real client issues this PUT
        // through a bare got instance: no default UA/auth headers, but got
        // still adds its automatic `accept-encoding`. Failure here fails the
        // upload.
        let mut put = self.http.put(&registered.direct_upload.url);
        put = put.header(
            "Accept-Encoding",
            HeaderValue::from_static("gzip, deflate, br, zstd"),
        );
        for (key, value) in &registered.direct_upload.headers {
            let value = value.as_str().unwrap_or_default();
            put = put.header(key.as_str(), value);
        }
        let put_request: reqwest::Request = put
            .body(bytes.to_vec())
            .timeout(self.settings.upstream_timeout())
            .build()?;
        self.send(put_request, Transport::Got, SendContext::Untracked)
            .await?
            .error_for_status()?;

        Ok(registered.id)
    }

    /// Fetch the account profile + subscription for an explicit token.
    pub async fn fetch_me(&self, token: &str) -> Result<RaycastMe, GatewayError> {
        self.get_json(RAYCAST_ME_URL, token).await
    }

    /// Fetch the AI credit balance for an explicit token.
    pub async fn fetch_credits(&self, token: &str) -> Result<RaycastCredits, GatewayError> {
        self.get_json(RAYCAST_AI_CREDITS_URL, token).await
    }

    /// Fetch credit usage details (buckets + grants) for a time range
    /// (`today` | `7d` | `30d`,同客户端设置页)。
    pub async fn fetch_credits_details(
        &self,
        token: &str,
        range: &str,
    ) -> Result<RaycastCreditsDetails, GatewayError> {
        let url = format!(
            "{RAYCAST_AI_CREDITS_DETAILS_URL}?range={range}&tz={}",
            encode_query_value(&tz_name())
        );
        self.get_json(&url, token).await
    }

    /// Fetch trial status (limits + organizations). 试用号专用;Pro 号可能
    /// 404,由调用方按错误分类处理。
    pub async fn fetch_trial_status(
        &self,
        token: &str,
    ) -> Result<RaycastTrialStatus, GatewayError> {
        self.get_json(RAYCAST_TRIAL_STATUS_URL, token).await
    }

    /// Shared bearer-only GET returning parsed JSON. The real client issues
    /// these through the got instance (`Transport::Got`); no signature pair,
    /// no DeviceId. `experimental` adds the `X-Raycast-Experimental` header —
    /// only `/ai/models` sends it in the real client.
    async fn get_json_with_experimental<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        token: &str,
        experimental: Option<&str>,
    ) -> Result<T, GatewayError> {
        let mut headers = self.base_headers(Transport::Got, token, None);
        headers.insert("Accept", HeaderValue::from_static("application/json"));
        if let Some(flag) = experimental {
            headers.insert(
                "X-Raycast-Experimental",
                HeaderValue::from_str(flag).expect("valid experimental header"),
            );
        }
        let request = self
            .http
            .get(url)
            .headers(headers)
            .timeout(self.settings.upstream_timeout())
            .build()?;
        let response = self
            .send(request, Transport::Got, SendContext::Untracked)
            .await?;
        let response = ensure_success(response, None).await?;
        Ok(response.json().await?)
    }

    /// Bearer-only GET with no `X-Raycast-Experimental` header.
    async fn get_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        token: &str,
    ) -> Result<T, GatewayError> {
        self.get_json_with_experimental(url, token, None).await
    }
}

/// Turn a non-2xx upstream response into a [`GatewayError::Upstream`]
/// (401 gets the dedicated [`GatewayError::TokenInvalid`] variant).
async fn ensure_success(
    response: reqwest::Response,
    log: Option<(&RequestLogStore, &str)>,
) -> Result<reqwest::Response, GatewayError> {
    if response.status().is_success() {
        return Ok(response);
    }
    let status = response.status().as_u16();
    let attempt = response.extensions().get::<Arc<Attempt>>().cloned();
    let mut message = response.text().await.unwrap_or_default();
    if let Some((log, id)) = log {
        log.update_response(id, &message);
    }
    if let Some(attempt) = attempt {
        attempt.observe_payload(&message);
    }
    // 内容策略拦截可能以 HTTP 错误(而非流内 payload)形式出现:同样附上
    // 排查提示,并识别为"非账号故障",让上层不摘号不轮换。
    let hint = RaycastSseError {
        message: Some(message.clone()),
        code: None,
        category: None,
        subcode: None,
        http_status: status,
        retry_after: None,
    };
    if message.contains("content_policy_blocked")
        || message.contains("refusal_blocked")
        || hint.is_content_policy_blocked()
    {
        message.push_str(content_policy_hint());
    }
    if status == 401 {
        return Err(GatewayError::TokenInvalid { message });
    }
    Err(GatewayError::Upstream { status, message })
}

/// 时区名(IANA,如 `Asia/Shanghai`),与客户端一致;取不到回退 UTC。
fn tz_name() -> String {
    // `TZ` 环境变量是容器/服务器场景下最可靠的信号;Windows 上通常没设,
    // 直接用 UTC(上游只拿它做展示对齐,不影响数值)。
    std::env::var("TZ").unwrap_or_else(|_| "UTC".into())
}

/// 最小 query 值转义:保留字母数字与 `-._~`,其余转 `%XX`。
fn encode_query_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
#[path = "../../tests/unit/raycast/client.rs"]
mod account_proxy_tests;
