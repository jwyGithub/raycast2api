//! 托管 API Key 的生成参数、校验边界和默认并发数。

pub(super) const MAX_NAME_CHARS: usize = 64;
pub(super) const MIN_CUSTOM_KEY_CHARS: usize = 16;
pub(super) const MAX_CUSTOM_KEY_CHARS: usize = 128;
pub(super) const GENERATED_KEY_BYTES: usize = 32;
pub(super) const DEFAULT_CONCURRENCY_LIMIT: u32 = 10;

// The console uses four-digit years in its fixed UTC+8 calendar.
pub(super) const MAX_VALIDITY_TIMESTAMP: i64 = 253_402_271_999;
