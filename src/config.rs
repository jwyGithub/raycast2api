//! Runtime gateway settings loaded from config.json.

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};

// Public paths used by existing library callers.
pub use crate::account::dispatcher::{DEFAULT_COOLDOWN_SECS, MAX_COOLDOWN_SECS, MIN_COOLDOWN_SECS};
pub use crate::proxies::UPSTREAM_POOL_IDLE_TIMEOUT;
pub use crate::raycast::endpoints::*;

/// JSON configuration file structure.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct ConfigFile {
    pub host: Option<String>,
    pub port: Option<u16>,
    pub api_key: Option<String>,
    pub dashboard_password: Option<String>,
    pub dashboard_session_secret: Option<String>,
    pub raycast_signature_secret: Option<String>,
    /// SQLite 存储库路径,默认 `store/store.db`。
    pub accounts_db: Option<String>,
    /// 上游超时（秒），必须大于零，默认 20。
    pub upstream_timeout_secs: Option<std::num::NonZeroU64>,
}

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
    /// Primary address the HTTP server binds to (IPv4 or IPv6).
    pub bind_addr: SocketAddr,
    /// Dual-stack: secondary address for dual IPv4/IPv6 binding. `None` if single-stack.
    pub bind_addr_dual: Option<SocketAddr>,
    /// SQLite 账号库路径(账号表与后续模块共用)。
    pub accounts_db: String,
    /// 上游超时秒数(config.json 的同名键,缺省 20)。运行时统一通过
    /// [`Settings::upstream_timeout`] 取 `Duration`,不要直接换算。
    pub upstream_timeout_secs: u64,
}

impl Settings {
    /// Read and validate the JSON configuration file at `path`.
    pub fn from_path(path: &std::path::Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "config.json not found (copy config.example.json to config.json)".to_string()
            } else {
                format!("failed to read config.json: {e}")
            }
        })?;
        Self::from_config_file(
            serde_json::from_str(&content).map_err(|e| format!("invalid config.json: {e}"))?,
        )
    }

    /// 上游超时(连接、响应头、首个 payload、流空闲、OAuth 共用这一个值)。
    pub fn upstream_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.upstream_timeout_secs)
    }

    /// Create Settings from a parsed ConfigFile.
    fn from_config_file(config: ConfigFile) -> Result<Self, String> {
        let raycast_signature_secret = non_empty(config.raycast_signature_secret)
            .ok_or_else(|| "missing raycast_signature_secret in config.json".to_string())?;
        let api_key = non_empty(config.api_key)
            .filter(|key| key.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or_else(|| {
                "api_key in config.json is required and must use visible ASCII without whitespace"
                    .to_string()
            })?;

        let accounts_db = config
            .accounts_db
            .unwrap_or_else(|| "store/store.db".to_string());

        let host = config.host.unwrap_or_else(|| "0.0.0.0".to_string());
        let port = config.port.unwrap_or(8787);

        // Parse primary address
        let addr_string = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };

        let bind_addr: SocketAddr = addr_string
            .parse()
            .map_err(|e| format!("invalid HOST/PORT '{addr_string}': {e} (HOST must be an IP)"))?;

        // Dual-stack binding: if primary is IPv4 "0.0.0.0", also bind to IPv6 "[::]"
        let bind_addr_dual = if bind_addr.ip() == IpAddr::from([0, 0, 0, 0]) {
            Some(SocketAddr::new(
                IpAddr::from([0, 0, 0, 0, 0, 0, 0, 0]),
                port,
            ))
        } else {
            None
        };

        let dashboard_password = non_empty(config.dashboard_password);
        let dashboard_session_secret = non_empty(config.dashboard_session_secret);
        if dashboard_password.is_some()
            && dashboard_session_secret
                .as_ref()
                .is_none_or(|secret| secret.len() < 32)
        {
            return Err("dashboard_session_secret must contain at least 32 bytes when dashboard_password is set".into());
        }

        Ok(Self {
            raycast_signature_secret,
            api_key,
            dashboard_password,
            dashboard_session_secret,
            bind_addr,
            bind_addr_dual,
            upstream_timeout_secs: config
                .upstream_timeout_secs
                .map_or(20, std::num::NonZeroU64::get),
            accounts_db,
        })
    }
}

/// Treat an empty string in `config.json` the same as an absent key.
fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}

#[cfg(test)]
#[path = "../tests/unit/config.rs"]
mod tests;
