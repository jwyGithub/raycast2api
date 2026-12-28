//! 上下文压缩阈值和本地缓存容量。

use std::time::Duration;

pub(super) const ESTIMATED_BYTES_PER_TOKEN: usize = 4;
pub(super) const TOKEN_CEILING_MULTIPLIER: u64 = 2;

/// Fraction of the model context window at which compaction triggers.
/// Codex: `auto_compact_token_limit = context_window * 9 / 10`.
pub(super) const AUTO_COMPACT_RATIO: f64 = 0.9;

/// Skip compaction entirely below this window size — small models on the list
/// would otherwise compact on nearly every turn.
pub(super) const MIN_COMPACT_WINDOW_TOKENS: u64 = 32_000;

/// Token budget for retained recent user messages (Codex:
/// `COMPACT_USER_MESSAGE_MAX_TOKENS`).
pub(super) const RETAINED_USER_MESSAGE_BUDGET: usize = 20_000;

/// Safety margin subtracted from the context threshold to leave room for
/// estimator error and the completion itself.
pub(super) const TRIGGER_MARGIN_TOKENS: u64 = 8_000;

/// How long a cached summary stays valid.
pub(super) const SUMMARY_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

pub(super) const USAGE_CACHE_TTL: Duration = Duration::from_secs(30 * 60);

pub(super) const USAGE_CACHE_CAPACITY: usize = 1_024;

pub(super) const MAX_SUMMARY_MODELS: usize = 32;
pub(super) const MAX_SUMMARIES_PER_MODEL: usize = 128;
