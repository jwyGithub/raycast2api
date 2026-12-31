//! [`build_router`] mounts inference and management [`handlers`]. The API layers
//! run authentication, request context and log capture in that order.
//! Login, session endpoints and the console fallback are registered separately.

pub mod compact;
mod constants;
pub mod handlers;
pub mod health;
mod image_generation;
pub mod middleware;
pub mod page;
pub mod pipeline;
pub mod session;
pub mod state;

use axum::Router;
use axum::http::Method;
use axum::routing::{get, post};
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

use self::handlers::{inference, management};
use self::state::SharedState;

/// Build the gateway router with all routes, auth, CORS, and tracing wired up.
pub fn build_router(state: SharedState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST])
        .allow_headers(Any)
        .max_age(constants::CORS_MAX_AGE);

    // 请求按鉴权、准入与上下文、日志采集的顺序进入处理器。
    let api = Router::new()
        .nest("/v1", management::routes().merge(inference::routes()))
        .route("/health", get(handlers::health::health))
        .route("/ready", get(handlers::health::ready))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            middleware::record_request,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            middleware::request_context,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            middleware::auth,
        ));

    api.route("/v1/login", post(management::login::login))
        .route("/v1/session", post(management::login::session))
        .route("/v1/logout", post(management::login::logout))
        .route(
            "/v1/{*path}",
            get(handlers::not_found).layer(axum::middleware::from_fn_with_state(
                state.clone(),
                middleware::auth::guard_unknown_route,
            )),
        )
        .layer(axum::middleware::from_fn(middleware::response_format))
        .layer(TraceLayer::new_for_http())
        .layer(cors)
        .with_state(state)
        // Added after the layers on purpose: console files stay outside auth,
        // CORS, and the JSON response wrapper.
        .fallback(page::serve)
}
