//! 账号调度、额度刷新和文件缓存策略。

use std::time::Duration;

/// 限额账号冷却缺省时长(秒):上游未给 `retry_after` 时使用。
pub const DEFAULT_COOLDOWN_SECS: u64 = 600;

/// 冷却时长下限(秒):防止上游异常值导致账号长时间不可用。
pub const MIN_COOLDOWN_SECS: u64 = 60;

/// 冷却时长上限(秒):封顶一天。
pub const MAX_COOLDOWN_SECS: u64 = 24 * 60 * 60;

/// 邮箱未确认的冷却时长:用户确认邮箱后,下次手动/定时刷新会恢复可用。
pub(super) const UNCONFIRMED_COOLDOWN_SECS: u64 = 24 * 60 * 60;

/// 定时刷新间隔(6 小时)。
pub const QUOTA_REFRESH_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// 缓存条目上限(行数)。每行约 150 字节,10 万行 ~15 MB,足够。
pub(super) const FILE_CACHE_MAX_ENTRIES: usize = 100_000;

/// 每 N 次 put 触发一次 LRU 裁剪(裁剪带全表扫描,不能每次都跑)。
pub(super) const FILE_CACHE_TRIM_INTERVAL: usize = 256;
