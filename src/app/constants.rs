//! 应用入口与后台任务调度。

use std::time::Duration;

pub(super) const CONFIG_FILE_NAME: &str = "config.json";
pub(super) const LOG_CLEANUP_INTERVAL: Duration = Duration::from_secs(60 * 60);
