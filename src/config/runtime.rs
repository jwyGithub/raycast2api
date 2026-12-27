//! Runtime configuration: the settings a request path may read.
//!
//! It has two kinds of field, kept together because every reader reaches them
//! the same way (a snapshot from [`RuntimeConfigHandle`]):
//!
//! * **Console credentials** — `dashboard_password` and
//!   `dashboard_session_secret`. They come from the environment, are fixed for
//!   the life of the process, and are never empty-checked anywhere else.
//! * **Console-managed values** — the global API key, the Raycast signing
//!   secret, the upstream timeout and the request-body replacement rules. They
//!   are set on the console's system-settings page, stored in the database (see
//!   the internal `settings` module) and swapped in at runtime through
//!   [`RuntimeConfigHandle`]. Until an operator sets them they are empty, or at the
//!   built-in default.
//!
//! Where the server listens and where the database file lives are startup
//! parameters instead: see [`super::startup`].
//!
//! The only module this one refers to is `crate::error`, for
//! [`RuntimeConfig::require_signature_secret`]; the message lives here so
//! that every caller reports an unset secret the same way.

use std::sync::{Arc, RwLock};

#[cfg(test)]
use super::startup::ReadEnv;
use super::startup::{StartupValues, non_empty};
use crate::error::GatewayError;

/// What a caller is told when the Raycast signing secret has not been set on
/// the console yet.
pub(crate) const SIGNATURE_SECRET_UNSET: &str =
    "尚未设置 Raycast 签名密钥，请在控制台的「系统设置」中填写后再试。";

/// The configuration in effect right now.
///
/// Start from [`RuntimeConfig::default`] when building one by hand:
/// `RuntimeConfig { api_key: "…".into(), ..Default::default() }`.
///
/// # Values set here do not always survive
///
/// The console-managed fields (`api_key`, `raycast_signature_secret`,
/// `upstream_timeout_secs`, `body_rules`) are replaced as a whole when the
/// console saves a setting. They are also replaced when the application state
/// is built on a database that already holds saved settings: startup applies
/// what is stored before anything else reads the configuration. So a value
/// assigned to one of these fields directly — for example by a test — is in
/// effect only while the `settings` table is empty, and only until the
/// console next saves anything.
///
/// The console credentials are not affected: nothing replaces them.
#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// Console login password. When absent, dashboard login is disabled.
    pub dashboard_password: Option<String>,
    /// Signs dashboard session cookies independently of the gateway API key.
    pub dashboard_session_secret: Option<String>,
    /// Global gateway API key. Managed on the console's system-settings page;
    /// empty until an operator sets it, in which case it authenticates nobody.
    pub api_key: String,
    /// Signing secret for `X-Raycast-Signature-v2`. Managed on the console's
    /// system-settings page; empty until an operator sets it, in which case
    /// no request is sent upstream.
    pub raycast_signature_secret: String,
    /// 上游超时秒数(控制台系统设置页管理,未设置时为 20)。运行时统一通过
    /// [`RuntimeConfig::upstream_timeout`] 取 `Duration`,不要直接换算。
    pub upstream_timeout_secs: u64,
    /// 发往 Raycast 之前对请求体做的文本替换,每条是 [请求体内容, 替换内容],按顺序
    /// 生效:请求体内容为空的规则不生效,替换内容为空表示删除命中的内容。由控制台
    /// 系统设置页的"规则替换"管理(默认没有任何规则),执行见
    /// `crate::raycast::body_rules`。
    pub body_rules: Vec<[String; 2]>,
}

/// 上游超时的内置默认值(秒);控制台没有保存过这一项时使用。
pub const DEFAULT_UPSTREAM_TIMEOUT_SECS: u64 = 20;

impl RuntimeConfig {
    /// 上游超时(连接、响应头、首个 payload、流空闲、OAuth 共用这一个值)。
    pub fn upstream_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.upstream_timeout_secs)
    }
}

impl Default for RuntimeConfig {
    /// The configuration before anyone sets anything on the console: the
    /// built-in upstream timeout, no API key, no signing secret, no rules,
    /// and no console credentials.
    ///
    /// This is written by hand rather than derived because a derived
    /// `Default` would give `upstream_timeout_secs` the value 0, which is not
    /// a valid timeout.
    fn default() -> Self {
        Self {
            dashboard_password: None,
            dashboard_session_secret: None,
            api_key: String::new(),
            raycast_signature_secret: String::new(),
            upstream_timeout_secs: DEFAULT_UPSTREAM_TIMEOUT_SECS,
            body_rules: Vec::new(),
        }
    }
}

