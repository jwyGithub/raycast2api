use std::net::SocketAddr;

/// Runtime configuration, loaded once at startup via [`Settings::from_path`].
#[derive(Clone, Debug)]
pub struct Settings {
    /// Signing secret for `X-Raycast-Signature-v2` (required, no built-in default).
    pub raycast_signature_secret: String,
    /// Required global gateway API key.
    pub api_key: String,
    /// Console login password. When absent, dashboard login is disabled.
    pub dashboard_password: Option<String>,
    /// Signs dashboard session cookies independently of the gateway API key.
    pub dashboard_session_secret: Option<String>,
    /// Address the HTTP server binds to (IPv4 or IPv6).
    pub bind_addr: SocketAddr,
    /// SQLite 账号库路径(账号表与后续模块共用)。
    pub accounts_db: String,
    /// 上游超时秒数(config.json 的同名键,缺省 20)。运行时统一通过
    /// [`Settings::upstream_timeout`] 取 `Duration`,不要直接换算。
    pub upstream_timeout_secs: u64,
}

impl Settings {
    /// 上游超时(连接、响应头、首个 payload、流空闲、OAuth 共用这一个值)。
    pub fn upstream_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.upstream_timeout_secs)
    }
}
