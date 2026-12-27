//! Dashboard sessions and independent API-key authentication contracts.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use raycast2api::account::store::AccountStore;
use raycast2api::config::{RuntimeConfig, RuntimeConfigHandle};
use raycast2api::log::store::RequestLogStore;
use raycast2api::raycast::client::RaycastClient;
use raycast2api::server::{build_router, state::AppState};
use raycast2api::storage::db::Db;
use serde_json::{Value, json};
use tower::ServiceExt;

fn test_vision_store(db: &Db) -> Arc<raycast2api::vision::VisionStore> {
    Arc::new(
        raycast2api::vision::VisionStore::new(
            db.clone(),
            std::env::temp_dir().join(format!("r2a-vision-dash-{}", std::process::id())),
        )
        .unwrap(),
    )
}

fn state(password: Option<&str>, api_key: Option<&str>) -> AppState {
    state_on(Db::open(":memory:").unwrap(), password, api_key)
}

/// Build the application on a specific database, so a test can restart it
/// against the data an earlier instance saved.
fn try_state_on(db: Db, password: Option<&str>, api_key: Option<&str>) -> Result<AppState, String> {
    let accounts = Arc::new(AccountStore::new(db.clone()));
    let statistics = Arc::new(raycast2api::statistics::store::StatisticsStore::new(
        db.clone(),
    ));
    let log = Arc::new(RequestLogStore::new(db.clone()));
    let config = Arc::new(RuntimeConfigHandle::new(RuntimeConfig {
        raycast_signature_secret: "secret".into(),
        api_key: api_key.unwrap_or("fixture-global-key").into(),
        dashboard_password: password.map(str::to_owned),
        dashboard_session_secret: Some("s".repeat(32)),
        ..Default::default()
    }));
    let client = RaycastClient::new(config.clone(), statistics.clone());
    let vision = test_vision_store(&db);
    AppState::new(raycast2api::server::state::AppDeps {
        config,
        client,
        accounts,
        log,
        statistics,
        db,
        regions: Arc::new(raycast2api::geo::EgressResolver::new(
            reqwest::Client::new(),
            raycast2api::geo::machine_region(),
        )),
        vision,
    })
}

fn state_on(db: Db, password: Option<&str>, api_key: Option<&str>) -> AppState {
    try_state_on(db, password, api_key).unwrap()
}

fn app(password: Option<&str>, api_key: Option<&str>) -> axum::Router {
    router(state(password, api_key))
}

fn router(state: AppState) -> axum::Router {
    build_router(Arc::new(state))
}

