use crate::server::{
    build_router,
    state::{SharedState, compact_test_state},
};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;

pub(crate) const IMAGE_MODEL: &str = "gpt-image-1-mini";
pub(crate) const EMAIL: &str = "artist@example.com";
pub(crate) const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC";

/// The fake proxy serves the catalogue, SSE and CDN. The direct origin only counts stray calls.
pub(crate) struct ImageFixture {
    pub state: SharedState,
    pub app: Router,
    pub posts: Arc<Mutex<Vec<Value>>>,
    pub downloads: Arc<AtomicUsize>,
    /// ai/files 注册(POST /register)调用次数:fileId 缓存命中轮不计入。
    pub registers: Arc<AtomicUsize>,
    pub download_started: Arc<tokio::sync::Notify>,
    pub direct: Arc<AtomicUsize>,
    servers: [tokio::task::JoinHandle<()>; 2],
    vision_dir: std::path::PathBuf,
}

impl Drop for ImageFixture {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
        for row in self
            .state
            .vision
            .list((1, 100), None, None, None)
            .unwrap()
            .items
        {
            self.state.vision.delete(row.id).unwrap();
        }
        let _ = std::fs::remove_dir(&self.vision_dir);
    }
}

impl ImageFixture {
    pub(crate) async fn new() -> Self {
        let direct_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = direct_listener.local_addr().unwrap();
        let direct = Arc::new(AtomicUsize::new(0));
        let observed = direct.clone();
        let direct_server = tokio::spawn(async move {
            axum::serve(
                direct_listener,
                Router::new().fallback(move || {
                    observed.fetch_add(1, Ordering::Relaxed);
                    async { StatusCode::BAD_GATEWAY }
                }),
            )
            .await
            .unwrap();
        });
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = proxy_listener.local_addr().unwrap().port();
        let posts = Arc::new(Mutex::new(Vec::new()));
        let requests = posts.clone();
        let generate = move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
            let auth = headers["authorization"].to_str().unwrap().to_owned();
            assert!(
                matches!(
                    auth.as_str(),
                    "Bearer fixture" | "Bearer expired" | "Bearer rca_renewed"
                ),
                "unexpected auth header: {auth}"
            );
            let prompt = body["messages"].as_array().unwrap().last().unwrap()["content"]["text"]
                .as_str()
                .unwrap()
                .to_owned();
            let tool = body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|tool| crate::raycast::builder::is_image_tool(tool))
                .find_map(|tool| tool["name"].as_str())
                .unwrap()
                .to_owned();
            let named = if prompt == "echo named tool" {
                body["tool_choice"].as_str().map(str::to_owned)
            } else {
                None
            };
            let first = {
                let mut posts = requests.lock().unwrap();
                posts.push(body);
                posts.len() == 1
            };
            async move {
                if auth == "Bearer expired" {
                    return (StatusCode::UNAUTHORIZED, "token expired".to_owned());
                }
                if let Some(name) = named {
                    let args =
                        json!({"query":format!("select:{name}"),"text":"upstream"}).to_string();
                    let event = json!({"tool_calls":[{"id":"next","name":name,"arguments":args}],"finish_reason":"tool_calls"});
                    return (StatusCode::OK, format!("data: {event}\n\n"));
                }
                if prompt == "clarify" {
                    return (
                        StatusCode::OK,
                        "data: {\"text\":\"想要什么风格？\"}\n\ndata: {\"complete\":true}"
                            .to_owned(),
                    );
                }
                if prompt == "busy" && first {
                    return (
                        StatusCode::OK,
                        "data: {\"error\":{\"http_status\":429,\"message\":\"busy\"}}".to_owned(),
                    );
                }
                let path = match prompt.as_str() {
                    "missing" => "missing",
                    "waiting" => "wait",
                    "cut png" => "cut",
                    "wrong format" => "jpeg",
                    _ => "result",
                };
                let mut frames = vec![
                    json!({"text":"ready"}),
                    json!({"notification_type":"tool_calls","tool_calls":[{"name":tool,"arguments":json!({"size":1}).to_string()}]}),
                    json!({"notification_type":"generating_image","image_size":"1024x1536","image_count":1}),
                    json!({"notification_type":"ping"}),
                    json!({"image":format!("http://{origin}/{path}")}),
                ];
                if prompt == "interrupted" {
                    frames.pop();
                    frames.push(json!({"error":{"http_status":503,"message":"interrupted"}}));
                }
                if prompt == "multiple" {
                    frames.push(json!({"image":format!("http://{origin}/another")}));
                }
                if prompt == "upstream error" {
                    frames.push(json!({"error":{"http_status":503,"message":"fixture failure"}}));
                }
                if prompt != "truncated" {
                    frames.push(json!({"complete":true}));
                }
                if prompt == "split usage" {
                    frames.push(json!({"usage":{"total_credits":2.5,"future_field":7}}));
                    frames.push(json!({"usage":{"total_cost":0.25}}));
                } else {
                    frames.push(
                        json!({"usage":{"total_cost":0.25,"total_credits":2.5,"future_field":7}}),
                    );
                }
                let body = frames
                    .into_iter()
                    .enumerate()
                    .map(|(i, p)| format!("id: {i}\ndata:{p}"))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                (StatusCode::OK, body)
            }
        };
        let downloads = Arc::new(AtomicUsize::new(0));
        let get_count = downloads.clone();
        let download_started = Arc::new(tokio::sync::Notify::new());
        let notify = download_started.clone();
        // ai/files 注册计数:fileId 缓存命中的轮次必须零注册,测试据此钉住
        // "同图只上传一次"的契约。
        let registers = Arc::new(AtomicUsize::new(0));
        let register_count = registers.clone();
        let proxy = Router::new()
            .route("/models", get(|| async { Json(json!({"models":[
                {"id":"other-draw","model":"other-draw","provider":"test","abilities":{"image_generation":{"model":IMAGE_MODEL},"vision":{"formats":["image/png","image/jpeg","image/webp","image/gif"]}}},
                {"id":"draw","model":"draw","provider":"test","abilities":{"image_generation":{"model":IMAGE_MODEL},"vision":{"formats":["image/png","image/jpeg","image/webp","image/gif"]}}},
                {"id":"unnamed","model":"unnamed","provider":"test","abilities":{"image_generation":true}},
                {"id":"disabled","model":"disabled","provider":"test","abilities":{"image_generation":{"enabled":false,"model":"gpt-image-disabled"}}}
            ]})) }))
            .route("/generate", post(generate))
            .route(
                "/oauth/token",
                post(|| async {
                    Json(json!({
                        "access_token": "rca_renewed",
                        "refresh_token": "refresh-rotated"
                    }))
                }),
            )
            .route("/put", axum::routing::any(|| async { StatusCode::OK }))
            .route(
                "/register",
                post(move |headers: axum::http::HeaderMap| {
                    let auth = headers["authorization"].to_str().unwrap().to_owned();
                    let put_url = format!("http://127.0.0.1:{proxy_port}/put");
                    let register_count = register_count.clone();
                    async move {
                        if auth == "Bearer expired" {
                            return (StatusCode::UNAUTHORIZED, Json(json!({"error":"expired"})));
                        }
                        let seq = register_count.fetch_add(1, Ordering::Relaxed) + 1;
                        (
                            StatusCode::OK,
                            Json(json!({
                                "id": format!("file-reference-{seq}"),
                                "direct_upload":{"url":put_url,"headers":{}}
                            })),
                        )
                    }
                }),
            )
            .route("/json", get(|| async { Json(json!({"countryCode":"US","timezone":"America/New_York"})) }))
            .route("/{file}", get(move |axum::extract::Path(file): axum::extract::Path<String>| {
                get_count.fetch_add(1, Ordering::Relaxed);
                let notify = notify.clone();
                async move {
                    match file.as_str() {
                        "wait" => { notify.notify_one(); std::future::pending().await },
                        "cut" => (StatusCode::OK, [("content-type","image/png")], STANDARD.decode(PNG).unwrap()[..25].to_vec()),
                        "result" => (StatusCode::OK, [("content-type", "image/png")], STANDARD.decode(PNG).unwrap()),
                        "jpeg" => (StatusCode::OK, [("content-type","image/png")], vec![0xff,0xd8,0xff]),
                        _ => (StatusCode::NOT_FOUND, [("content-type","text/plain")], vec![]),
                    }
                }
            }));
        let proxy_server =
            tokio::spawn(async move { axum::serve(proxy_listener, proxy).await.unwrap() });
        let mut state = compact_test_state();
        let inner = Arc::get_mut(&mut state).unwrap();
        inner.expire_models_l1();
        let vision_dir =
            std::env::temp_dir().join(format!("r2a-images-{}", crate::util::new_ulid()));
        inner.vision = Arc::new(
            crate::vision::VisionStore::new(inner.db.clone(), vision_dir.clone()).unwrap(),
        );
        inner.dispatcher = inner.dispatcher.clone().with_vision(inner.vision.clone());
        inner.dispatcher.client.models_url = Some(format!("http://{origin}/models"));
        inner.dispatcher.client.chat_url = Some(format!("http://{origin}/generate"));
        inner.dispatcher.client.files_url = Some(format!("http://{origin}/register"));
        inner.dispatcher.client.oauth_url = Some(format!("http://{origin}/oauth/token"));
        inner
            .accounts
            .upsert(
                &serde_json::from_value(json!({
                    "user":{"email":EMAIL}, "device_id":"1".repeat(64), "access_token":"fixture"
                }))
                .unwrap(),
            )
            .unwrap();
        inner.accounts.set_use_status(EMAIL, "enable").unwrap();
        let proxy = inner
            .proxies
            .save(
                None,
                serde_json::from_value(json!({
                    "type":"http", "host":"127.0.0.1", "port":proxy_port
                }))
                .unwrap(),
            )
            .unwrap();
        inner
            .proxies
            .set_account_proxy_options(EMAIL, &proxy.id, Some(false))
            .unwrap();
        let app = build_router(state.clone());
        Self {
            state,
            app,
            posts,
            downloads,
            registers,
            download_started,
            direct,
            vision_dir,
            servers: [direct_server, proxy_server],
        }
    }

    pub(crate) async fn post(&self, path: &str, key: &str, body: Value) -> Response {
        self.app
            .clone()
            .oneshot(
                Request::post(path)
                    .header("authorization", format!("Bearer {key}"))
                    .header("accept", "application/json")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }
}

pub(crate) async fn json_response(response: Response, expected: StatusCode) -> Value {
    let status = response.status();
    let value: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 256 * 1024).await.unwrap()).unwrap();
    assert_eq!(status, expected, "{value}");
    value
}

/// Collect the `(event, data)` pairs of a workbench SSE response.
pub(crate) async fn sse_events(response: Response) -> Vec<(String, Value)> {
    assert_eq!(response.status(), StatusCode::OK);
    let text = String::from_utf8(
        to_bytes(response.into_body(), 256 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    text.split("\n\n")
        .filter_map(|frame| {
            let field = |name: &str| {
                frame
                    .lines()
                    .find_map(|l| l.strip_prefix(name))
                    .map(str::trim)
            };
            Some((
                field("event:")?.to_owned(),
                serde_json::from_str(field("data:")?).ok()?,
            ))
        })
        .collect()
}
