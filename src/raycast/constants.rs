//! 上游请求的超时、模型和资源限制。

use std::time::Duration;

/// 标题请求的固定模型。真客户端从服务端 `default_models` 拿辅助模型,
/// 失败时按内置降级表回退;两者在当前订阅下都落到 `gpt-6-luna`
/// (bundle 内置降级表 D3r:openai-gpt-5.5 系 → openai-gpt-6-luna)。
pub(crate) const TITLE_MODEL: &str = "gpt-6-luna";

pub(super) const TITLE_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const TITLE_BODY_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const GENERATED_IMAGE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const GENERATION_ERROR_PREVIEW_CHARS: usize = 300;
pub(super) const MAX_PEEK_BYTES: usize = 256 * 1024;

/// How many image attachments a request replays — the real client's default
/// (`rjt(e, 20)`), shrunk to `floor(limit/4)` when the upstream rejects an
/// oversized request with 413 (see the client's retry loop). The gateway keeps
/// the default; the 413 path is not implemented (the upstream has not produced
/// it for the gateway's shapes).
pub(super) const IMAGE_REPLAY_LIMIT: usize = 20;
