//! 模型目录的缓存和刷新策略。

use std::time::Duration;

/// In-process (L1) freshness of the model list; bounds Redis round-trips.
pub(super) const MODELS_CACHE_TTL: Duration = Duration::from_secs(300);

/// Shared Redis (L2) lifetime of the model list. Delete the key to force a refresh.
pub(super) const MODELS_REDIS_TTL: Duration = Duration::from_secs(24 * 60 * 60);
pub(super) const MODELS_REFRESH_BACKOFF: Duration = Duration::from_secs(30);
