//! [`store`] 持久化账号与可用状态，[`service`] 处理账号管理操作。
//! [`dispatcher`] 负责选号、附件上传和重试，[`quota_refresh`] 与 [`token_renewal`]
//! 维护额度和凭据。上游客户端按选中的账号建立请求上下文。

mod constants;
pub mod dispatcher;
pub mod file_cache;
pub mod quota_refresh;
pub mod store;
pub mod token_renewal;
pub mod wire;

pub mod service;

/// 刷新后一个账号的可用性决策。
#[derive(Debug, Clone, PartialEq)]
pub enum AvailabilityDecision {
    /// 摘除,携带原因(额度耗尽)。
    MarkUnavailable(&'static str),
    /// 恢复可用(查询成功即证明 token 有效,且有余额)。
    MarkAvailable,
    /// 额度未知,不动当前状态。
    Keep,
}
