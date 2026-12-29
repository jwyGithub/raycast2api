//! 按已选账号的出口发送请求，并处理账号配置的直连回退与 OAuth 续期。
use super::client::RaycastClient;
use crate::log::store::RequestLogStore;
use crate::statistics::{Attempt, CallContext};
use crate::{error::GatewayError, log::context as debug};
use std::sync::Arc;

pub(super) enum SendContext<'a> {
    Untracked,
    Dashboard {
        hits: &'a [crate::filter::FilterHit],
        log: &'a RequestLogStore,
        id: &'a str,
    },
    Inference {
        hits: &'a [crate::filter::FilterHit],
        call: &'a CallContext,
        email: &'a str,
        reserved: Option<Arc<Attempt>>,
    },
}

impl RaycastClient {
    /// 所有账号端点复用该账号的出口；仅启用回退时允许代理失败后直连。
    /// 网络错误、响应头超时和代理认证失败可回退，HTTP 业务错误不重放。
    ///
    /// `transport` 同时决定用哪组 HTTP 客户端:chat 请求走 h2 能力组
    /// (对齐真实客户端的 undici fetch),其余端点走 HTTP/1.1 组(对齐 got)。
    pub(super) async fn send(
        &self,
        request: reqwest::Request,
        transport: super::client::Transport,
        context: SendContext<'_>,
    ) -> Result<reqwest::Response, GatewayError> {
        let channels = self.request_channels(transport)?;
        let mut last = None;
        let body_bytes = request
            .body()
            .and_then(|body| body.as_bytes())
            .map(<[u8]>::len);
        let (context, mut reserved, log) = match context {
            SendContext::Untracked => (None, None, None),
            SendContext::Dashboard { log, id, hits } => (None, None, Some((log, id, hits))),
            SendContext::Inference {
                hits,
                call,
                email,
                reserved,
            } => (
                Some((call, email)),
                reserved,
                self.log
                    .as_deref()
                    .map(|log| (log, call.request.request_id.as_str(), hits)),
            ),
        };
        let account = context.map(|(_, email)| email);
        let mut request_logged = false;
        for (channel, client) in channels {
            let replay = request
                .try_clone()
                .ok_or_else(|| GatewayError::Internal("upstream body is not replayable".into()))?;
            let attempt = if let Some((call, email)) = context {
                if let Some(attempt) = reserved.take() {
                    attempt.bind_account(email, call.upstream_region.as_ref())?;
                    Some(attempt)
                } else {
                    let attempt = crate::statistics::Attempt::start(
                        self.statistics.clone(),
                        call,
                        Some(email),
                    );
                    if attempt.is_none() && call.accounting.as_ref().is_some_and(|key| key.required)
                    {
                        return Err(GatewayError::UsageTrackingUnavailable);
                    }
                    attempt
                }
            } else {
                None
            };
            if !request_logged && let Some((log, id, hits)) = log {
                log.record_upstream_request(id, &replay, hits);
                request_logged = true;
            }
            // 失败日志带耗时:瞬间失败(复用到死连接)与等几秒才失败(上游收下
            // 请求后主动断开)是两种不同成因,排查 "connection closed before
            // message completed" 时靠它区分。
            let started = std::time::Instant::now();
            match tokio::time::timeout(self.settings.upstream_timeout(), client.execute(replay))
                .await
            {
                Ok(Ok(mut response)) => {
                    crate::trace_info!(
                        "upstream",
                        "sent via channel={} account={} status={} elapsed={}ms",
                        channel,
                        account.unwrap_or("-"),
                        response.status().as_u16(),
                        started.elapsed().as_millis(),
                    );
                    if let Some((log, id, _)) = log {
                        log.record_response_headers(id, response.headers());
                    }
                    // Proxy authentication failure is a channel failure, unlike account 401/429.
                    if self.fallback_direct()
                        && channel != "direct"
                        && response.status() == reqwest::StatusCode::PROXY_AUTHENTICATION_REQUIRED
                    {
                        let error = GatewayError::Upstream {
                            status: 407,
                            message: "proxy authentication failed".into(),
                        };
                        if let Some(attempt) = attempt {
                            attempt.set_http_status(407);
                            attempt.fail(&error);
                        }
                        last = Some(error);
                        continue;
                    }
                    if let Some(attempt) = attempt {
                        attempt.set_http_status(response.status().as_u16());
                        response.extensions_mut().insert(attempt);
                    }
                    let id = debug::current_request_id();
                    if id != "-" {
                        debug::record_channel(&id, channel);
                    }
                    return Ok(response);
                }
                Ok(Err(error)) => {
                    crate::trace_warn!(
                        "upstream",
                        "send failed via channel={} account={} elapsed={}ms body_bytes={:?} is_connect={} error={}",
                        channel,
                        account.unwrap_or("-"),
                        started.elapsed().as_millis(),
                        body_bytes,
                        error.is_connect(),
                        crate::error::error_chain(&error)
                    );
                    last = Some(GatewayError::from(error));
                }
                Err(_) => {
                    crate::trace_warn!(
                        "upstream",
                        "send failed via channel={} account={} elapsed={}ms body_bytes={:?} (response header timeout)",
                        channel,
                        account.unwrap_or("-"),
                        started.elapsed().as_millis(),
                        body_bytes
                    );
                    last = Some(GatewayError::Upstream {
                        status: 504,
                        message: "upstream response header timeout".into(),
                    });
                }
            }
            if let (Some(attempt), Some(error)) = (attempt, &last) {
                attempt.fail(error);
            }
        }
        Err(last.expect("at least one channel is always configured"))
    }

    pub(crate) async fn oauth_token(
        &self,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, GatewayError> {
        // OAuth 按账号选择直连或其指定代理；不重放可能已完成令牌轮换的请求。
        let channels = self.request_channels(super::client::Transport::Got)?;
        let (_, http) = channels[0];
        // 真客户端的 refresh_token 换新走 form-urlencoded(URLSearchParams +
        // content-type: application/x-www-form-urlencoded,backend/index.mjs
        // #_()/#$());JSON 形态只用于 authorization_code 交换,网关不做该步。
        // 用 form 发送以对齐 wire 形态。
        let mut form = Vec::new();
        if let Some(map) = body.as_object() {
            for (key, value) in map {
                let text = match value {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                form.push((key.clone(), text));
            }
        }
        #[cfg(test)]
        let oauth_url = self
            .oauth_url
            .as_deref()
            .unwrap_or(crate::raycast::endpoints::OAUTH_TOKEN_URL);
        #[cfg(not(test))]
        let oauth_url = crate::raycast::endpoints::OAUTH_TOKEN_URL;
        let request = http
            .post(oauth_url)
            .header("Accept", "application/json")
            .form(&form)
            .timeout(self.settings.upstream_timeout())
            .build()?;
        // OAuth rotates tokens: only connection establishment failure is safe to replay.
        match http.execute(request).await {
            Err(error) if self.fallback_direct() && error.is_connect() => {
                let direct_request = self
                    .http
                    .post(oauth_url)
                    .header("Accept", "application/json")
                    .form(&form)
                    .timeout(self.settings.upstream_timeout())
                    .build()?;
                Ok(self.http.execute(direct_request).await?)
            }
            result => Ok(result?),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/raycast/transport.rs"]
mod tests;
