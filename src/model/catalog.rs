//! 模型目录先读本地，再读 Redis，仅在两者均未命中时请求上游。

use std::time::Instant;
use tokio::sync::{Mutex, RwLock};

use super::constants::{MODELS_CACHE_TTL, MODELS_REDIS_TTL, MODELS_REFRESH_BACKOFF};
use crate::error::GatewayError;
use crate::raycast::wire::RaycastRawModel;
use crate::storage::redis_store::RedisKv;

#[derive(Default)]
pub(crate) struct ModelCatalog {
    cache: RwLock<Option<CachedModels>>,
    refresh: Mutex<RefreshState>,
}

struct CachedModels {
    fetched_at: Instant,
    models: Vec<RaycastRawModel>,
}

#[derive(Default)]
struct RefreshState {
    failed_at: Option<Instant>,
    // Redis 写入失败后，旧副本不能覆盖本地的新目录。
    redis_stale: bool,
}

impl ModelCatalog {
    async fn fresh(&self) -> Option<Vec<RaycastRawModel>> {
        self.cache
            .read()
            .await
            .as_ref()
            .filter(|c| c.fetched_at.elapsed() < MODELS_CACHE_TTL)
            .map(|c| c.models.clone())
    }

    pub(crate) async fn models(
        &self,
        redis: Option<&RedisKv>,
        fetch: impl Future<Output = Result<Vec<RaycastRawModel>, GatewayError>>,
    ) -> Result<Vec<RaycastRawModel>, GatewayError> {
        if let Some(models) = self.fresh().await {
            return Ok(models);
        }
        let mut refresh = self.refresh.lock().await;
        if let Some(models) = self.fresh().await {
            return Ok(models);
        }
        if refresh
            .failed_at
            .is_some_and(|at| at.elapsed() < MODELS_REFRESH_BACKOFF)
        {
            if let Some(cache) = self.cache.read().await.as_ref() {
                return Ok(cache.models.clone());
            }
            return Err(GatewayError::Upstream {
                status: 503,
                message: "model registry refresh temporarily unavailable".into(),
            });
        }
        if !refresh.redis_stale
            && let Some(redis) = redis
            && let Some(models) = read_redis(redis).await
        {
            self.cache_local(&models).await;
            return Ok(models);
        }
        match fetch.await {
            Ok(models) => {
                self.cache_upstream(&mut refresh, redis, &models).await;
                Ok(models)
            }
            Err(err) => {
                refresh.failed_at = Some(Instant::now());
                if let Some(cache) = self.cache.read().await.as_ref() {
                    crate::trace_warn!("models", "using stale model cache: {}", err);
                    return Ok(cache.models.clone());
                }
                Err(err)
            }
        }
    }

    pub(crate) async fn refresh(
        &self,
        redis: Option<&RedisKv>,
        fetch: impl Future<Output = Result<Vec<RaycastRawModel>, GatewayError>>,
    ) -> Result<usize, GatewayError> {
        let mut refresh = self.refresh.lock().await;
        let models = fetch.await?;
        self.cache_upstream(&mut refresh, redis, &models).await;
        Ok(models.len())
    }

    async fn cache_local(&self, models: &[RaycastRawModel]) {
        *self.cache.write().await = Some(CachedModels {
            fetched_at: Instant::now(),
            models: models.to_vec(),
        });
    }

    async fn cache_upstream(
        &self,
        refresh: &mut RefreshState,
        redis: Option<&RedisKv>,
        models: &[RaycastRawModel],
    ) {
        self.cache_local(models).await;
        refresh.failed_at = None;
        let Some(redis) = redis else {
            return;
        };
        // 写入期间请求也可能被取消，只有确认写入成功后才重新信任 Redis。
        refresh.redis_stale = true;
        let bytes = match serde_json::to_vec(models) {
            Ok(bytes) => bytes,
            Err(error) => {
                crate::trace_warn!(
                    "models",
                    "failed to serialize model list for Redis: {}",
                    error
                );
                return;
            }
        };
        if redis
            .set_ex(redis.key("models", "v1"), bytes, MODELS_REDIS_TTL)
            .await
        {
            refresh.redis_stale = false;
        } else {
            crate::trace_warn!("models", "failed to cache model list in Redis");
        }
    }

    #[cfg(test)]
    pub(crate) fn seed(&mut self, models: Vec<RaycastRawModel>) {
        *self.cache.get_mut() = Some(CachedModels {
            fetched_at: Instant::now(),
            models,
        });
    }

    #[cfg(test)]
    pub(crate) fn expire(&mut self) {
        if let Some(cache) = self.cache.get_mut() {
            cache.fetched_at = Instant::now() - MODELS_CACHE_TTL;
        }
    }
}

async fn read_redis(redis: &RedisKv) -> Option<Vec<RaycastRawModel>> {
    let bytes = redis.get(redis.key("models", "v1")).await?;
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