/// 系统设置页的数据:每个配置项的 `(key, 当前值)`。请求失败时为空。
async fn system_values(app: &axum::Router, key: &str) -> (StatusCode, Vec<(String, String)>) {
    let (status, body) = call(
        app,
        "/v1/system/list",
        json!({}),
        Some(("authorization", key)),
    )
    .await;
    let values = body["data"][0]["group_items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    (
                        item["item_key"].as_str().unwrap().to_owned(),
                        item["item_value"].as_str().unwrap().to_owned(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    (status, values)
}

async fn save_system(
    app: &axum::Router,
    key: &str,
    values: serde_json::Value,
) -> (StatusCode, Value) {
    call(
        app,
        "/v1/system/update",
        json!({ "values": values }),
        Some(("authorization", key)),
    )
    .await
}

async fn call(
    app: &axum::Router,
    path: &str,
    body: Value,
    header: Option<(&str, &str)>,
) -> (StatusCode, Value) {
    let (status, _, body) = send(app, path, body, &header.into_iter().collect::<Vec<_>>()).await;
    (status, body)
}

async fn send(
    app: &axum::Router,
    path: &str,
    body: Value,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    if path == "/v1/login" && status.is_success() {
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
#[ignore = "requires redis-server on PATH; starts a private Unix-socket instance"]
async fn redis_session_lifecycle_and_authentication_boundaries() {
    use redis::AsyncCommands;
    use std::process::{Child, Command, Stdio};

    struct RedisServer(Child, std::path::PathBuf);
    impl Drop for RedisServer {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            let _ = std::fs::remove_file(&self.1);
        }
    }
    let socket = std::env::temp_dir().join(format!("r2a-{}.sock", raycast2api::util::new_uuid()));
    let server = RedisServer(
        Command::new("redis-server")
            .args([
                "--port",
                "0",
                "--save",
                "",
                "--appendonly",
                "no",
                "--unixsocketperm",
                "700",
                "--unixsocket",
            ])
            .arg(&socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
        socket.clone(),
    );
    let client = redis::Client::open(format!("redis+unix://{}?db=1", socket.display())).unwrap();
    let mut connection = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match client.get_connection_manager().await {
                Ok(connection) => break connection,
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .unwrap();
    let mut first = state(Some("password"), Some("api-key"));
    first.redis = Some(raycast2api::storage::redis_store::RedisKv::new(
        connection.clone(),
        "raycast2api",
    ));
    let app = build_router(Arc::new(first));
    let (status, headers, body) = send(
        &app,
        "/v1/login",
        json!({"dashboard_password": "password"}),
        &[("x-forwarded-proto", "https")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"], json!({"expires_in": 86400}));
    let set_cookie = headers["set-cookie"].to_str().unwrap();
    for attribute in [
        "HttpOnly",
        "SameSite=Strict",
        "Max-Age=86400",
        "Secure",
        "Path=/v1",
    ] {
        assert!(set_cookie.contains(attribute), "{set_cookie}");
    }
    let cookie = set_cookie.split(';').next().unwrap().to_owned();
    let auth = [("cookie", cookie.as_str()), ("x-dashboard-request", "1")];
    let keys: Vec<String> = connection
        .keys("raycast2api:dashboard:session:*")
        .await
        .unwrap();
    assert_eq!(keys.len(), 1);
    assert!(!keys[0].contains(cookie.split('=').nth(1).unwrap()));
    let ttl: i64 = connection.ttl(&keys[0]).await.unwrap();
    assert!((86390..=86400).contains(&ttl));
    let (status, headers, body) =
        send(&app, "/v1/api-keys/create", json!({"mode":"random"}), &auth).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    assert!(body["data"]["api_key"].as_str().unwrap().starts_with("sk-"));
    for path in [
        "/v1/session",
        "/v1/accounts/list",
        "/v1/logs/list",
        "/v1/statistics/list",
        "/v1/api-keys/list",
    ] {
        assert_eq!(
            send(&app, path, json!({}), &auth).await.0,
            StatusCode::OK,
            "{path}"
        );
    }
    assert_eq!(
        send(&app, "/v1/accounts/list", json!({}), &[("cookie", &cookie)])
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    for path in [
        "/v1/chat/completions",
        "/v1/messages",
        "/v1/responses",
        "/v1/images/generations",
    ] {
        assert_eq!(
            send(&app, path, json!({}), &auth).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    let (status, _, workbench) = send(
        &app,
        "/v1/images/workbench/generations",
        json!({"endpoint":"gpt_image","prompt":""}),
        &auth,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(workbench["code"], 400);
    let mut tampered = cookie.clone();
    tampered.pop();
    tampered.push('g');
    assert_eq!(
        send(
            &app,
            "/v1/session",
            json!({}),
            &[("cookie", &tampered), ("x-dashboard-request", "1")]
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );

    // A new application instance restores the session, even with no API key.
    let mut second = state(Some("password"), None);
    second.redis = Some(raycast2api::storage::redis_store::RedisKv::new(
        connection.clone(),
        "raycast2api",
    ));
    let second = build_router(Arc::new(second));
    assert_eq!(
        send(&second, "/v1/session", json!({}), &auth).await.0,
        StatusCode::OK
    );
    assert_eq!(
        send(&second, "/v1/accounts/list", json!({}), &auth).await.0,
        StatusCode::OK
    );
    for change_password in [true, false] {
        let mut changed = state(
            Some(if change_password {
                "new-password"
            } else {
                "password"
            }),
            None,
        );
        if !change_password {
            changed
                .config
                .update(|config| config.dashboard_session_secret = Some("x".repeat(32)));
        }
        changed.redis = Some(raycast2api::storage::redis_store::RedisKv::new(
            connection.clone(),
            "raycast2api",
        ));
        let changed = build_router(Arc::new(changed));
        assert_eq!(
            send(&changed, "/v1/session", json!({}), &auth).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    let (status, headers, _) = send(&app, "/v1/logout", Value::Null, &auth).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers["set-cookie"]
            .to_str()
            .unwrap()
            .contains("Max-Age=0")
    );
    assert!(!connection.exists::<_, bool>(&keys[0]).await.unwrap());
    assert_eq!(
        send(&app, "/v1/session", json!({}), &auth).await.0,
        StatusCode::UNAUTHORIZED
    );

    let (_, headers, _) = send(
        &app,
        "/v1/login",
        json!({"dashboard_password": "password"}),
        &[],
    )
    .await;
    assert!(!headers["set-cookie"].to_str().unwrap().contains("Secure"));
    let cookie = headers["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let auth = [("cookie", cookie), ("x-dashboard-request", "1")];
    let keys: Vec<String> = connection
        .keys("raycast2api:dashboard:session:*")
        .await
        .unwrap();
    connection.expire::<_, ()>(&keys[0], 0).await.unwrap();
    assert_eq!(
        send(&app, "/v1/session", json!({}), &auth).await.0,
        StatusCode::UNAUTHORIZED
    );

    // Losing Redis denies session access while API-key management stays available.
    drop(server);
    assert_eq!(
        send(&app, "/v1/session", json!({}), &auth).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        call(
            &app,
            "/v1/accounts/list",
            json!({}),
            Some(("authorization", "Bearer api-key"))
        )
        .await
        .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn login_compares_exact_password_without_api_key_header() {
    let app = app(Some(" 控制台 password "), Some("api-key"));
    // The password is right, but this instance has no Redis: sessions cannot
    // be created. That is a temporary outage (503), not a server bug.
    let (status, body) = call(
        &app,
        "/v1/login",
        json!({"dashboard_password": " 控制台 password "}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body["message"].as_str().unwrap().contains("暂不可用"));
    assert!(body["data"].is_null());
    for password in ["wrong", "", "控制台 password", "api-key"] {
        let (status, body) = call(
            &app,
            "/v1/login",
            json!({"dashboard_password": password}),
            Some(("authorization", "Bearer api-key")),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body["code"], 401);
        assert!(body["message"].as_str().unwrap().contains("密码错误"));
        assert!(body["data"].is_null());
    }
}

#[tokio::test]
async fn missing_or_empty_configuration_does_not_allow_login() {
    for password in [None, Some("")] {
        let app = app(password, None);
        let (status, body) = call(&app, "/v1/login", json!({"dashboard_password": ""}), None).await;
        // Nothing has been configured yet: "not configured" (503) rather than
        // an internal error, and the message names the variable to set.
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            body["message"]
                .as_str()
                .unwrap()
                .contains("DASHBOARD_PASSWORD")
        );
        assert!(body["data"].is_null());
    }
}

#[tokio::test]
async fn login_requires_post_and_a_string_password() {
    let app = app(Some("password"), Some("api-key"));
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v1/login")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    for body in [json!({}), json!({"dashboard_password": 123})] {
        let (status, body) = call(&app, "/v1/login", body, None).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body["data"].is_null());
    }
}

#[tokio::test]
async fn management_requires_auth_without_credentials() {
    let app = app(Some("password"), None);
    for path in [
        "/v1/accounts/list",
        "/v1/images/endpoints",
        "/v1/images/workbench/generations",
        "/v1/logs/list",
        "/v1/statistics/list",
        "/v1/session",
        "/v1/logout",
        "/v1/api-keys/list",
        "/v1/system/list",
        "/v1/system/update",
    ] {
        let (status, body) = call(&app, path, json!({}), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
        assert!(
            body["message"].as_str().unwrap().contains("登录已失效"),
            "{path}: {body}"
        );
    }
}

#[tokio::test]
async fn dashboard_password_cannot_authorize_management_or_inference() {
    let app = app(Some("password"), Some("api-key"));
    for path in [
        "/v1/accounts/list",
        "/v1/logs/list",
        "/v1/statistics/list",
        "/v1/chat/completions",
        "/v1/messages",
        "/v1/responses",
    ] {
        for header in [
            ("authorization", "Bearer password"),
            ("x-api-key", "password"),
            ("x-dashboard-token", "password"),
        ] {
            let (status, _) = call(&app, path, json!({}), Some(header)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
    }
}

#[tokio::test]
async fn api_authentication_is_independent_of_dashboard_password_and_login() {
    for password in [None, Some("password"), Some("new-password")] {
        let app = app(password, Some("api-key"));
        for name in ["authorization", "x-api-key"] {
            let value = if name == "authorization" {
                "Bearer api-key"
            } else {
                "api-key"
            };
            let (status, _) = call(&app, "/v1/accounts/list", json!({}), Some((name, value))).await;
            assert_eq!(status, StatusCode::OK);
        }
    }
}

#[tokio::test]
async fn model_discovery_requires_api_key_while_health_probes_are_public() {
    let app = app(Some("password"), Some("api-key"));
    for (path, authenticated, expected) in [
        ("/v1/models", false, StatusCode::UNAUTHORIZED),
        ("/v1/models", true, StatusCode::SERVICE_UNAVAILABLE),
        ("/health", false, StatusCode::OK),
        ("/ready", false, StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let mut request = Request::builder().uri(path);
        if authenticated {
            request = request.header("authorization", "Bearer api-key");
        }
        let response = app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{path}");
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body.get("code").is_none(), "{path}: {body}");
        if path == "/v1/models" {
            assert!(body.get("error").is_some(), "{path}: {body}");
        }
    }
}

#[tokio::test]
async fn console_page_and_assets_are_served_without_auth() {
    let app = app(Some("password"), Some("api-key"));
    for (path, content_type) in [
        ("/", "text/html"),
        ("/favicon.ico", "image/x-icon"),
        ("/style.css", "text/css"),
        ("/utils.js", "text/javascript"),
        ("/components.js", "text/javascript"),
        ("/components/tooltip.js", "text/javascript"),
        ("/components/message.js", "text/javascript"),
        ("/components/button.js", "text/javascript"),
        ("/components/select.js", "text/javascript"),
        ("/components/date-picker.js", "text/javascript"),
        ("/views.js", "text/javascript"),
        ("/views/api-keys.js", "text/javascript"),
        ("/views/accounts.js", "text/javascript"),
        ("/views/proxies.js", "text/javascript"),
        ("/views/logs.js", "text/javascript"),
        ("/views/statistics.js", "text/javascript"),
        ("/views/system.js", "text/javascript"),
        ("/components/setting-field.js", "text/javascript"),
        ("/components/setting-card.js", "text/javascript"),
    ] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let actual = response.headers()["content-type"].to_str().unwrap();
        assert!(actual.starts_with(content_type), "{path}: {actual}");
        assert_eq!(response.headers()["cache-control"], "no-cache", "{path}");
        let etag = response.headers()["etag"].clone();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(!body.is_empty(), "{path}");

        // Revalidation with the ETag yields an empty 304 that keeps the cache headers.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("if-none-match", &etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{path}");
        assert_eq!(response.headers()["etag"], etag, "{path}");
        assert_eq!(response.headers()["cache-control"], "no-cache", "{path}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert!(body.is_empty(), "{path}");

        // A stale ETag still gets the full body.
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(path)
                    .header("if-none-match", "\"stale\"")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }

    // Only files under src/page are reachable; everything else falls through to 404.
    for path in ["/missing.js", "/../Cargo.toml", "/.DS_Store"] {
        let response = app
            .clone()
            .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn console_settings_take_effect_at_once_and_survive_a_restart() {
    let db = Db::open(":memory:").unwrap();
    let app = router(state_on(db.clone(), Some("password"), Some("api-key")));
    let startup = vec![
        ("upstream_timeout_secs".to_owned(), "20".to_owned()),
        ("raycast_signature_secret".to_owned(), "secret".to_owned()),
        ("api_key".to_owned(), "api-key".to_owned()),
    ];
    assert_eq!(
        system_values(&app, "Bearer api-key").await,
        (StatusCode::OK, startup)
    );

    // 页面上的默认值是内置默认值;密钥按约定明文返回,所以这个接口与
    // /v1/api-keys/* 一样禁止缓存。
    let (status, headers, body) = send(
        &app,
        "/v1/system/list",
        json!({}),
        &[("authorization", "Bearer api-key")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    let items = &body["data"][0]["group_items"];
    assert_eq!(body["data"][0]["group_title"], "全局设置");
    assert_eq!(items[0]["item_default"], "20");
    assert_eq!(items[0]["item_required"], false);
    assert_eq!(items[1]["item_key"], "raycast_signature_secret");
    assert_eq!(items[1]["item_required"], true);
    assert_eq!(items[2]["item_required"], true);

    // 保存后立即生效:旧的全局 API Key 马上失效,新的马上可用。
    let (status, _) = save_system(
        &app,
        "Bearer api-key",
        json!({
            "upstream_timeout_secs": "45",
            "raycast_signature_secret": "new-secret",
            "api_key": "new-key"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update");
    assert_eq!(
        system_values(&app, "Bearer api-key").await.0,
        StatusCode::UNAUTHORIZED,
        "the replaced global API key must stop working"
    );
    assert_eq!(
        system_values(&app, "Bearer new-key").await,
        (
            StatusCode::OK,
            vec![
                ("upstream_timeout_secs".to_owned(), "45".to_owned()),
                (
                    "raycast_signature_secret".to_owned(),
                    "new-secret".to_owned()
                ),
                ("api_key".to_owned(), "new-key".to_owned()),
            ]
        )
    );

    // 一项无效则整次保存都不生效。
    let (status, body) = save_system(
        &app,
        "Bearer new-key",
        json!({ "upstream_timeout_secs": "0", "api_key": "another-key" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["message"].as_str().unwrap().contains("上游超时"),
        "{body}"
    );
    // 必填的两项没有可以回退的值,清空即被拒绝,已保存的值不变。
    let (status, body) = save_system(
        &app,
        "Bearer new-key",
        json!({ "raycast_signature_secret": " " }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["message"].as_str().unwrap().contains("不能为空"),
        "{body}"
    );
    assert_eq!(
        system_values(&app, "Bearer new-key").await.1,
        vec![
            ("upstream_timeout_secs".to_owned(), "45".to_owned()),
            (
                "raycast_signature_secret".to_owned(),
                "new-secret".to_owned()
            ),
            ("api_key".to_owned(), "new-key".to_owned()),
        ]
    );

    // 全局 API Key 与托管 API Key 不能是同一个值,两个方向都拦住。
    let (status, _) = call(
        &app,
        "/v1/api-keys/create",
        json!({ "mode": "custom", "api_key": "managed-key-0123456789" }),
        Some(("authorization", "Bearer new-key")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create managed key");
    let (status, body) = save_system(
        &app,
        "Bearer new-key",
        json!({ "api_key": "managed-key-0123456789" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body["message"].as_str().unwrap().contains("托管"), "{body}");

    // 清空一项:回到默认值;没有任何改动时不接受保存。
    let (status, _) = save_system(
        &app,
        "Bearer new-key",
        json!({ "upstream_timeout_secs": "" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(system_values(&app, "Bearer new-key").await.1[0].1, "20");
    let (status, _) = save_system(&app, "Bearer new-key", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = save_system(&app, "Bearer new-key", json!({ "retired_item": "x" })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 重启:同一个库上的新实例带着保存过的值启动。
    let restarted = router(state_on(db, Some("password"), Some("api-key")));
    assert_eq!(
        system_values(&restarted, "Bearer api-key").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        system_values(&restarted, "Bearer new-key").await,
        (
            StatusCode::OK,
            vec![
                ("upstream_timeout_secs".to_owned(), "20".to_owned()),
                (
                    "raycast_signature_secret".to_owned(),
                    "new-secret".to_owned()
                ),
                ("api_key".to_owned(), "new-key".to_owned()),
            ]
        )
    );
}

#[tokio::test]
async fn an_unconfigured_gateway_starts_and_refuses_inference_until_configured() {
    let memory = || Db::open(":memory:").unwrap();
    // 全局 API Key 和签名密钥都还没有设置时服务照常启动,控制台登录开没开启都一样:
    // 缺少配置只让接口不可用,不影响启动。这时管理接口对任何请求都关闭。
    let bare = router(try_state_on(memory(), None, Some("")).unwrap());
    let (status, _) = call(&bare, "/v1/system/list", json!({}), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 空的全局 API Key 不能让任何请求通过鉴权,包括发来空 Key 的请求。
    let fresh = router(try_state_on(memory(), Some("password"), Some("")).unwrap());
    for header in [
        ("authorization", "Bearer "),
        ("x-api-key", ""),
        ("authorization", "Bearer"),
    ] {
        let (status, _) = call(&fresh, "/v1/system/list", json!({}), Some(header)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{header:?}");
    }

    // 签名密钥还没设置:推理请求在发出任何上游请求之前就被拒绝,并说明原因。
    let unconfigured = try_state_on(memory(), Some("password"), Some("api-key")).unwrap();
    let mut config = (*unconfigured.config.get()).clone();
    config.raycast_signature_secret = String::new();
    unconfigured.config.replace(config);
    let app = router(unconfigured);
    let (status, headers, body) = send(
        &app,
        "/v1/chat/completions",
        json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]}),
        &[("authorization", "Bearer api-key")],
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    // 推理接口的错误信息在 OpenAI 风格的 error.message 里。
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("签名密钥"),
        "{body}"
    );
    // 重试不可能成功:带上不重试标记,自动化客户端不会一直退避重试。
    assert_eq!(headers["x-should-retry"], "false");
    // 签名密钥的检查放在鉴权之后:未带凭据的请求仍然得到 401,
    // 不向匿名调用者透露网关的配置状态。
    let (status, _) = call(
        &app,
        "/v1/chat/completions",
        json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "hi"}]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 在控制台保存过全局 API Key 和签名密钥之后,不配置控制台登录直接重启:
    // 保存过的值存在数据库里,重启时重新生效。
    let db = memory();
    let app = router(state_on(db.clone(), Some("password"), Some("api-key")));
    let (status, _) = save_system(
        &app,
        "Bearer api-key",
        json!({
            "api_key": "stored-key-0123456789",
            "raycast_signature_secret": "stored-secret"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let app = router(try_state_on(db, None, Some("")).unwrap());
    let stored = "Bearer stored-key-0123456789";
    assert_eq!(
        system_values(&app, stored).await,
        (
            StatusCode::OK,
            vec![
                ("upstream_timeout_secs".to_owned(), "20".to_owned()),
                (
                    "raycast_signature_secret".to_owned(),
                    "stored-secret".to_owned()
                ),
                ("api_key".to_owned(), "stored-key-0123456789".to_owned()),
            ]
        )
    );
    assert_eq!(
        system_values(&app, "Bearer ").await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        system_values(&app, "Bearer api-key").await.0,
        StatusCode::UNAUTHORIZED
    );

    // 全局 API Key 改过之后,仍然不能创建与它相同的托管 Key。
    let (status, _) = call(
        &app,
        "/v1/api-keys/create",
        json!({ "mode": "custom", "api_key": "stored-key-0123456789" }),
        Some(("authorization", stored)),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "managed key equal to the global key"
    );
}

#[tokio::test]
async fn console_rules_start_empty_and_can_be_added_edited_and_deleted() {
    async fn rules(app: &axum::Router, key: &str) -> Value {
        let (status, body) = call(
            app,
            "/v1/system/list",
            json!({}),
            Some(("authorization", key)),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["data"][1]["group_title"], "规则替换");
        body["data"][1].clone()
    }

    let db = Db::open(":memory:").unwrap();
    let app = router(state_on(db.clone(), Some("password"), Some("api-key")));
    // 重启后的实例只认库里保存过的全局 API Key,所以先保存一个。
    let key = "Bearer stored-key-0123456789";
    let (status, _) = save_system(
        &app,
        "Bearer api-key",
        json!({ "api_key": "stored-key-0123456789" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 默认没有任何规则;这一组可以追加配置项,模板的 item_key 是新规则 key 的前缀。
    let group = rules(&app, key).await;
    assert_eq!(group["group_items"], json!([]));
    assert_eq!(group["group_item_template"]["item_key"], "rule_");
    assert_eq!(group["group_item_template"]["item_type"], "INPUT_GROUP");
    assert_eq!(group["group_item_template"]["item_delete"], true);
    // 全局设置的配置项是固定的:不能删除,也没有模板。
    let (_, body) = call(
        &app,
        "/v1/system/list",
        json!({}),
        Some(("authorization", key)),
    )
    .await;
    assert_eq!(body["data"][0]["group_item_template"], Value::Null);
    assert!(
        body["data"][0]["group_items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["item_delete"] == false),
        "fixed items cannot be deleted from the console"
    );

    // 新增两条规则:一条规则是两个字符串的数组 [请求体内容, 替换内容],add 标出本次新增的配置项。
    let rule = json!(["You are Claude Code", "You are Raycast Agent"]);
    let (status, body) = call(
        &app,
        "/v1/system/update",
        json!({ "values": { "rule_1": rule, "rule_2": [" internal id ", "x"] }, "add": ["rule_1", "rule_2"] }),
        Some(("authorization", key)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let group = rules(&app, key).await;
    assert_eq!(group["group_items"][0]["item_key"], "rule_1");
    assert_eq!(group["group_items"][0]["item_title"], "规则 1");
    assert_eq!(group["group_items"][0]["item_delete"], true);
    assert_eq!(group["group_items"][0]["item_value"], rule);
    // 规则的内容是请求体里的原文,原样保存,不去掉首尾的空白。
    assert_eq!(
        group["group_items"][1]["item_value"],
        json!([" internal id ", "x"])
    );

    // 保存被拒绝的情况;整次保存不生效,已有的值不被覆盖。给一个输入框的配置项传数组
    // 同样被拒绝。
    for (body, expected) in [
        (
            json!({ "values": { "rule_2": ["overwritten", "y"] }, "add": ["rule_2"] }),
            "已存在",
        ),
        (
            json!({ "values": { "rule_3": ["", "replacement only"] }, "add": ["rule_3"] }),
            "请求体内容",
        ),
        (
            json!({ "values": { "rule_3": ["", ""] }, "add": ["rule_3"] }),
            "还没有填写内容",
        ),
        (
            json!({ "values": { "rule_03": ["a", "b"] }, "add": ["rule_03"] }),
            "不能新增",
        ),
        (
            json!({ "values": { "api_key": ["a", "b"] }, "add": ["api_key"] }),
            "不能新增",
        ),
        (json!({ "delete": ["api_key"] }), "不能删除"),
        (json!({ "values": {} }), "没有需要保存的改动"),
    ] {
        let (status, reply) = call(
            &app,
            "/v1/system/update",
            body.clone(),
            Some(("authorization", key)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body} -> {reply}");
        assert!(
            reply["message"].as_str().unwrap().contains(expected),
            "{body} -> {reply}"
        );
    }
    let group = rules(&app, key).await;
    assert_eq!(group["group_items"].as_array().unwrap().len(), 2);
    assert_eq!(
        group["group_items"][1]["item_value"],
        json!([" internal id ", "x"])
    );

    // 规则的数量没有上限:一次保存几十条(不标成新增)照常生效,已有的两条不受影响。
    let many: serde_json::Map<String, Value> = (3..=40)
        .map(|number| (format!("rule_{number}"), json!(["a", "b"])))
        .collect();
    let (status, reply) = call(
        &app,
        "/v1/system/update",
        json!({ "values": many }),
        Some(("authorization", key)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let group = rules(&app, key).await;
    assert_eq!(group["group_items"].as_array().unwrap().len(), 40);
    assert_eq!(group["group_items"][2]["item_key"], "rule_3");
    // 清理:删掉新增的 38 条,回到两条规则。
    let keys: Vec<String> = (3..=40).map(|number| format!("rule_{number}")).collect();
    let (status, reply) = call(
        &app,
        "/v1/system/update",
        json!({ "delete": keys }),
        Some(("authorization", key)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(
        rules(&app, key).await["group_items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // 值的形状不对(不是两个字符串的数组)时,错误信息说明它应当是什么样子。
    for (value, expected) in [
        (json!(["only one"]), "INPUT_GROUP"),
        (json!("plain text for a rule"), ""),
    ] {
        let (status, reply) = call(
            &app,
            "/v1/system/update",
            json!({ "values": { "rule_3": value }, "add": ["rule_3"] }),
            Some(("authorization", key)),
        )
        .await;
        assert!(status.is_client_error(), "{reply}");
        let message = reply["message"].as_str().unwrap();
        assert!(expected.is_empty() || message.contains(expected), "{reply}");
    }

    // 修改已有的规则不需要标成新增;两个输入框都清空表示删除这条规则,也可以用 delete 删除。
    let (status, body) =
        save_system(&app, key, json!({ "rule_2": [" internal id ", "hidden"] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        rules(&app, key).await["group_items"][1]["item_value"],
        json!([" internal id ", "hidden"])
    );
    let (status, body) = save_system(&app, key, json!({ "rule_2": ["", ""] })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        rules(&app, key).await["group_items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    // 删除不存在的规则不算一次改动,成功但什么也不写入。
    let (status, _) = call(
        &app,
        "/v1/system/update",
        json!({ "delete": ["rule_9"] }),
        Some(("authorization", key)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        rules(&app, key).await["group_items"][0]["item_key"],
        "rule_1"
    );

    // 重启:同一个库上的新实例带着保存过的规则启动。
    let restarted = router(state_on(db, None, Some("")));
    assert_eq!(
        rules(&restarted, key).await["group_items"][0]["item_value"],
        rule
    );
}
