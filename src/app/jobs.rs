//! Work that runs for as long as the gateway does.
//!
//! Each job is a plain function that spawns one task and returns at once, so
//! neither holds up startup. A job's task is never awaited: if it panics, that
//! job simply stops and the gateway keeps serving.

use std::sync::Arc;
use std::time::Duration;

use crate::account::quota_refresh::{self, REFRESH_INTERVAL};
use crate::account::store::AccountStore;
use crate::log::store::RequestLogStore;
use crate::raycast::client::RaycastClient;

/// Delete request logs that have passed their retention period, once an hour.
///
/// The first run is an hour from now, so that cleanup never competes with
/// startup.
pub fn spawn_log_cleanup(log: Arc<RequestLogStore>) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60 * 60));
        // `interval` fires immediately once; skip that tick.
        interval.tick().await;
        loop {
            interval.tick().await;
            let store = log.clone();
            // The cleanup itself cannot fail; the only error here is the
            // blocking task having panicked.
            if let Err(error) = tokio::task::spawn_blocking(move || store.cleanup_expired()).await {
                crate::trace_warn!("log-store", "log maintenance failed: {}", error);
            }
        }
    });
}

/// Refresh every account's quota, starting one refresh interval from now.
pub fn spawn_quota_refresh(accounts: Arc<AccountStore>, client: RaycastClient) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(REFRESH_INTERVAL).await;
            quota_refresh::refresh_all(&accounts, &client).await;
        }
    });
}
