//! 分页默认值、压缩摘要标记与附件处理限制。

use std::time::Duration;

pub(super) const DEFAULT_PAGE: u32 = 1;
pub(super) const DEFAULT_PAGE_SIZE: u32 = 10;
pub(super) const MAX_PAGE_SIZE: u32 = 100;

/// 压缩历史与识别回放消息共用的摘要前缀。
pub(crate) const SUMMARY_PREFIX: &str = "Another language model started to solve this problem and produced a summary of its thinking process. You also have access to the state of the tools that were used by that language model. Use this to build on the work that has already been done and avoid duplicating work. Here is the summary produced by the other language model, use the information in this summary to assist with your own analysis:";

/// Media types the Raycast upstream accepts on vision-capable models
/// (`abilities.vision.formats`, reverse-engineered from the client bundle).
pub const VISION_FORMATS: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// Hard cap for a single fetched remote image (16 MiB body limit already
/// bounds inline base64; remote fetches need their own bound).
pub(crate) const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

pub(super) const IMAGE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
