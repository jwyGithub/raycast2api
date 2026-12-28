//! HTTP 服务限额、会话及缓存策略。

use std::time::Duration;

pub(super) const CORS_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) const MAX_CONCURRENT_INFERENCES: usize = 64;

pub(super) const COOKIE_NAME: &str = "r2a_dashboard";

pub const SESSION_TTL_SECS: u64 = 24 * 60 * 60;

/// How long to wait between upstream re-checks while the backend looks down.
pub(super) const READINESS_CHECK_INTERVAL_MS: u64 = 30_000;

/// In-process (L1) freshness of the model list; bounds Redis round-trips.
pub(super) const MODELS_CACHE_TTL: Duration = Duration::from_secs(300);

/// Shared Redis (L2) lifetime of the model list. Delete the key to force a refresh.
pub(super) const MODELS_REDIS_TTL: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) const MODELS_REFRESH_BACKOFF: Duration = Duration::from_secs(30);

/// 单次工作台请求最多允许携带的参考图张数(与前端 `MAX_REFERENCE_COUNT` 对齐,
/// 也低于 `IMAGE_REPLAY_LIMIT = 20`,避免静默触发回放降级)。
pub(super) const MAX_REFERENCE_IMAGES: usize = 10;

pub(super) const IMAGE_ERROR_PREVIEW_CHARS: usize = 1_000;
