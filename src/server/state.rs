//! Shared application state passed to every handler.

use super::constants::MAX_CONCURRENT_INFERENCES;
use std::sync::Arc;

use crate::account::dispatcher::AccountDispatcher;
use crate::account::store::AccountStore;
use crate::config::Settings;
use crate::error::GatewayError;
use crate::log::store::RequestLogStore;
use crate::model::catalog::ModelCatalog;
use crate::model::store::ModelAliasStore;
use crate::raycast::client::RaycastClient;
use crate::raycast::wire::RaycastRawModel;
use crate::storage::redis_store::RedisKv;

use super::compact::CompactCache;
use super::health::BackendHealth;

/// Reference-counted handle to the shared state (axum `State`).
pub type SharedState = Arc<AppState>;

pub struct AppState {
    pub settings: Arc<Settings>,
    /// 出口地区解析器:请求体的 locale / `<user-preferences>` 来源。
    pub regions: Arc<crate::geo::EgressResolver>,
    /// Redis 句柄(会话撤销使用);compact 缓存持有它的另一份克隆。
    pub redis: Option<RedisKv>,
    /// 账号调度 + 上游传输(`dispatcher.client` 是纯传输层)。
    pub dispatcher: AccountDispatcher,
    pub health: BackendHealth,
    pub inference_slots: std::sync::Arc<tokio::sync::Semaphore>,
    /// 账号池(账号 CRUD 接口与刷新触发使用)。
    pub accounts: Arc<AccountStore>,
    pub proxies: Arc<crate::proxies::store::ProxyStore>,
    /// 请求日志存储(推理请求三体采集写入)。
    pub log: Arc<RequestLogStore>,
    /// 模型别名(控制台维护,请求路径读内存缓存)。
    pub aliases: ModelAliasStore,
    pub(crate) filters: crate::filter::FilterStore,
    pub(crate) api_keys: Arc<crate::key::ApiKeyStore>,
    pub statistics: Arc<crate::statistics::store::StatisticsStore>,
    /// Vision 日志(识图/生图图片记录),文件与元数据双写。
    pub vision: Arc<crate::vision::VisionStore>,
    /// auto-compact 的摘要 / 实测 token 缓存(本地 L1 + 可选 Redis L2)。
    pub compact: CompactCache,
    /// 仅测试:直接操作底层 SQLite(建触发器、重载 store)。
    #[cfg(test)]
    pub(crate) db: crate::storage::db::Db,
    catalog: ModelCatalog,
}

/// 构造 `AppState` 所需的依赖，调用方使用同一个 `Db` 创建各 store。
pub struct AppDeps {
    pub settings: Arc<Settings>,
    pub client: RaycastClient,
    pub accounts: Arc<AccountStore>,
    pub log: Arc<RequestLogStore>,
    pub statistics: Arc<crate::statistics::store::StatisticsStore>,
    /// 与上面各 store 共用的 SQLite 连接,用于创建别名与 API Key store。
    pub db: crate::storage::db::Db,
    /// 出口地区解析器（请求体 locale/user-preferences 的来源）。
    pub regions: Arc<crate::geo::EgressResolver>,
    /// Vision 日志 store(图片文件目录 + 元数据表)。
    pub vision: Arc<crate::vision::VisionStore>,
}

impl AppState {
    pub fn new(deps: AppDeps) -> Result<Self, String> {
        let AppDeps {
            settings,
            client,
            accounts,
            log,
            statistics,
            db,
            regions,
            vision,
        } = deps;
        let proxies = Arc::new(crate::proxies::store::ProxyStore::new(db.clone())?);
        let mut client = client;
        client.proxy_store = Some(proxies.clone());
        let aliases = ModelAliasStore::new(db.clone());
        let filters = crate::filter::FilterStore::new(db.clone())?;
        let api_keys = Arc::new(crate::key::ApiKeyStore::new(db.clone(), &settings.api_key)?);
        let dispatcher = AccountDispatcher::new(accounts.clone(), client)
            .with_log(log.clone())
            .with_regions(regions.clone())
            .with_vision(vision.clone())
            .with_file_cache(std::sync::Arc::new(
                crate::account::file_cache::FileIdCache::new(db.clone())?,
            ));
        Ok(Self {
            statistics,
            vision,
            settings,
            regions,
            redis: None,
            dispatcher,
            health: BackendHealth::default(),
            inference_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(
                MAX_CONCURRENT_INFERENCES,
            )),
            accounts,
            proxies,
            log,
            aliases,
            filters,
            api_keys,
            compact: CompactCache::default(),
            #[cfg(test)]
            db,
            catalog: ModelCatalog::default(),
        })
    }

    pub fn with_redis(mut self, redis: Option<RedisKv>) -> Self {
        self.compact = std::mem::take(&mut self.compact).with_redis(redis.clone());
        self.redis = redis;
        self
    }

    /// 优先使用目录缓存，过期时由同一进程内的读取请求共享一次刷新。
    pub async fn models(&self) -> Result<Vec<RaycastRawModel>, GatewayError> {
        self.catalog
            .models(self.redis.as_ref(), self.dispatcher.fetch_models())
            .await
    }

    /// 控制台手动刷新直接请求上游，失败时保留旧目录并返回错误。
    pub async fn refresh_models(&self) -> Result<usize, GatewayError> {
        self.catalog
            .refresh(self.redis.as_ref(), self.dispatcher.fetch_models())
            .await
    }

    #[cfg(test)]
    pub(crate) fn expire_models_l1(&mut self) {
        self.catalog.expire();
    }

    /// Apply a console-managed model alias (exact match, one hop) to a
    /// client-facing model id. Every lookup into the upstream model list must
    /// go through this so aliases behave the same everywhere.
    pub fn apply_model_override(&self, requested_id: &str) -> String {
        self.aliases
            .resolve(requested_id)
            .unwrap_or_else(|| requested_id.to_owned())
    }

    /// Resolve an OpenAI-facing model id to its catalog entry,
    /// applying the console-managed model aliases first, then looking up
    /// the upstream model list. Unknown models are rejected before inference.
    pub async fn resolve_model(&self, requested_id: &str) -> Result<RaycastRawModel, GatewayError> {
        let client_id = requested_id;
        let requested_id = self.apply_model_override(requested_id);
        self.models()
            .await?
            .into_iter()
            .find(|model| model.id == requested_id)
            .ok_or_else(|| crate::key::model_not_found(client_id))
    }
}

#[cfg(test)]
#[path = "../../tests/support/state.rs"]
mod test_support;
#[cfg(test)]
pub(crate) use test_support::{compact_test_state, test_regions};

#[cfg(test)]
#[path = "../../tests/unit/server/state.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/server/model_cache_redis.rs"]
mod redis_tests;
