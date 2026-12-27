//! Shared application state passed to every handler.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, RwLock};

use crate::account::dispatcher::AccountDispatcher;
use crate::account::store::AccountStore;
use crate::config::RuntimeConfigHandle;
use crate::error::GatewayError;
use crate::log::store::RequestLogStore;
use crate::model::store::ModelAliasStore;
use crate::raycast::client::RaycastClient;
use crate::raycast::wire::RaycastRawModel;
use crate::settings::{self, SettingsStore};
use crate::storage::redis_store::RedisKv;

use super::compact::CompactCache;
use super::health::BackendHealth;

/// In-process (L1) freshness of the model list; bounds Redis round-trips.
const MODELS_CACHE_TTL: Duration = Duration::from_secs(300);
/// Shared Redis (L2) lifetime of the model list. Delete the key to force a refresh.
const MODELS_REDIS_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// Reference-counted handle to the shared state (axum `State`).
pub type SharedState = Arc<AppState>;

pub struct AppState {
    /// 运行时配置。控制台"系统设置"保存后会整体替换,读方每次取快照。
    pub config: Arc<RuntimeConfigHandle>,
    /// 控制台保存的设置值(SQLite 持久化)。保存后由它更新 `config`。
    pub(crate) settings: Arc<SettingsStore>,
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
    pub proxies: Arc<crate::raycast::proxies::ProxyStore>,
    /// 请求日志存储(推理请求三体采集写入)。
    pub log: Arc<RequestLogStore>,
    /// 模型别名(控制台维护,请求路径读内存缓存)。
    pub aliases: ModelAliasStore,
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

/// Apply the settings the console has saved to the configuration in effect.
///
/// This is the startup half of the console's system-settings page. The
/// console-managed values (global API key, signing secret, upstream timeout,
/// body rules) are first returned to their built-in defaults and then set from
/// the stored values, so once anything has been saved they are decided by the
/// database alone. A value put into [`crate::config::RuntimeConfig`] by other
/// means, such as a struct literal in a test, does not survive.
///
/// A stored value that no longer passes validation — the database was edited
/// by hand, or the rule became stricter — is skipped and logged, and the
/// field keeps the built-in default. The gateway still starts. To correct
/// the value, set `DASHBOARD_PASSWORD` and use the console's system-settings
/// page, or edit the `settings` table directly: without a console
/// password there is no way to log in and change it.
///
/// When nothing has ever been saved the configuration is left exactly as it
/// was passed in.
fn apply_saved_settings(
    stored: &SettingsStore,
    config: &RuntimeConfigHandle,
) -> Result<(), String> {
    let saved = stored
        .overrides()
        .map_err(|error| format!("console settings error: {error}"))?;
    if !saved.is_empty() {
        config.replace(settings::apply_saved(&config.get(), &saved));
    }
    Ok(())
}

/// 构造 `AppState` 所需的依赖。
///
/// 调用方(`app::run` 和测试)传入下面列出的 store。其余 store 由
/// [`AppState::new`] 用同一个 `db` 创建:系统设置和托管 API Key 这两个 store
/// 的类型只在 crate 内可见,调用方无法自己创建;代理、模型别名和文件 ID 缓存
/// 的类型虽然公开,也一并在那里创建。`app::run` 和测试走的是同一个入口,所以
/// 两者得到的 state 组成相同。
pub struct AppDeps {
    /// 运行时配置。
    ///
    /// 全局 API Key、签名密钥、上游超时和规则替换这四项,在 `settings` 表里
    /// 保存过任何值之后,完全由表里保存的值决定:这里通过 `RuntimeConfig`
    /// 直接填入的值被忽略,其余字段(控制台密码和会话密钥)不受影响。
    ///
    /// 写测试时要注意:新建的内存库里什么都没有,直接填入的值会生效;在同一个
    /// 库上调用过控制台的保存接口之后,再构造的 state 只认库里保存的值。
    pub config: Arc<RuntimeConfigHandle>,
    pub client: RaycastClient,
    pub accounts: Arc<AccountStore>,
    pub log: Arc<RequestLogStore>,
    pub statistics: Arc<crate::statistics::store::StatisticsStore>,
    /// 与上面各 store 共用的 SQLite 连接,用于创建其余 store;测试也通过
    /// `AppState::db` 使用它。
    pub db: crate::storage::db::Db,
    /// 出口地区解析器(请求体 locale/user-preferences 的来源);由 `app` 在启动时构造。
    pub regions: Arc<crate::geo::EgressResolver>,
    /// Vision 日志 store(图片文件目录 + 元数据表)。
    pub vision: Arc<crate::vision::VisionStore>,
}

impl AppState {
    /// Assemble the application state.
    ///
    /// The order matters in two places. The proxy store has to exist before
    /// the upstream client is given it, and the saved console settings have to
    /// be applied before the managed API keys are loaded, because a managed
    /// key must not equal the global API key that is in effect. That
    /// comparison is safe only because the console's settings store and the
    /// managed-key store both take the same SQLite lock when they write; see
    /// `SettingsStore::update` and `ApiKeyStore::create`.
    pub fn new(deps: AppDeps) -> Result<Self, String> {
        let AppDeps {
            config,
            client,
            accounts,
            log,
            statistics,
            db,
            regions,
            vision,
        } = deps;
        let proxies = Arc::new(crate::raycast::proxies::ProxyStore::new(db.clone())?);
        let settings = Arc::new(SettingsStore::new(db.clone())?);
        apply_saved_settings(&settings, &config)?;
        // 全局 API Key 和签名密钥还没有设置时服务照常启动:缺少它们只影响接口
        // (推理请求在鉴权中间件和 RaycastClient::send 被拒绝),不影响控制台登录和启动。
        let mut client = client;
        client.proxy_store = Some(proxies.clone());
        let aliases = ModelAliasStore::new(db.clone());
        let api_keys = Arc::new(crate::key::ApiKeyStore::new(
            db.clone(),
            &config.get().api_key,
        )?);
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
            config,
            regions,
            redis: None,
            dispatcher,
            health: BackendHealth::default(),
            inference_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(64)),
            accounts,
            proxies,
            log,
            aliases,
            api_keys,
            settings,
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
            .is_some_and(|at| at.elapsed() < Duration::from_secs(30))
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
                *self.models_failed_at.lock().await = None;
                *self.models_cache.write().await = Some(ModelsCache {
                    fetched_at: Instant::now(),
                    models: models.clone(),
                });
                self.store_redis_models(&models).await;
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
