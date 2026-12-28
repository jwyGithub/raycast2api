//! 出口地区探测的并发限制、超时和缓存策略。

use std::time::Duration;

// 免费 IP-API 仅提供 HTTP，地区探测和代理出口查询共用此地址。
pub(crate) const IP_API_JSON_URL: &str = "http://ip-api.com/json";
pub(super) const MAX_PROBES: usize = 4;

pub(super) const EGRESS_CACHE_TTL: Duration = Duration::from_secs(10 * 60);

/// 探测失败后的负缓存时长:期间不再重试,直接走兜底。
pub(super) const PROBE_FAILURE_TTL: Duration = Duration::from_secs(60);

/// 单次探测超时(请求路径上,必须小)。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// 保留以秒为单位的公开接口。
pub const PROBE_TIMEOUT_SECS: u64 = PROBE_TIMEOUT.as_secs();
