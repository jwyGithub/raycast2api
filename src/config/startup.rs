//! Values that are fixed for the life of the process: where the HTTP server
//! listens and where the SQLite file lives.
//!
//! They come from the environment and are read exactly once, at startup.
//! Nothing else in the gateway changes them, which is why they are kept
//! apart from the console-managed [`RuntimeConfig`](super::RuntimeConfig).
//!
//! This file also holds the pieces shared by both configurations: reading
//! one environment variable, and [`StartupValues`], the unparsed values
//! that [`super::RuntimeConfig`] takes its console credentials from.
//!
//! | Variable | Default | Meaning |
//! | --- | --- | --- |
//! | `HOST` / `PORT` | `0.0.0.0` / `8787` | HTTP listen address. |
//! | `ACCOUNTS_DB` | `store/store.db` | Shared SQLite file. |
//! | `DASHBOARD_PASSWORD` | none | Console login password; unset disables console login. Read here, validated with the runtime configuration. |
//! | `DASHBOARD_SESSION_SECRET` | none | Signs console sessions; at least 32 bytes when a password is set. Read here, validated with the runtime configuration. |

use std::net::{IpAddr, SocketAddr};

/// Everything read from the environment, before validation. One pass yields
/// these values; [`StartupConfig::from_startup_values`] takes the listen
/// address and database path from them, and
/// `RuntimeConfig::from_startup_values` takes the console credentials.
#[derive(Clone, Debug, Default)]
pub(super) struct StartupValues {
    pub host: Option<String>,
    pub port: Option<u16>,
    /// 控制台登录密码;不属于启动配置,校验与生效见 `RuntimeConfig::from_startup_values`。
    pub dashboard_password: Option<String>,
    /// 给控制台会话签名用的密钥;同上。
    pub dashboard_session_secret: Option<String>,
    /// SQLite 存储库路径,默认 `store/store.db`。
    pub accounts_db: Option<String>,
}

/// How environment variables are read; `Ok(None)` means unset or empty.
pub(super) type ReadEnv<'a> = &'a dyn Fn(&str) -> Result<Option<String>, String>;

/// Read one environment variable; an unset or empty variable is `None`.
pub(super) fn read_env(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) => Ok(non_empty(Some(value))),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(format!("{name} must be valid UTF-8")),
    }
}

/// An empty variable means the same as an unset one.
pub(super) fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.is_empty())
}

impl StartupValues {
    /// Parse startup values from a variable source, so the rules can be
    /// tested without touching the process environment.
    pub(super) fn from_env_with(read: ReadEnv<'_>) -> Result<Self, String> {
        Ok(Self {
            host: read("HOST")?,
            // 端口 0 会让系统随机分配端口,而日志只打印配置里的地址,所以不接受。
            port: read("PORT")?
                .map(|value| {
                    value
                        .parse::<u16>()
                        .ok()
                        .filter(|port| *port > 0)
                        .ok_or_else(|| format!("PORT must be in 1..=65535, got '{value}'"))
                })
                .transpose()?,
            dashboard_password: read("DASHBOARD_PASSWORD")?,
            dashboard_session_secret: read("DASHBOARD_SESSION_SECRET")?,
            accounts_db: read("ACCOUNTS_DB")?,
        })
    }
}

/// Where the gateway listens and where it stores its data. Fixed for the life
/// of the process.
#[derive(Clone, Debug)]
pub struct StartupConfig {
    /// Primary address the HTTP server binds to (IPv4 or IPv6).
    pub bind_addr: SocketAddr,
    /// Dual-stack: secondary address for dual IPv4/IPv6 binding. `None` if single-stack.
    pub bind_addr_dual: Option<SocketAddr>,
    /// SQLite 账号库路径(账号表与后续模块共用)。
    pub accounts_db: String,
}

impl Default for StartupConfig {
    /// What the gateway uses when none of `HOST`, `PORT` and `ACCOUNTS_DB`
    /// is set: every interface, port 8787 with a second IPv6 listener, and
    /// `store/store.db`.
    fn default() -> Self {
        Self::from_startup_values(&StartupValues::default())
            .expect("the default startup values are valid")
    }
}

impl StartupConfig {
    /// Validate startup values read from a variable source. For tests only:
    /// startup goes through [`crate::config::from_env`], which reads the
    /// variables once for both configurations.
    #[cfg(test)]
    fn from_env_with(read: ReadEnv<'_>) -> Result<Self, String> {
        Self::from_startup_values(&StartupValues::from_env_with(read)?)
    }

    /// Create the startup configuration from startup values, validating the
    /// listen address.
    pub(super) fn from_startup_values(config: &StartupValues) -> Result<Self, String> {
        let host = config.host.clone().unwrap_or_else(|| "0.0.0.0".to_string());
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

        Ok(Self {
            bind_addr,
            bind_addr_dual,
            accounts_db: config
                .accounts_db
                .clone()
                .unwrap_or_else(|| "store/store.db".to_string()),
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/config/startup.rs"]
mod tests;