impl RuntimeConfig {
    /// Validate the runtime configuration from startup values read from a
    /// variable source. For tests only: startup goes through
    /// [`crate::config::from_env`], which reads the variables once for both
    /// configurations.
    ///
    /// The listen address and the SQLite path are not looked at here; they
    /// belong to [`super::StartupConfig`], which validates the same values.
    #[cfg(test)]
    pub(super) fn from_env_with(read: ReadEnv<'_>) -> Result<Self, String> {
        Self::from_startup_values(&StartupValues::from_env_with(read)?)
    }

    /// Whether the Raycast signing secret has been set on the console.
    ///
    /// Without it no request is sent upstream: signing with an empty secret
    /// only earns a 403 and may get the account flagged.
    pub fn has_signature_secret(&self) -> bool {
        !self.raycast_signature_secret.is_empty()
    }

    /// Fail unless the Raycast signing secret has been set on the console.
    ///
    /// Every place that is about to send a request upstream calls this, so
    /// an unset secret is always reported the same way. The error is
    /// `NotConfigured`, not an account failure, so the background quota
    /// refresh does not take an account out of the pool because of it.
    pub fn require_signature_secret(&self) -> Result<(), GatewayError> {
        if self.has_signature_secret() {
            Ok(())
        } else {
            Err(GatewayError::NotConfigured(SIGNATURE_SECRET_UNSET.into()))
        }
    }

    /// Create the runtime configuration from startup values, validating the
    /// console credentials.
    ///
    /// The global API key and the signing secret start empty: they are set on
    /// the console's system-settings page. Until then the gateway still
    /// starts; inference requests are refused.
    pub(super) fn from_startup_values(config: &StartupValues) -> Result<Self, String> {
        let dashboard_password = non_empty(config.dashboard_password.clone());
        let dashboard_session_secret = non_empty(config.dashboard_session_secret.clone());
        if dashboard_password.is_some()
            && dashboard_session_secret
                .as_ref()
                .is_none_or(|secret| secret.len() < 32)
        {
            return Err("DASHBOARD_SESSION_SECRET must contain at least 32 bytes when DASHBOARD_PASSWORD is set".into());
        }
        Ok(Self {
            dashboard_password,
            dashboard_session_secret,
            ..Self::default()
        })
    }
}

/// Hot-swappable runtime configuration.
///
/// Readers take an `Arc<RuntimeConfig>` snapshot per use. A caller should take
/// one snapshot per request: separate `get()` calls can see different values
/// when the console saves a setting in between. Writers swap the complete
/// value, after which every new snapshot has the new configuration. All
/// clones of a [`RuntimeConfigHandle`] share it.
#[derive(Debug)]
pub struct RuntimeConfigHandle {
    current: RwLock<Arc<RuntimeConfig>>,
}

impl RuntimeConfigHandle {
    /// Publish `config` as the configuration in effect.
    pub fn new(config: RuntimeConfig) -> Self {
        Self {
            current: RwLock::new(Arc::new(config)),
        }
    }

    /// The configuration in effect right now.
    pub fn get(&self) -> Arc<RuntimeConfig> {
        self.current.read().unwrap().clone()
    }

    /// Replace the configuration in effect.
    pub fn replace(&self, config: RuntimeConfig) {
        *self.current.write().unwrap() = Arc::new(config);
    }

    /// Change the configuration in effect from the value that is current when
    /// this is called, and publish the result.
    ///
    /// Reading and writing are two steps, so two concurrent `update` calls
    /// can each start from the same value and the one that publishes last
    /// wins: the other's change is lost. A change that must not be lost has to
    /// be made under a lock the other writers also take, as the console's
    /// settings store does with the database lock: read with [`Self::get`]
    /// under that lock, then publish with [`Self::replace`].
    pub fn update(&self, change: impl FnOnce(&mut RuntimeConfig)) -> Arc<RuntimeConfig> {
        let mut config = (*self.get()).clone();
        change(&mut config);
        let config = Arc::new(config);
        *self.current.write().unwrap() = config.clone();
        config
    }
}

#[cfg(test)]
#[path = "../../tests/unit/config/runtime.rs"]
mod tests;
