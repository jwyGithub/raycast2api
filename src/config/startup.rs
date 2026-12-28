use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

use super::constants::{
    DEFAULT_ACCOUNTS_DB, DEFAULT_HOST, DEFAULT_PORT, DEFAULT_UPSTREAM_TIMEOUT_SECS,
};
use super::{MIN_DASHBOARD_SESSION_SECRET_BYTES, Settings};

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
            .unwrap_or_else(|| DEFAULT_ACCOUNTS_DB.to_string());

        let host = config.host.unwrap_or_else(|| DEFAULT_HOST.to_string());
        let port = config.port.unwrap_or(DEFAULT_PORT);

        let addr_string = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };

        let bind_addr: SocketAddr = addr_string
            .parse()
            .map_err(|e| format!("invalid HOST/PORT '{addr_string}': {e} (HOST must be an IP)"))?;

        let dashboard_password = non_empty(config.dashboard_password);
        let dashboard_session_secret = non_empty(config.dashboard_session_secret);
        if dashboard_password.is_some()
            && dashboard_session_secret
                .as_ref()
                .is_none_or(|secret| secret.len() < MIN_DASHBOARD_SESSION_SECRET_BYTES)
        {
            return Err(format!(
                "dashboard_session_secret must contain at least {MIN_DASHBOARD_SESSION_SECRET_BYTES} bytes when dashboard_password is set"
            ));
        }

        Ok(Self {
            raycast_signature_secret,
            api_key,
            dashboard_password,
            dashboard_session_secret,
            bind_addr,
            upstream_timeout_secs: config
                .upstream_timeout_secs
                .map_or(DEFAULT_UPSTREAM_TIMEOUT_SECS, std::num::NonZeroU64::get),
            accounts_db,
        })
    }
}

/// Treat an empty string in `config.json` the same as an absent key.
fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}

#[cfg(test)]
#[path = "../../tests/unit/config.rs"]
mod tests;
