//! src/account/quota_refresh.rs
//! 账号额度刷新:遍历账号调上游 /me + /ai/credits,结果入库并调整可用性。
//!
//! 用词约定:本模块管 **额度刷新**(quota refresh,查额度/决策可用性);
//! token 换新(renewal,oauth token 轮换)在 [`crate::account::token_renewal`]。
//!
//! 由 `app::jobs` 定时调用，启动后等待 [`REFRESH_INTERVAL`] 再执行首次刷新。
//! `POST /v1/accounts/refresh` 可手动刷新单个账号。

pub use super::constants::QUOTA_REFRESH_INTERVAL as REFRESH_INTERVAL;
use std::sync::Arc;

use crate::account::store::{AccountRow, AccountStore};
use crate::account::wire::AccountInfo;
use crate::error::GatewayError;
use crate::raycast::client::RaycastClient;

pub use super::AvailabilityDecision;

/// 纯决策:剩余额度 <= 0 摘除;> 0 恢复;未知保持。
///
/// 例外:非 Pro 号(`has_pro_features == false`)的 `/ai/credits` 恒为
/// `0.0`(试用额度按请求次数计,不走 credits),credits=0 是常态而非
/// 耗尽 —— 不能据此摘号,保持 `Keep` 交给冷却/试用到期逻辑处理。
/// `has_pro_features` 未知(`None`)时维持旧行为,按 credits 判定。
pub fn decide(info: &AccountInfo) -> AvailabilityDecision {
    if trial_expired(info) {
        return AvailabilityDecision::MarkUnavailable("试用已到期");
    }
    if info.has_pro_features == Some(false) {
        return AvailabilityDecision::Keep;
    }
    match info.remaining_credits {
        Some(remaining) if remaining <= 0.0 => AvailabilityDecision::MarkUnavailable("额度耗尽"),
        Some(_) => AvailabilityDecision::MarkAvailable,
        None => AvailabilityDecision::Keep,
    }
}

/// 试用号是否已过免费窗口:试用天数用尽(`trial_days_left <= 0`)视为
/// 不再提供额度。`None`(非试用或未知)不摘。
pub fn trial_expired(info: &AccountInfo) -> bool {
    matches!(info.trial_days_left, Some(days) if days <= 0)
}

/// 刷新所有已启用账号（含 token 不可用的账号）；每个账号使用自己的出口。
/// 单个账号失败只记日志，不影响其余。禁用账号仅支持手动刷新。
pub async fn refresh_all(store: &Arc<AccountStore>, client: &RaycastClient) {
    let accounts = match store.list_all() {
        Ok(accounts) => accounts,
        Err(err) => {
            crate::trace_error!("quota", "account refresh: list failed: {}", err);
            return;
        }
    };
    for account in accounts
        .iter()
        .filter(|account| account.use_status == "enable")
    {
        if let Err(err) = refresh_account(store, client, account).await {
            crate::trace_warn!(
                "quota",
                "account refresh: {} failed: {}",
                account.email,
                err
            );
        }
    }
    crate::trace_info!(
        "quota",
        "account refresh: {} accounts processed",
        accounts.len()
    );
}

/// 刷新指定账号,供管理接口调用。
pub async fn refresh_one(
    store: &Arc<AccountStore>,
    client: &RaycastClient,
    email: &str,
) -> Result<(), GatewayError> {
    let account = store
        .get(email)?
        .ok_or_else(|| GatewayError::NotFound(format!("no account with email {email}")))?;
    refresh_account(store, client, &account).await
}

async fn refresh_account(
    store: &Arc<AccountStore>,
    client: &RaycastClient,
    account: &AccountRow,
) -> Result<(), GatewayError> {
    let client = client.for_account(account)?;
    let email = &account.email;
    let mut result = fetch_info(&client, &account.access_token).await;
    if matches!(result, Ok(None)) {
        let token = match super::token_renewal::auto_renew(store, &client, account).await {
            Ok(token) => token,
            Err(err @ GatewayError::TokenInvalid { .. }) => {
                store.mark_unavailable(email, "token 失效，无法续期")?;
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        result = fetch_info(&client, &token).await;
    }
    match result {
        Ok(Some(info)) => store.update_info_with_availability(email, &info, decide(&info)),
        Ok(None) => {
            let reason = "token 自动刷新后仍失效 (401)";
            store.mark_unavailable(email, reason)?;
            Err(GatewayError::TokenInvalid {
                message: reason.into(),
            })
        }
        Err(err) => {
            record_refresh_error(store, email, &err)?;
            Err(err)
        }
    }
}

/// 明确的风控/订阅拒绝必须摘号;网络和其他上游错误保留原状态。
pub(super) fn record_refresh_error(
    store: &AccountStore,
    email: &str,
    err: &GatewayError,
) -> Result<(), GatewayError> {
    if err.is_account_dead() {
        store.mark_unavailable(email, &format!("账号不可用 ({err})"))?;
    }
    Ok(())
}

/// 拉一个账号的 me + credits(非 Pro 号再查 trial_status)。
/// `Ok(None)` = token 失效;`Err(_)` = 其他错误(已记日志)。
pub async fn fetch_info(
    client: &RaycastClient,
    token: &str,
) -> Result<Option<AccountInfo>, GatewayError> {
    let me = match client.fetch_me(token).await {
        Ok(me) => me,
        Err(GatewayError::TokenInvalid { .. }) => return Ok(None),
        Err(err) => {
            crate::trace_warn!("quota", "account refresh: /me failed: {}", err);
            return Err(err);
        }
    };
    let credits = match client.fetch_credits(token).await {
        Ok(credits) => credits,
        Err(GatewayError::TokenInvalid { .. }) => return Ok(None),
        Err(err) => {
            crate::trace_warn!("quota", "account refresh: /ai/credits failed: {}", err);
            return Err(err);
        }
    };
    let mut info = AccountInfo::from((me, credits));
    // 试用号限额:作为正式字段入库(Pro 号没有,保持 None)。
    // 404/其他错误按"未知"处理,不阻塞信息落库。
    if !info.has_pro_features.unwrap_or(false) {
        match client.fetch_trial_status(token).await {
            Ok(status) => {
                info.trial_requests_per_hour =
                    status.trial_limits.and_then(|l| l.ai_requests_per_hour);
            }
            Err(GatewayError::TokenInvalid { .. }) => return Ok(None),
            Err(err) if err.is_account_dead() => return Err(err),
            Err(GatewayError::Upstream { status, .. }) => {
                crate::trace_debug!(
                    "quota",
                    "account refresh: /me/trial_status returned {} (normal for non-trial accounts)",
                    status
                );
            }
            Err(err) => {
                crate::trace_debug!("quota", "account refresh: /me/trial_status failed: {}", err);
            }
        }
    }
    Ok(Some(info))
}

#[cfg(test)]
#[path = "../../tests/unit/account/quota_refresh.rs"]
mod tests;
