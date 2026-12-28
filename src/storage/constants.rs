//! Redis 默认连接参数与 SQLite 读写策略。

use std::time::Duration;

pub(super) const DEFAULT_REDIS_PORT: &str = "6379";
pub(super) const DEFAULT_REDIS_DB: &str = "0";
pub(super) const DEFAULT_REDIS_KEY_PREFIX: &str = "raycast2api";
pub(super) const REDIS_RETRIES: usize = 1;
pub(super) const REDIS_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub(super) const REDIS_RESPONSE_TIMEOUT: Duration = Duration::from_secs(3);

/// Best-effort cache operations give up after this long.
pub(super) const REDIS_CACHE_TIMEOUT: Duration = Duration::from_millis(100);

pub(super) const SQLITE_BUSY_TIMEOUT_MS: u64 = 5_000;
pub(super) const SQLITE_WAL_AUTOCHECKPOINT_PAGES: u32 = 512;
