use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::DefaultBodyLimit;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::account::store::AccountStore;
use crate::config::Settings;
use crate::log::store::RequestLogStore;
use crate::raycast::client::RaycastClient;
use crate::server::state::AppState;
use crate::storage::db::Db;

use super::*;

async fn echo_size(Json(body): Json<Value>) -> Json<Value> {
    Json(json!({"payload_len": body["payload"].as_str().unwrap().len()}))
}

#[test]
fn bearer_fingerprint_and_forwarded_header_ignored() {
    let mut request = Request::builder()
        .header("authorization", "Bearer abcdefghijklmnop")
        .header("x-api-key", "ignored-key")
        .header("x-forwarded-for", "192.0.2.99, 198.51.100.7, 10.0.0.2")
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo("10.0.0.1:1234".parse::<SocketAddr>().unwrap()));
    let direct = request_context(&request);
    assert_eq!(direct.request_ip.as_deref(), Some("10.0.0.1"));
    assert_eq!(direct.api_key_masked.as_deref(), Some("abcd****mnop"));
    assert_eq!(direct.api_key.as_deref(), Some("abcdefghijklmnop"));
    request
        .headers_mut()
        .insert("x-forwarded-for", "spoofed".parse().unwrap());
    request.headers_mut().remove("authorization");
    request
        .headers_mut()
        .insert("x-api-key", "tiny".parse().unwrap());
    let invalid = request_context(&request);
    assert_eq!(invalid.request_ip.as_deref(), Some("10.0.0.1"));
    assert_eq!(invalid.api_key_masked.as_deref(), Some("****"));
}

#[tokio::test]
async fn admission_permit_lives_until_response_body_is_dropped() {
    let state = crate::server::state::compact_test_state();
    let app = Router::new()
        .route("/v1/responses", post(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            request_logging,
        ));
    let request = || {
        Request::builder()
            .method("POST")
            .uri("/v1/responses")
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(state.inference_slots.available_permits(), 63);
    drop(response);
    assert_eq!(state.inference_slots.available_permits(), 64);
    let permits = state
        .inference_slots
        .clone()
        .acquire_many_owned(64)
        .await
        .unwrap();
    assert_eq!(
        app.oneshot(request()).await.unwrap().status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    drop(permits);
}

#[tokio::test]
async fn inference_body_below_limit_is_fully_captured_and_reaches_handler() {
    let db = Db::open(":memory:").unwrap();
    let accounts = Arc::new(AccountStore::new(db.clone()));
    let statistics = Arc::new(crate::statistics::store::StatisticsStore::new(db.clone()));
    let log = Arc::new(RequestLogStore::new(db.clone()));
    let settings = Arc::new(Settings {
        raycast_signature_secret: "secret".into(),
        api_key: "test-key".into(),
        dashboard_password: None,
        dashboard_session_secret: None,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        bind_addr_dual: None,
        upstream_timeout_secs: 20,
        accounts_db: ":memory:".into(),
    });
    let client = RaycastClient::new(settings.clone(), statistics.clone());
    let vision = Arc::new(
        crate::vision::VisionStore::new(
            db.clone(),
            std::env::temp_dir().join(format!("r2a-vision-rl-{}", std::process::id())),
        )
        .unwrap(),
    );
    let state = Arc::new(
        AppState::new(crate::server::state::AppDeps {
            settings,
            client,
            accounts,
            log: log.clone(),
            statistics,
            db,
            regions: crate::server::state::test_regions(),
            vision,
        })
        .unwrap(),
    );
    let app = Router::new()
        .route("/v1/chat/completions", post(echo_size))
        .layer(DefaultBodyLimit::disable())
        .layer(axum::middleware::from_fn_with_state(state, request_logging));
    let body_size = 3 * 1024 * 1024;
    let body = format!("{{\"payload\":\"{}\"}}", "x".repeat(body_size));
    let body = body.into_bytes();
    let split = body_size / 2;
    let request = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from_stream(futures_util::stream::iter([
            Ok::<_, axum::Error>(Bytes::from(body[..split].to_vec())),
            Ok(Bytes::from(body[split..].to_vec())),
        ])))
        .unwrap();

    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let response = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&response).unwrap()["payload_len"],
        body_size
    );

    let page = log.list((1, 1), None, None).unwrap();
    let detail = log.detail(&page.items[0].request_id).unwrap();
    // 存储走 to_string_pretty 重序列化,字节数与原始 body 不同;验证内容完整即可。
    let inbound: Value =
        serde_json::from_str(&detail.inbound_json.expect("large body should be logged")).unwrap();
    assert_eq!(inbound["payload"].as_str().unwrap().len(), body_size);
}

#[tokio::test]
async fn large_workbench_bodies_are_not_rejected_with_413() {
    // 生图工作台与推理路由一致不设请求体大小上限(DefaultBodyLimit::disable()),
    // 超过 axum 默认 2 MiB 限制的带图请求体应正常进入 handler 而不是返回 413。
    let state = crate::server::state::compact_test_state();
    let app = crate::server::build_router(state.clone());
    let prompt = "a".repeat(3 * 1024 * 1024);
    let body = serde_json::json!({
        "endpoint": "invalid-endpoint",
        "prompt": prompt,
    });
    let response = app
        .oneshot(
            Request::post("/v1/images/workbench/generations")
                .header("content-type", "application/json")
                .header("x-api-key", "test-key")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    // 超过 2 MiB 但成功解析进 handler,因无有效模型/端点返回 400(或 503),绝非 413。
    assert_ne!(response.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    let rows = state.log.list((1, 10), None, None).unwrap();
    let row = rows
        .items
        .iter()
        .find(|r| r.path.as_deref() == Some("/v1/images/workbench/generations"))
        .unwrap();
    let detail = state.log.detail(&row.request_id).unwrap();
    assert!(detail.inbound_json.is_some());
}
