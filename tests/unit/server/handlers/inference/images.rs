use crate::test_images::{EMAIL, IMAGE_MODEL, ImageFixture, PNG, json_response};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

const PATH: &str = "/v1/images/generations";
const KEY: &str = "sk-image-managed-12345678";

#[tokio::test]
async fn managed_images_use_authorized_model_and_settle_only_once_after_download() {
    let fixture = ImageFixture::new().await;
    let state = &fixture.state;
    let managed = state.api_keys.create(serde_json::from_value(json!({
        "mode":"custom","api_key":KEY,"concurrency_limit":1,"quota_kind":"cost","quota_limit":"0.5"
    })).unwrap(), &state.config).unwrap();
    let available = ["draw", "other-draw"]
        .map(String::from)
        .into_iter()
        .collect();
    state
        .api_keys
        .update_models(&managed.id, Some(vec!["draw".into()]), &available)
        .unwrap();
    state.aliases.create("my-image", "draw").unwrap();
    state
        .aliases
        .create("forbidden-image", "other-draw")
        .unwrap();
    state.aliases.create("no-engine", "unnamed").unwrap();
    for model in [
        "draw",
        "unknown",
        "forbidden-image",
        "no-engine",
        "gpt-image-disabled",
    ] {
        let error = json_response(
            fixture
                .post(PATH, KEY, json!({"model":model,"prompt":"draw"}))
                .await,
            StatusCode::NOT_FOUND,
        )
        .await;
        assert_eq!(error["error"]["code"], "model_not_found");
    }
    let error = json_response(
        fixture
            .post(
                PATH,
                KEY,
                json!({"model":IMAGE_MODEL,"prompt":"draw","endpoint":"flux"}),
            )
            .await,
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(error["error"]["param"], "endpoint");
    assert_eq!(fixture.posts.lock().unwrap().len(), 0);
    assert_eq!(state.statistics.list(&Default::default()).unwrap().total, 0);

    let response = fixture
        .post(
            PATH,
            KEY,
            json!({"model":IMAGE_MODEL,"prompt":"draw","output_format":"png"}),
        )
        .await;
    // Both permits remain held while the client owns an unread response.
    let error = json_response(
        fixture
            .post(PATH, KEY, json!({"model":IMAGE_MODEL,"prompt":"draw"}))
            .await,
        StatusCode::TOO_MANY_REQUESTS,
    )
    .await;
    assert_eq!(error["error"]["code"], "api_key_concurrency_limit");
    let body = json_response(response, StatusCode::OK).await;
    assert!(body["created"].is_u64());
    assert_eq!(body["data"], json!([{"b64_json":PNG}]));
    assert_eq!(body.as_object().unwrap().len(), 2);
    let stats = state.statistics.list(&Default::default()).unwrap();
    assert_eq!(stats.total, 1);
    let row = &stats.items[0];
    assert_eq!(row.call_type, "inference");
    assert_eq!(row.status, "completed");
    assert_eq!(row.requested_model, IMAGE_MODEL);
    assert_eq!(row.upstream_model, "draw");
    assert_eq!(row.account_email, EMAIL);
    let vision = state
        .vision
        .list(
            (1, 5),
            Some("generation"),
            Some(EMAIL),
            Some(&row.request_id),
        )
        .unwrap();
    assert_eq!(vision.total, 1);
    let args: Value = serde_json::from_str(vision.items[0].arguments.as_deref().unwrap()).unwrap();
    assert_eq!(args["via"], "images");
    assert_eq!(args["upstream_arguments"]["size"], 1);
    assert_eq!(args["upstream_calls"][0]["arguments"]["size"], 1);
    assert_eq!(args["upstream_calls"][0]["status"], "completed");
    let log = state.log.detail(&row.request_id).unwrap();
    assert!(log.response_text.unwrap().contains("future_field"));
    assert!(log.upstream_json.unwrap().contains("gpt_image"));
    {
        let sent = fixture.posts.lock().unwrap();
        let tools: Vec<_> = sent[0]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| crate::raycast::builder::is_image_tool(tool))
            .collect();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "gpt_image");
        assert_eq!(sent[0]["model"], "draw");
    }
    json_response(
        fixture
            .post(
                PATH,
                KEY,
                json!({"model":"my-image","prompt":"split usage"}),
            )
            .await,
        StatusCode::OK,
    )
    .await;
    let quota = json_response(
        fixture
            .post(PATH, KEY, json!({"model":IMAGE_MODEL,"prompt":"draw"}))
            .await,
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(quota["error"]["code"], "insufficient_quota");
    let keys = state
        .api_keys
        .list(serde_json::from_value(json!({"api_key":KEY})).unwrap())
        .unwrap();
    assert_eq!(keys.items[0].used_cost, "0.5");
    assert_eq!(keys.items[0].used_credits, "5");
    assert_eq!(fixture.posts.lock().unwrap().len(), 2);
    assert_eq!(fixture.downloads.load(Ordering::Relaxed), 2);
    assert_eq!(fixture.direct.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn bad_generation_and_delivery_fail_without_regenerating_or_charging() {
    let fixture = ImageFixture::new().await;
    fixture.state.api_keys.create(serde_json::from_value(json!({
        "mode":"custom","api_key":KEY,"concurrency_limit":1,"quota_kind":"cost","quota_limit":"1"
    })).unwrap(), &fixture.state.config).unwrap();
    for (prompt, status) in [
        ("missing", StatusCode::BAD_GATEWAY),
        ("wrong format", StatusCode::BAD_GATEWAY),
        ("cut png", StatusCode::BAD_GATEWAY),
        ("truncated", StatusCode::BAD_GATEWAY),
        ("multiple", StatusCode::BAD_GATEWAY),
        ("upstream error", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let error = json_response(
            fixture
                .post(PATH, KEY, json!({"model":IMAGE_MODEL,"prompt":prompt}))
                .await,
            status,
        )
        .await;
        assert!(error["error"]["message"].is_string());
    }
    assert_eq!(fixture.posts.lock().unwrap().len(), 6);
    assert_eq!(fixture.downloads.load(Ordering::Relaxed), 3);
    let stats = fixture.state.statistics.list(&Default::default()).unwrap();
    assert_eq!(stats.total, 6);
    assert!(stats.items.iter().all(|row| row.status == "failed"));
    let keys = fixture
        .state
        .api_keys
        .list(serde_json::from_value(json!({"api_key":KEY})).unwrap())
        .unwrap();
    assert_eq!(keys.items[0].used_cost, "0");
    assert_eq!(
        fixture
            .state
            .vision
            .list((1, 5), None, None, None)
            .unwrap()
            .total,
        0
    );
}

#[tokio::test]
async fn chat_images_and_workbench_render_the_same_upstream_frames() {
    let fixture = ImageFixture::new().await;
    let public = json_response(
        fixture
            .post(
                PATH,
                "test-key",
                json!({"model":IMAGE_MODEL,"prompt":"draw"}),
            )
            .await,
        StatusCode::OK,
    )
    .await;
    let data_url = format!(
        "data:image/png;base64,{}",
        public["data"][0]["b64_json"].as_str().unwrap()
    );
    let workbench = crate::test_images::sse_events(
        fixture
            .post(
                "/v1/images/workbench/generations",
                "test-key",
                json!({"endpoint":"gpt_image","model":"draw","prompt":"draw"}),
            )
            .await,
    )
    .await;
    assert_eq!(workbench.last().unwrap().0, "completed");
    assert_eq!(workbench.last().unwrap().1["total_cost_usd"], 0.25);
    let chat = |prompt: &str, stream: bool| {
        json!({"model":"draw","stream":stream,"messages":[
        {"role":"user","content":"warmup"},{"role":"assistant","content":"ok"},{"role":"user","content":prompt}]})
    };
    let body = json_response(
        fixture
            .post("/v1/chat/completions", "test-key", chat("draw", false))
            .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        body["choices"][0]["message"]["content"],
        format!("ready\n\n![generated image]({data_url})\n\n")
    );
    let response = fixture
        .post("/v1/chat/completions", "test-key", chat("missing", true))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let sse = std::str::from_utf8(&bytes).unwrap();
    assert!(sse.contains("![generated image](<http://"));
    assert!(sse.contains("/missing>)"));
    assert!(sse.contains("[DONE]"));
    assert_eq!(fixture.posts.lock().unwrap().len(), 4);
    assert_eq!(fixture.downloads.load(Ordering::Relaxed), 4);
    assert_eq!(fixture.direct.load(Ordering::Relaxed), 0);
    assert_eq!(
        fixture
            .state
            .vision
            .list((1, 5), None, None, None)
            .unwrap()
            .total,
        3
    );
    assert_eq!(
        fixture
            .state
            .statistics
            .list(&Default::default())
            .unwrap()
            .total,
        3
    );
}

#[tokio::test]
async fn cancelling_a_pending_download_releases_admission_and_leaves_cost_unsettled() {
    let fixture = ImageFixture::new().await;
    fixture.state.api_keys.create(serde_json::from_value(json!({
        "mode":"custom","api_key":KEY,"concurrency_limit":1,"quota_kind":"cost","quota_limit":"1"
    })).unwrap(), &fixture.state.config).unwrap();
    let slots = fixture.state.inference_slots.available_permits();
    let mut pending =
        Box::pin(fixture.post(PATH, KEY, json!({"model":IMAGE_MODEL,"prompt":"waiting"})));
    tokio::select! {
        _ = fixture.download_started.notified() => (),
        _ = &mut pending => panic!("generation returned before releasing the download"),
        _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("download did not start"),
    }
    assert_eq!(fixture.state.inference_slots.available_permits(), slots - 1);
    drop(pending);
    assert_eq!(fixture.state.inference_slots.available_permits(), slots);
    let rows = fixture.state.statistics.list(&Default::default()).unwrap();
    assert_eq!(rows.total, 1);
    assert_eq!(rows.items[0].status, "cancelled");
    let keys = fixture
        .state
        .api_keys
        .list(serde_json::from_value(json!({"api_key":KEY})).unwrap())
        .unwrap();
    assert_eq!(keys.items[0].used_cost, "0");
    json_response(
        fixture
            .post(PATH, KEY, json!({"model":IMAGE_MODEL,"prompt":"draw"}))
            .await,
        StatusCode::OK,
    )
    .await;
}

#[tokio::test]
async fn messages_and_responses_preserve_images_in_json_and_sse() {
    let fixture = ImageFixture::new().await;
    let messages = json!([{"role":"user","content":"hello"},{"role":"assistant","content":"hi"},{"role":"user","content":"draw"}]);
    let image = format!("![generated image](data:image/png;base64,{PNG})");
    for stream in [false, true] {
        for (path, body) in [
            (
                "/v1/messages",
                json!({"model":"draw","max_tokens":100,"messages":messages,"stream":stream}),
            ),
            (
                "/v1/responses",
                json!({"model":"draw","input":messages,"stream":stream}),
            ),
        ] {
            let response = fixture.post(path, "test-key", body).await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(text.contains(&image), "{path}, stream={stream}: {text}");
            if stream {
                assert!(text.contains(if path == "/v1/messages" {
                    "message_stop"
                } else {
                    "response.completed"
                }));
            }
        }
    }
    assert_eq!(fixture.posts.lock().unwrap().len(), 4);
    assert_eq!(fixture.downloads.load(Ordering::Relaxed), 4);
}

#[tokio::test]
async fn limited_key_cannot_generate_when_accounting_is_unavailable() {
    use diesel::connection::SimpleConnection;
    let fixture = ImageFixture::new().await;
    fixture
        .state
        .api_keys
        .create(
            serde_json::from_value(json!({
                "mode":"custom","api_key":KEY,"quota_kind":"credits","quota_limit":"1"
            }))
            .unwrap(),
            &fixture.state.config,
        )
        .unwrap();
    fixture.state.db.lock().batch_execute("CREATE TRIGGER no_statistics BEFORE INSERT ON statistics BEGIN SELECT RAISE(ABORT, 'fixture'); END;").unwrap();
    let error = json_response(
        fixture
            .post(PATH, KEY, json!({"model":IMAGE_MODEL,"prompt":"draw"}))
            .await,
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert_eq!(error["error"]["code"], "usage_tracking_unavailable");
    assert!(fixture.posts.lock().unwrap().is_empty());
    assert_eq!(fixture.downloads.load(Ordering::Relaxed), 0);
}
