//! 上游错误中的账号状态判定。

use super::GatewayError;

impl GatewayError {
    /// Whether an upstream HTTP-level error means the *account* is unusable
    /// (flagged 403 / subscription missing 402) rather than a transient or
    /// request-specific failure. Superset of [`Self::is_account_flagged`]:
    /// 402 订阅缺失是账号自身问题,可以换号;403 风控标记疑似出口/设备级,
    /// 必须终止(见 [`Self::is_account_flagged`])。
    pub fn is_account_dead(&self) -> bool {
        self.is_account_flagged() || self.is_subscription_missing()
    }

    /// 订阅缺失:账号没有(或已失去)Raycast Pro,换号重试有意义。
    fn is_subscription_missing(&self) -> bool {
        let GatewayError::Upstream { status, message } = self else {
            return false;
        };
        *status == 402 || message.to_lowercase().contains("subscription is required")
    }

    /// 风控封禁(403 flagged / `account_unavailable`)。与 402 订阅缺失语义
    /// 不同:风控疑似出口/设备级标记,同一请求换号重试会把池内其余账号
    /// 逐个暴露给同一标记(2026-12-23 复盘:三号同秒被重试链烧光),调用方
    /// 应立即终止请求而不是轮换。与流内判定的 [`crate::raycast::wire::
    /// RaycastSseError::is_flagged`] 保持同一消息特征(大小写不敏感)。
    pub fn is_account_flagged(&self) -> bool {
        let GatewayError::Upstream { status, message } = self else {
            return false;
        };
        *status == 403
            && (message.contains("account_unavailable")
                || message.to_lowercase().contains("flagged for suspicious"))
    }
}
