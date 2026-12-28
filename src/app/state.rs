//! 组装共享存储、上游客户端和 HTTP 服务状态。

use std::sync::Arc;

use raycast2api::config::Settings;
use raycast2api::raycast::client::RaycastClient;
use raycast2api::server::state::{AppDeps, AppState, SharedState};

pub(super) async fn build(settings: Arc<Settings>) -> Result<(SharedState, RaycastClient), String> {
    let db = raycast2api::storage::db::Db::open(&settings.accounts_db)
        .map_err(|e| format!("accounts db error: {e}"))?;
    let accounts = Arc::new(raycast2api::account::store::AccountStore::new(db.clone()));

    let statistics = Arc::new(raycast2api::statistics::store::StatisticsStore::new(
        db.clone(),
    ));
    let request_log = Arc::new(raycast2api::log::store::RequestLogStore::new(db.clone()));

    // Vision 日志:图片文件落在 accounts_db 同目录的 vision/ 下
    // (store/store.db → store/vision/)。
    let vision_dir = std::path::Path::new(&settings.accounts_db)
        .parent()
        .map(|parent| parent.join("vision"))
        .unwrap_or_else(|| std::path::PathBuf::from("vision"));
    let vision = Arc::new(
        raycast2api::vision::VisionStore::new(db.clone(), vision_dir)
            .map_err(|e| format!("vision store error: {e}"))?,
    );

    let client = RaycastClient::new(settings.clone(), statistics.clone());
    let redis = raycast2api::storage::redis_store::connect_from_env()
        .await
        .map_err(|error| format!("Redis configuration error: {error}"))?;
    if settings.dashboard_password.is_some() && redis.is_none() {
        return Err("REDIS_HOST is required when dashboard_password is configured".into());
    }
    // 出口地区解析器:纯自动,不提供配置。direct 账号按运行环境(本机
    // 身份兜底),代理账号按该账号出口实测，超时与缓存策略由 geo 管理。
    // 探测客户端用显式 no_proxy 的直连客户端——不能被 HTTP_PROXY 等环境
    // 变量悄悄接管,否则"直连探测"报告的是代理出口,恰是要防的交叉信号。
    let regions = Arc::new(raycast2api::geo::EgressResolver::new(
        raycast2api::proxies::direct_client(raycast2api::geo::PROBE_TIMEOUT),
        raycast2api::geo::machine_region(),
    ));
    let state = AppState::new(AppDeps {
        settings,
        client: client.clone(),
        accounts,
        log: request_log,
        statistics,
        db,
        regions,
        vision,
    })
    .map_err(|error| format!("application state initialization error: {error}"))?
    .with_redis(redis);
    let client = client.with_proxy_store(state.proxies.clone());
    Ok((Arc::new(state), client))
}
