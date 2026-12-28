//! 分页默认值与附件处理限制。

use std::time::Duration;

pub(super) const DEFAULT_PAGE: u32 = 1;
pub(super) const DEFAULT_PAGE_SIZE: u32 = 10;
pub(super) const MAX_PAGE_SIZE: u32 = 100;

/// Media types the Raycast upstream accepts on vision-capable models
/// (`abilities.vision.formats`, reverse-engineered from the client bundle).
pub const VISION_FORMATS: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// Hard cap for a single fetched remote image (16 MiB body limit already
/// bounds inline base64; remote fetches need their own bound).
pub(crate) const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

pub(super) const IMAGE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30);
