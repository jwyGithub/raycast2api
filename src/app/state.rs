//! Build the shared application state on the connections startup opened.
//!
//! Stores are created in two places, both on the one SQLite connection. This
//! module creates the account, statistics, request-log and vision stores;
//! [`AppState::new`] creates the other five, among them the two whose types
//! can only be reached from inside the crate. The tests assemble their state
//! through the same [`AppState::new`], so what they get has the same parts as
//! what startup gets.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::account::store::AccountStore;
use crate::config::StartupConfig;
use crate::geo::EgressResolver;
use crate::log::store::RequestLogStore;
use crate::raycast::client::RaycastClient;
use crate::server::state::{AppDeps, AppState};
use crate::statistics::store::StatisticsStore;
use crate::vision::VisionStore;

use super::bootstrap::Bootstrap;

/// Create every store and assemble the state the handlers share.
///
/// Each store reports its own failure, prefixed here with the startup step
/// it belongs to. The settings the console has saved are applied as part of
/// [`AppState::new`], before the managed API keys are loaded.
pub fn build(boot: Bootstrap) -> Result<AppState, String> {
    let Bootstrap {
        startup,
        config,
        db,
        redis,
    } = boot;

    let accounts = Arc::new(AccountStore::new(db.clone()));
    let statistics = Arc::new(StatisticsStore::new(db.clone()));
    let log = Arc::new(RequestLogStore::new(db.clone()));
    let vision = Arc::new(VisionStore::new(db.clone(), vision_dir(&startup))?);

    let client = RaycastClient::new(config.clone(), statistics.clone());
    // 出口地区解析器:纯自动,不提供配置。direct 账号按运行环境(本机身份
    // 兜底),代理账号按该账号出口实测;结果按出口缓存,失败负缓存。
    let regions = Arc::new(EgressResolver::new(
        crate::geo::probe_client(),
        crate::geo::machine_region(),
    ));

    // Each store reports its own failure; this says which startup step it
    // belongs to, so that "could not load managed API keys" is not read as
    // a request-time error.
    let state = AppState::new(AppDeps {
        config,
        client,
        accounts,
        log,
        statistics,
        db,
        regions,
        vision,
    })
    .map_err(|error| format!("application state error: {error}"))?
    .with_redis(redis);
    // 上一次运行没有正常退出时,统计里会留下"进行中"的记录:它们不会再
    // 更新,在这里标记为中断。
    state
        .statistics
        .interrupt_unfinished()
        .map_err(|error| format!("failed to recover unfinished statistics: {error}"))?;
    Ok(state)
}

/// Where the vision log keeps its image files: a `vision` directory next to
/// the SQLite file (`store/store.db` → `store/vision/`), so that everything
/// a deployment needs to back up is under one parent.
///
/// A database path with no directory part (`store.db`) gets a `vision`
/// directory in the working directory.
fn vision_dir(startup: &StartupConfig) -> PathBuf {
    Path::new(&startup.accounts_db)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.join("vision"))
        .unwrap_or_else(|| PathBuf::from("vision"))
}

#[cfg(test)]
#[path = "../../tests/unit/app/state.rs"]
mod tests;
