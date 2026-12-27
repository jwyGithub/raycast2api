//! Everything that has to be in place before the gateway can build its state.
//!
//! Startup is one straight line, and each step reports its own failure:
//!
//! 1. Read the configuration from the environment.
//! 2. Open the SQLite file.
//! 3. Connect to Redis. The console keeps its sessions there, so a configured
//!    console password without Redis is a configuration error.
//!
//! None of these steps starts a task, so a failure leaves nothing running. The
//! result is [`Bootstrap`], which [`super::run`] hands on to
//! [`super::state::build`].

use std::sync::Arc;

use crate::config::{self, RuntimeConfigHandle, StartupConfig};
use crate::storage::db::Db;
use crate::storage::redis_store::{self, RedisKv};

/// What reading the environment and opening the connections produced.
pub struct Bootstrap {
    /// Where the server listens and where the SQLite file is.
    pub startup: StartupConfig,
    /// The configuration in effect. The console-managed values are still at
    /// their built-in defaults here; [`super::state::build`] applies what the
    /// console has saved once the settings store exists.
    pub config: Arc<RuntimeConfigHandle>,
    /// The shared SQLite connection every store is built on.
    pub db: Db,
    /// The Redis connection, when `REDIS_HOST` is configured.
    pub redis: Option<RedisKv>,
}

/// Read the configuration, open the database and connect to Redis.
pub async fn bootstrap() -> Result<Bootstrap, String> {
    // 每个错误各自说明出了什么问题,这里不再追加"请设置 DASHBOARD_PASSWORD":
    // 端口或地址写错时,那句提示只会把人引向错误的方向。
    let (startup, runtime) =
        config::from_env().map_err(|err| format!("configuration error: {err}"))?;

    let db = Db::open(&startup.accounts_db).map_err(|e| format!("accounts db error: {e}"))?;

    // The text from `connect_from_env` already says whether the settings are
    // invalid or the server could not be reached; "configuration" here would
    // send an operator looking at environment variables when Redis is down.
    let redis = redis_store::connect_from_env()
        .await
        .map_err(|error| format!("Redis error: {error}"))?;
    // 控制台的登录会话只存在 Redis 里:配置了密码却没有 Redis,就没有人能登录。
    if runtime.dashboard_password.is_some() && redis.is_none() {
        return Err("REDIS_HOST is required when DASHBOARD_PASSWORD is configured".into());
    }

    Ok(Bootstrap {
        startup,
        config: Arc::new(RuntimeConfigHandle::new(runtime)),
        db,
        redis,
    })
}
