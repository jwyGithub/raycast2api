//! 发往 Raycast 的 HTTP 客户端构造:两条出站管道的划分、共享的基础配置、
//! 直连客户端。
//!
//! 账号代理的存储与测速见 [`super::proxies`],它用这里的 `base_builder`
//! 为每个代理构造一对客户端。

use reqwest::Client;
use std::time::Duration;

/// 上游连接池空闲回收时间。reqwest 默认 90s,偏长:边缘/NAT 常在更早时
/// 悄悄关掉空闲连接,复用到死连接会报 "connection closed before message
/// completed"。取短一些,宁可多建几次连接。
pub(crate) const UPSTREAM_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(20);

/// 真实客户端的两条出站 HTTP 管道(逆向 `backend/index.mjs` + 内嵌 Node 实测,
/// 2026-11-23;详见 doc/raycast-tls-fingerprint-2026-11-22.md §4.2)。
///
/// 两条管道的 **HTTP 版本差异(h2 vs HTTP/1.1)是传输层/代理构建关注点**,
/// `base_builder` 按它分叉 ALPN 行为;UA/请求头语义只是管道的派生属性。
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
/// 账号指定的代理按 got/chat 各缓存一个客户端,同一代理可被多个账号复用。
pub(super) fn base_builder(timeout: Duration, transport: Transport) -> reqwest::ClientBuilder {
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
pub(crate) fn direct_client() -> Client {
    direct_base_builder(Transport::Got)
        .no_proxy()
        .build()
        .expect("failed to build HTTP client")
}

/// chat(undici fetch 管道)直连客户端:h2 能力版。
pub(crate) fn direct_chat_client() -> Client {
    direct_base_builder(Transport::ChatFetch)
        .no_proxy()
        .build()
        .expect("failed to build HTTP chat client")
}

/// 直连客户端的连接超时。reqwest 的连接超时只能在构造客户端时设置,而
/// 直连客户端在启动时构造一次、之后不再重建,所以这里是一个固定值,不随
/// 控制台的上游超时变化。它只管"建立连接"这一步;响应头、流空闲等其余
/// 阶段的超时由每个请求自己带着当前的上游超时(见 `client.rs` 与
/// `transport.rs` 里的 `tokio::time::timeout`)。
///
/// 取上游超时的内置默认值:控制台没有改过超时时,建立连接的上限与其余
/// 阶段相同。控制台把超时调小后,建立连接仍最多允许这么久。
const DIRECT_CONNECT_TIMEOUT: Duration =
    Duration::from_secs(crate::config::DEFAULT_UPSTREAM_TIMEOUT_SECS);

/// 上游**直连**客户端的共享基础配置。
///
/// 与 [`base_builder`] 的区别是这里不设读取超时:直连客户端不随上游超时
/// 重建,读取阶段的超时全部由请求自己设置。账号代理的客户端仍然用
/// [`base_builder`],它们按超时值缓存。
fn direct_base_builder(transport: Transport) -> reqwest::ClientBuilder {
    let builder = Client::builder()
        .connect_timeout(DIRECT_CONNECT_TIMEOUT)
        .pool_idle_timeout(UPSTREAM_POOL_IDLE_TIMEOUT);
    match transport {
        Transport::ChatFetch => builder,
        Transport::Got => builder.http1_only(),
    }
}
