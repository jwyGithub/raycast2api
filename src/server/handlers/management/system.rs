//! The console's system-settings page: the backend decides which items
//! exist, and a save takes effect at once and survives a restart.

use axum::{Json, extract::State};

use crate::{
    error::GatewayError,
    server::state::SharedState,
    settings::{self, Group, Update},
};

pub(super) async fn list(
    State(state): State<SharedState>,
) -> Result<Json<Vec<Group>>, GatewayError> {
    // 规则替换的规则只存在于保存的值里,所以页面描述要连同它一起生成。
    let saved = state.settings.overrides()?;
    Ok(Json(settings::groups(&state.config.get(), &saved)))
}

pub(super) async fn update(
    State(state): State<SharedState>,
    Json(params): Json<Update>,
) -> Result<Json<serde_json::Value>, GatewayError> {
    if params.is_empty() {
        return Err(GatewayError::BadRequest("没有需要保存的改动。".into()));
    }
    // 全局 API Key 在这个闭包里读取:它持有数据库锁执行,与创建托管 API Key
    // 的请求(同一把锁下比较全局 API Key)串行,两边不会各自拿旧值通过检查。
    state.settings.update(params, &state.config, |next| {
        settings::check_api_key(next, &state.config.get(), |key| {
            state.api_keys.contains(key)
        })
    })?;
    // The values include the signature secret and the global API key, so this
    // handler never logs them.
    crate::trace_info!("settings", "console settings updated");
    Ok(Json(serde_json::json!({ "updated": true })))
}
