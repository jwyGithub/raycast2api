//! 请求日志保留、写入队列和控制台展示策略。

pub const RETENTION_SECS: i64 = 7 * 24 * 60 * 60;

pub(super) const CLEANUP_BATCH_SIZE: usize = 128;
pub(super) const INLINE_LIMIT: usize = 16 * 1024;

pub(super) const QUEUE_MAX_WRITES: u64 = 256;
pub(super) const QUEUE_MAX_BYTES: usize = 32 * 1024 * 1024;

pub(super) const BATCH_WRITES: usize = 16;
// 大正文有自己的事务，不能放进批量事务。
pub(super) const BATCH_BYTES: usize = INLINE_LIMIT;

/// 同类 delta 攒行的上限(字符):攒到这个长度强制刷一行,防止单条日志
/// 无限膨胀(一条思考块可能上万字符)。
pub(super) const DELTA_FLUSH_CHARS: usize = 4000;

/// 单条日志里超长字段的截断上限(字符)。
pub(super) const FIELD_MAX_CHARS: usize = 64;

/// 后台任务(request_id 为 `-`)的统一模块标签,便于一眼区分非请求日志。
pub const BACKGROUND_REQUEST_ID: &str = "-";
