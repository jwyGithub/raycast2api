//! 按账号选择的代理传输与共享 HTTP 客户端构造。

pub use constants::UPSTREAM_POOL_IDLE_TIMEOUT;

mod constants;
pub(crate) mod probe;
pub mod store;

use crate::error::GatewayError;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// 真实客户端的两条出站 HTTP 管道(逆向 `backend/index.mjs` + 内嵌 Node 实测,
/// 2026-11-23;详见 doc/raycast-tls-fingerprint-2026-11-22.md §4.2)。
///
/// 放在本模块而非 `raycast::client`:两条管道的 **HTTP 版本差异(h2 vs
/// HTTP/1.1)是传输层/代理构建关注点**,`base_builder` 按它分叉 ALPN 行为;
/// UA/请求头语义只是管道的派生属性。避免低层 `proxies` 依赖高层 `raycast`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    /// AI 对话(`POST /ai/chat_completions`):内嵌 Node 的 undici `fetch`。
    /// UA 用 `x-Windows Version` 变体;undici 自动补 `accept-language: *`、
    /// `sec-fetch-mode: cors`、`accept-encoding: br, gzip, deflate, zstd`
    /// (2026-12-07 真机抓包,br 在前);
    /// ALPN 全量协商,服务端选 h2 即 h2。
    ChatFetch,
    /// 其余 API(got 实例,`prefixUrl .../api/v1`):/me、/ai/credits、
    /// models、`ai/files` 注册、oauth/token 等。UA 用 `x-Windows-amd64`
    /// 变体;got 自动补 `accept-encoding: gzip, deflate, br, zstd`,不补
    /// accept-language / sec-fetch-mode;真实客户端无 ALPN 扩展、纯
    /// HTTP/1.1,`http1_only()` 锁定。
    Got,
}

impl Transport {
    /// got/undici 自动写入的 `accept-encoding`。chat 值以 2026-12-07 真机
    /// Charles 抓包为准:主对话与标题 POST 实发 `br, gzip, deflate, zstd`
    /// (顺序如此,br 在前)。此前按 Raycast 内嵌 Node 26.13.1 的 undici
    /// `fetch()` 实测写的 `gzip, deflate` 与线上行为不符 — 客户端实际通过
    /// 自定义 undici dispatcher 显式带上了 brotli/zstd。got 系按 brotli+zstd
    /// 能力检测拼 `gzip, deflate, br, zstd`(index.mjs `vVt`/`yVt`,Node 26
    /// 两者皆可用;2026-12-07 抓包同值)。
    pub fn accept_encoding(self) -> &'static str {
        match self {
            Self::ChatFetch => "br, gzip, deflate, zstd",
            Self::Got => "gzip, deflate, br, zstd",
        }
    }
}

/// 上游客户端的共享基础配置:连接/读取超时 + 连接池空闲回收。
///
/// 账号指定的代理按 got/chat 各缓存一个客户端，同一代理可被多个账号复用。
fn base_builder(timeout: Duration, transport: Transport) -> reqwest::ClientBuilder {
    let builder = Client::builder()
        .connect_timeout(timeout)
        .read_timeout(timeout)
        .pool_idle_timeout(UPSTREAM_POOL_IDLE_TIMEOUT);
    match transport {
        // chat:与 undici fetch 一致,ALPN 全量协商,服务端选 h2 即 h2。
        Transport::ChatFetch => builder,
        // got 系:真实客户端无 ALPN 扩展、纯 HTTP/1.1,锁定 http1。
        Transport::Got => builder.http1_only(),
    }
}

/// got 管道直连客户端(HTTP/1.1-only,ClientHello 无 ALPN 扩展,对齐真实
/// 客户端的 got 实例)。显式 `no_proxy`:直连必须是真直连,
/// 不能被 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` 等环境变量悄悄接管。
pub fn direct_client(timeout: Duration) -> Client {
    base_builder(timeout, Transport::Got)
        .no_proxy()
        .build()
        .expect("failed to build HTTP client")
}

/// chat(undici fetch 管道)直连客户端:h2 能力版。
pub fn direct_chat_client(timeout: Duration) -> Client {
    base_builder(timeout, Transport::ChatFetch)
        .no_proxy()
        .build()
        .expect("failed to build HTTP chat client")
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyInput {
    #[serde(rename = "type")]
    pub kind: String,
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub user_name: String,
    #[serde(default)]
    pub password: String,
}

impl ProxyInput {
    pub(crate) fn validated(mut self) -> Result<Self, GatewayError> {
        self.host = self.host.trim().to_owned();
        if !matches!(self.kind.as_str(), "http" | "https" | "socks5")
            || self.port == 0
            || self.host.is_empty()
            || self.host.contains(['/', '@', '?', '#'])
        {
            return Err(GatewayError::BadRequest(
                "代理类型、HOST 或 PORT 无效".into(),
            ));
        }
        self.url()?;
        Ok(self)
    }

    fn url(&self) -> Result<reqwest::Url, GatewayError> {
        let mut url = reqwest::Url::parse(&format!("{}://localhost", self.kind))
            .map_err(|_| GatewayError::BadRequest("代理类型无效".into()))?;
        url.set_host(Some(&self.host))
            .map_err(|_| GatewayError::BadRequest("HOST 无效".into()))?;
        url.set_port(Some(self.port))
            .map_err(|_| GatewayError::BadRequest("PORT 无效".into()))?;
        Ok(url)
    }

    fn client(&self, timeout: Duration, transport: Transport) -> Result<Client, GatewayError> {
        let mut proxy = reqwest::Proxy::all(self.url()?)
            .map_err(|_| GatewayError::BadRequest("代理配置无效".into()))?;
        if !self.user_name.is_empty() || !self.password.is_empty() {
            // SOCKS credentials must be encoded in the URL; basic_auth is HTTP-only.
            if self.kind == "socks5" {
                let mut url = self.url()?;
                url.set_username(&self.user_name)
                    .map_err(|_| GatewayError::BadRequest("USER_NAME 无效".into()))?;
                url.set_password(Some(&self.password))
                    .map_err(|_| GatewayError::BadRequest("PASSWORD 无效".into()))?;
                proxy = reqwest::Proxy::all(url)
                    .map_err(|_| GatewayError::BadRequest("代理配置无效".into()))?;
            } else {
                proxy = proxy.basic_auth(&self.user_name, &self.password);
            }
        }
        base_builder(timeout, transport)
            .no_proxy()
            .proxy(proxy)
            .build()
            .map_err(|_| GatewayError::BadRequest("代理客户端构造失败".into()))
    }
}
