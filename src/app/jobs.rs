//! 后台维护任务，具体操作由日志和账号模块实现。

use super::constants::LOG_CLEANUP_INTERVAL;

use std::sync::Arc;

use raycast2api::account::{quota_refresh, store::AccountStore};
use raycast2api::log::store::RequestLogStore;
use raycast2api::raycast::client::RaycastClient;
use raycast2api::server::state::SharedState;
use tokio::task::JoinSet;

pub(super) fn start(state: &SharedState, client: RaycastClient) -> JoinSet<()> {
    let mut jobs = JoinSet::new();
    jobs.spawn(cleanup_logs(state.log.clone()));
    jobs.spawn(refresh_quotas(state.accounts.clone(), client));
    jobs
}

async fn cleanup_logs(request_log: Arc<RequestLogStore>) {
    let mut interval = tokio::time::interval(LOG_CLEANUP_INTERVAL);
    // 跳过首次立即触发的 tick，等待完整周期再清理。
    interval.tick().await;
    loop {
        interval.tick().await;
        let log = request_log.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || log.cleanup_expired()).await {
            raycast2api::trace_warn!("log-store", "log maintenance failed: {}", error);
        }
    }
}

async fn refresh_quotas(accounts: Arc<AccountStore>, client: RaycastClient) {
    loop {
        tokio::time::sleep(quota_refresh::REFRESH_INTERVAL).await;
        quota_refresh::refresh_all(&accounts, &client).await;
    }
}
