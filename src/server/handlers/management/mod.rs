//! Console routes for accounts, API keys, proxies, models, filters, logs,
//! statistics, images and the generation workbench. [`crate::server::build_router`]
//! mounts [`login`] separately from the protected routes.

pub mod accounts;
mod api_keys;
mod filter;
pub mod imagegen;
pub mod login;
pub mod logs;
pub mod models;
mod proxies;
pub mod statistics;
pub mod vision;

use axum::{
    Router,
    routing::{get, post},
};

use crate::server::state::SharedState;

/// Routes under `/v1` that require a console session or the global API key.
pub(in crate::server) fn routes() -> Router<SharedState> {
    Router::new()
        .route("/proxies/list", post(proxies::list))
        .route("/proxies/create", post(proxies::create))
        .route("/proxies/update", post(proxies::update))
        .route("/proxies/delete", post(proxies::delete))
        .route("/proxies/test", post(proxies::test))
        .route("/proxies/test-config", post(proxies::test_config))
        .route("/proxies/exit-details", post(proxies::exit_details))
        .route("/accounts/settings", post(accounts::settings))
        .route("/accounts/list", post(accounts::list))
        .route("/accounts/detail", post(accounts::detail))
        .route("/accounts/create", post(accounts::create))
        .route("/accounts/delete", post(accounts::delete))
        .route("/accounts/restore", post(accounts::restore))
        .route("/accounts/export", get(accounts::export))
        .route("/accounts/refresh", post(accounts::refresh))
        .route("/api-keys/list", post(api_keys::list))
        .route("/api-keys/create", post(api_keys::create))
        .route("/api-keys/update", post(api_keys::update))
        .route("/api-keys/model-options", post(api_keys::model_options))
        .route("/api-keys/update-models", post(api_keys::update_models))
        .route("/api-keys/reset-usage", post(api_keys::reset_usage))
        .route("/api-keys/delete", post(api_keys::delete))
        .route("/logs/list", post(logs::list))
        .route("/logs/detail", post(logs::detail))
        .route("/models/list", post(models::list))
        .route("/models/refresh", post(models::refresh))
        .route("/models/alias/list", post(models::list_aliases))
        .route("/models/alias/create", post(models::create_alias))
        .route("/models/alias/delete", post(models::delete_alias))
        .route("/filter/list", post(filter::list))
        .route("/filter/preview", post(filter::preview))
        .route("/filter/import", post(filter::import))
        .route("/filter/export", post(filter::export))
        .route("/filter/create", post(filter::create))
        .route("/filter/update", post(filter::update))
        .route("/filter/delete", post(filter::delete))
        .route("/filter/reorder", post(filter::reorder))
        .route("/statistics/list", post(statistics::list))
        .route("/statistics/detail", post(statistics::detail))
        .route("/vision/list", post(vision::list))
        .route("/vision/detail", post(vision::detail))
        .route("/vision/images/{hash}", get(vision::image))
        .route("/vision/delete", post(vision::delete))
        .route("/images/endpoints", post(imagegen::endpoints))
        .route(
            "/images/workbench/generations",
            // 与推理路由对齐:不设请求体大小上限(最多 10 张 × 5MB base64 ≈ 67MB),
            // 由前端和 handler 的张数/格式校验约束。
            post(imagegen::run).layer(axum::extract::DefaultBodyLimit::disable()),
        )
}
