//! 绑定上游探测目标，保留 ProxyStore 的公开测试入口。

use std::time::Duration;

use super::endpoints::{RAYCAST_API_URL, STREAM_USER_AGENT};
use crate::error::GatewayError;
use crate::geo::IP_API_JSON_URL;
use crate::proxies::probe::ProbeTarget;
use crate::proxies::store::{ProxyInput, ProxyProbeResult, ProxyStore, ProxyTestResult};

const TARGET: ProbeTarget<'static> = ProbeTarget {
    url: RAYCAST_API_URL,
    user_agent: STREAM_USER_AGENT,
    exit_url: IP_API_JSON_URL,
};

impl ProxyStore {
    /// 测试尚未保存的表单配置，仅发起网络请求，不访问数据库。
    pub async fn test_input(
        input: ProxyInput,
        timeout: Duration,
    ) -> Result<ProxyProbeResult, GatewayError> {
        TARGET.probe(&input.validated()?, "unsaved", timeout).await
    }

    /// 测试已保存的代理并按配置版本写回结果。
    pub async fn test(&self, id: &str, timeout: Duration) -> Result<ProxyTestResult, GatewayError> {
        self.test_url(id, timeout, TARGET).await
    }
}
