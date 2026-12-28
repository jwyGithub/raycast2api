//! 连接池、代理配置校验和出口查询。

use std::time::Duration;

/// 上游连接池空闲回收时间。reqwest 默认 90s,偏长:边缘/NAT 常在更早时
/// 悄悄关掉空闲连接,复用到死连接会报 "connection closed before message
/// completed"。取短一点,宁可多建几次连接。
pub const UPSTREAM_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) const PROXY_VALIDATION_TIMEOUT: Duration = Duration::from_secs(20);
pub(super) const EXIT_QUERY_TIMEOUT_LIMIT: Duration = Duration::from_secs(10);
