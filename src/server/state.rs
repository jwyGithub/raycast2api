//! Shared application state passed to every handler.

use super::constants::{
    MAX_CONCURRENT_INFERENCES, MODELS_CACHE_TTL, MODELS_REDIS_TTL, MODELS_REFRESH_BACKOFF,
};

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use tokio::sync::{Mutex, RwLock};

use crate::account::dispatcher::AccountDispatcher;
use crate::account::store::AccountStore;
use crate::config::Settings;
use crate::error::GatewayError;
use crate::log::store::RequestLogStore;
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
    models_cache: RwLock<Option<ModelsCache>>,
    models_refresh: Mutex<()>,
    models_failed_at: Mutex<Option<Instant>>,
    /// The last Redis write of the model list failed, so the Redis copy may be
    /// older than L1 and must not overwrite it.
    models_redis_stale: AtomicBool,
}

struct ModelsCache {
    fetched_at: Instant,
    models: Vec<RaycastRawModel>,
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
            models_cache: RwLock::new(None),
            models_refresh: Mutex::new(()),
            models_failed_at: Mutex::new(None),
            models_redis_stale: AtomicBool::new(false),
        })
    }

    pub fn with_redis(mut self, redis: Option<RedisKv>) -> Self {
        self.compact = std::mem::take(&mut self.compact).with_redis(redis.clone());
        self.redis = redis;
        self
    }

    fn models_redis_key(&self) -> Option<(&RedisKv, String)> {
        self.redis.as_ref().map(|r| (r, r.key("models", "v1")))
    }

    /// Shared (L2) copy. Empty, undecodable, or possibly outdated copies count
    /// as a miss so a bad list can never be pinned for a day.
    async fn redis_models(&self) -> Option<Vec<RaycastRawModel>> {
        if self.models_redis_stale.load(Ordering::Relaxed) {
            return None;
        }
        let (redis, key) = self.models_redis_key()?;
        let bytes = redis.get(key).await?;
        match serde_json::from_slice::<Vec<RaycastRawModel>>(&bytes) {
            Ok(models) if !models.is_empty() => Some(models),
            Ok(_) => None,
            Err(error) => {
                crate::trace_warn!(
                    "models",
                    "ignoring undecodable model list in Redis: {}",
                    error
                );
                None
            }
        }
    }

    async fn store_redis_models(&self, models: &[RaycastRawModel]) {
        let Some((redis, key)) = self.models_redis_key() else {
            return;
        };
        if models.is_empty() {
            return;
        }
        let stored = match serde_json::to_vec(models) {
            Ok(bytes) => redis.set_ex(key, bytes, MODELS_REDIS_TTL).await,
            Err(error) => {
                crate::trace_warn!(
                    "models",
                    "failed to serialize model list for Redis: {}",
                    error
                );
                false
            }
        };
        self.models_redis_stale.store(!stored, Ordering::Relaxed);
        if !stored {
            crate::trace_warn!("models", "failed to cache model list in Redis");
        }
    }

    /// Return the model list: the in-process copy while fresh, else the shared
    /// Redis copy (1 day), else upstream. Upstream failures fall back to the
    /// last known list and back off for 30s; backoff skips Redis entirely.
    pub async fn models(&self) -> Result<Vec<RaycastRawModel>, GatewayError> {
        if let Some(cache) = self.models_cache.read().await.as_ref()
            && cache.fetched_at.elapsed() < MODELS_CACHE_TTL
        {
            return Ok(cache.models.clone());
        }

        let _refresh = self.models_refresh.lock().await;
        if let Some(cache) = self.models_cache.read().await.as_ref()
            && cache.fetched_at.elapsed() < MODELS_CACHE_TTL
        {
            return Ok(cache.models.clone());
        }
        if self
            .models_failed_at
            .lock()
            .await
            .is_some_and(|at| at.elapsed() < MODELS_REFRESH_BACKOFF)
        {
            if let Some(cache) = self.models_cache.read().await.as_ref() {
                return Ok(cache.models.clone());
            }
            return Err(GatewayError::Upstream {
                status: 503,
                message: "model registry refresh temporarily unavailable".into(),
            });
        }
        if let Some(models) = self.redis_models().await {
            *self.models_cache.write().await = Some(ModelsCache {
                fetched_at: Instant::now(),
                models: models.clone(),
            });
            return Ok(models);
        }
        match self.dispatcher.fetch_models().await {
            Ok(models) => {
                self.cache_models(&models).await;
                Ok(models)
            }
            Err(err) => {
                *self.models_failed_at.lock().await = Some(Instant::now());
                if let Some(cache) = self.models_cache.read().await.as_ref() {
                    crate::trace_warn!("models", "using stale model cache: {}", err);
                    return Ok(cache.models.clone());
                }
                Err(err)
            }
        }
    }

    /// Console-triggered refresh: always asks upstream, ignoring both caches and
    /// the failure backoff. A failed or empty fetch keeps the current cache and
    /// is reported to the caller instead of falling back to it.
    pub async fn refresh_models(&self) -> Result<usize, GatewayError> {
        let _refresh = self.models_refresh.lock().await;
        let models = self.dispatcher.fetch_models().await?;
        if models.is_empty() {
            return Err(GatewayError::Upstream {
                status: 502,
                message: "upstream returned an empty model list".into(),
            });
        }
        self.cache_models(&models).await;
        Ok(models.len())
    }

    /// Store a freshly fetched list in both cache layers. Callers hold `models_refresh`.
    async fn cache_models(&self, models: &[RaycastRawModel]) {
        *self.models_failed_at.lock().await = None;
        *self.models_cache.write().await = Some(ModelsCache {
            fetched_at: Instant::now(),
            models: models.to_vec(),
        });
        self.store_redis_models(models).await;
    }

    /// 仅测试:让进程内模型缓存过期,迫使下一次读取走 Redis / 上游。
    #[cfg(test)]
    pub(crate) fn expire_models_l1(&mut self) {
        if let Some(cache) = self.models_cache.get_mut() {
            cache.fetched_at = Instant::now() - MODELS_CACHE_TTL;
        }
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
