//! 配置文件默认值与校验约束。

pub(super) const DEFAULT_HOST: &str = "127.0.0.1";
pub(super) const DEFAULT_PORT: u16 = 8787;
pub(super) const DEFAULT_ACCOUNTS_DB: &str = "store/store.db";
pub(super) const DEFAULT_UPSTREAM_TIMEOUT_SECS: u64 = 20;

pub(crate) const MIN_DASHBOARD_SESSION_SECRET_BYTES: usize = 32;
