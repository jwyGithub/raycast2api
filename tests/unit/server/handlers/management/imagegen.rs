use crate::test_images::{EMAIL, ImageFixture, json_response, sse_events};
use axum::http::StatusCode;
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

#[tokio::test]
async fn dashboard_sends_and_downloads_via_selected_proxy_and_preserves_usage() {
    let fixture = ImageFixture::new().await;
    let state = &fixture.state;
    let email = EMAIL;
    let request =
        |prompt: &str| json!({"account":email, "model":"draw", "endpoint":"flux", "prompt":prompt});
    let run = |prompt: &str| {
        fixture.post(
            "/v1/images/workbench/generations",
            "test-key",
            request(prompt),
        )
    };
    let events = sse_events(run("draw").await).await;
    let names: Vec<_> = events
        .iter()
        .map(|(name, data)| {
            if name == "progress" {
                data["stage"].as_str().unwrap()
            } else {
                name.as_str()
            }
        })
        .collect();
    assert_eq!(
        names,
        [
            "started",
            "waiting",
            "preparing",
            "generating",
            "ping",
            "downloading",
            "image",
            "completed"
        ]
    );
    assert_eq!(events[1].1["account"], email);
    assert_eq!(
        events[3].1,
        json!({"stage":"generating", "size":"1024x1536", "count":1})
    );
    let data = &events[7].1;
    assert_eq!(data["account"], email);
    assert_eq!(data["text"], "ready");
    assert_eq!(data["image_url"], events[6].1["image_url"]);
    assert_eq!(data["total_cost_usd"], 0.25);
    assert_eq!(data["usage"]["future_field"], 7);
    assert_eq!(fixture.direct.load(Ordering::Relaxed), 0);
    assert_eq!(state.statistics.list(&Default::default()).unwrap().total, 0);
    let id = data["request_id"].as_str().unwrap();
    let log = state.log.detail(id).unwrap();
    assert!(log.response_text.unwrap().contains("id: 6\ndata:"));
    assert!(log.upstream_json.unwrap().contains("flux"));
    let rows = state
        .vision
        .list((1, 10), Some("generation"), Some(email), Some(id))
        .unwrap();
    assert_eq!(rows.total, 1);
    let args: Value = serde_json::from_str(rows.items[0].arguments.as_deref().unwrap()).unwrap();
    assert_eq!(args["upstream_arguments"]["size"], 1);
    assert_eq!(args["upstream_calls"][0]["arguments"]["size"], 1);
    assert_eq!(args["upstream_calls"][0]["status"], "completed");
    state.vision.delete(rows.items[0].id).unwrap();
    // A second eligible account must not regenerate a result after the download fails.
    let second = "other@example.com";
    state
        .accounts
        .upsert(
            &serde_json::from_value(json!({
                "user":{"email":second}, "device_id":"2".repeat(64), "access_token":"other"
            }))
            .unwrap(),
        )
        .unwrap();
    state.accounts.set_use_status(second, "enable").unwrap();
    let events = sse_events(run("missing").await).await;
    assert_eq!(events.last().unwrap().0, "error");
    assert_eq!(events.last().unwrap().1["code"], 502);
    assert_eq!(fixture.posts.lock().unwrap().len(), 2);
    assert_eq!(fixture.direct.load(Ordering::Relaxed), 0);
    assert_eq!(
        state
            .vision
            .list((1, 1), Some("generation"), None, None)
            .unwrap()
            .total,
        0
    );
    assert_eq!(fixture.downloads.load(Ordering::Relaxed), 2);
    for (prompt, reason) in [
        ("clarify", "想要什么风格？"),
        ("interrupted", "interrupted"),
    ] {
        let events = sse_events(run(prompt).await).await;
        let (event, data) = events.last().unwrap();
        assert_eq!(event, "error");
        assert!(data["message"].as_str().unwrap().contains(reason));
        assert_eq!(
            events
                .iter()
                .filter(|(_, p)| p["stage"] == "waiting")
                .count(),
            1
        );
    }
    assert_eq!(fixture.direct.load(Ordering::Relaxed), 0);
    let sent = fixture.posts.lock().unwrap();
    assert_eq!(sent[0]["model"], "draw");
    let tools: Vec<_> = sent[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| crate::raycast::builder::is_image_tool(tool))
        .collect();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "flux");
}

#[tokio::test]
async fn workbench_streams_progress_before_a_blocked_download_finishes() {
    let fixture = ImageFixture::new().await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let response = fixture
            .post(
                "/v1/images/workbench/generations",
                "test-key",
                json!({"model":"draw", "endpoint":"flux", "prompt":"waiting"}),
            )
            .await;
        let mut stream = response.into_body().into_data_stream();
        let mut received = String::new();
        while !received.contains("downloading") {
            let bytes = stream.next().await.unwrap().unwrap();
            received.push_str(std::str::from_utf8(&bytes).unwrap());
        }
        assert!(received.contains("generating"));
        assert!(!received.contains("completed"));
        assert_eq!(fixture.downloads.load(Ordering::Relaxed), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn workbench_reports_account_retry_before_generation() {
    let fixture = ImageFixture::new().await;
    let state = &fixture.state;
    state
        .filters
        .create(
            serde_json::from_value(
                json!({"match_text":"bus", "replace_text":"busy", "scopes":["user"]}),
            )
            .unwrap(),
        )
        .unwrap();
    let second = "other@example.com";
    let proxy = state.accounts.usable_accounts()[0].proxy.clone();
    state
        .accounts
        .upsert(
            &serde_json::from_value(json!({
                "user":{"email":second}, "device_id":"2".repeat(64), "access_token":"fixture"
            }))
            .unwrap(),
        )
        .unwrap();
    state.accounts.set_use_status(second, "enable").unwrap();
    state
        .proxies
        .set_account_proxy_options(second, &proxy, Some(false))
        .unwrap();
    let events = sse_events(
        fixture
            .post(
                "/v1/images/workbench/generations",
                "test-key",
                json!({"account":EMAIL, "model":"draw", "endpoint":"flux", "prompt":"bus"}),
            )
            .await,
    )
    .await;
    assert_eq!(
        events[2].1,
        json!({"stage":"waiting", "attempt":2, "account":second})
    );
    assert_eq!(events.last().unwrap().0, "completed");
    assert_eq!(state.log.filter_counts().unwrap()[&1], 1);
    let sent = fixture.posts.lock().unwrap();
    assert_eq!(sent.len(), 2);
    for request in sent.iter() {
        assert_eq!(request["messages"][0]["content"]["text"], "busy");
    }
}

#[tokio::test]
async fn workbench_uploads_reference_images_and_references_them_on_the_wire() {
    let fixture = ImageFixture::new().await;
    let state = &fixture.state;
    let image = format!("data:image/png;base64,{}", crate::test_images::PNG);
    let events = sse_events(
        fixture
            .post(
                "/v1/images/workbench/generations",
                "test-key",
                // 两张参考图(同内容重复一张,缓存必然命中第二张):wire 上
                // 按顺序带两个 fileId,共享同一用户消息。
                json!({"model":"draw", "endpoint":"flux", "prompt":"edit this", "images":[image, image]}),
            )
            .await,
    )
    .await;
    assert_eq!(events.last().unwrap().0, "completed", "{events:?}");
    // 上游请求:参考图以 attachments 引用进入用户消息,文本保持纯 text。
    {
        let sent = fixture.posts.lock().unwrap();
        let message = &sent[0]["messages"][0];
        assert_eq!(message["content"]["text"], "edit this");
        assert_eq!(
            message["content"]["attachments"],
            json!([
                {"id":"file-reference-1", "type":"file"},
                {"id":"file-reference-1", "type":"file"}
            ])
        );
        // 上传只发生一次(第二张同内容命中 fileId 缓存,注册计数 1),没有
        // 多余的上游调用。
        assert_eq!(sent.len(), 1);
    }
    assert_eq!(
        fixture.registers.load(Ordering::Relaxed),
        1,
        "cache hit must not re-register"
    );
    // 参考图按识图记录落盘(便于在 Vision 管理回看本次生图用了什么图);
    // 每张参考图一行,同内容共享同一落盘文件。
    let id = events.last().unwrap().1["request_id"].as_str().unwrap();
    let rows = state
        .vision
        .list((1, 10), Some("vision"), Some(EMAIL), Some(id))
        .unwrap();
    assert_eq!(rows.total, 2);
    assert_eq!(rows.items[0].media_type, "image/png");
    // 生图详情接口必须附带本次请求的参考图列表,且生图 arguments 记录其 hash。
    let gen_rows = state
        .vision
        .list((1, 10), Some("generation"), Some(EMAIL), Some(id))
        .unwrap();
    assert_eq!(gen_rows.total, 1);
    let detail_resp = fixture
        .post(
            "/v1/vision/detail",
            "test-key",
            json!({"content_hash": gen_rows.items[0].content_hash}),
        )
        .await;
    let detail = json_response(detail_resp, StatusCode::OK).await;
    let refs = detail["data"]["reference_images"].as_array().unwrap();
    assert_eq!(refs.len(), 2);
    assert_eq!(refs[0]["content_hash"], rows.items[0].content_hash);
    assert_eq!(refs[1]["content_hash"], rows.items[1].content_hash);
    let args: Value = serde_json::from_str(detail["data"]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(
        args["reference_images"],
        json!([rows.items[0].content_hash, rows.items[1].content_hash])
    );
}

#[tokio::test]
async fn workbench_rejects_a_malformed_reference_image_upfront() {
    let fixture = ImageFixture::new().await;
    let response = fixture
        .post(
            "/v1/images/workbench/generations",
            "test-key",
            json!({"model":"draw", "endpoint":"flux", "prompt":"draw", "images":["https://example.com/a.png"]}),
        )
        .await;
    let value = json_response(response, StatusCode::BAD_REQUEST).await;
    assert!(value["message"].as_str().unwrap().contains("data:image"));
    assert!(fixture.posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn workbench_retry_after_rotation_replaces_attachments_instead_of_stacking() {
    let fixture = ImageFixture::new().await;
    let state = &fixture.state;
    let second = "other@example.com";
    let proxy = state.accounts.usable_accounts()[0].proxy.clone();
    state
        .accounts
        .upsert(
            &serde_json::from_value(json!({
                "user":{"email":second}, "device_id":"2".repeat(64), "access_token":"fixture"
            }))
            .unwrap(),
        )
        .unwrap();
    state.accounts.set_use_status(second, "enable").unwrap();
    state
        .proxies
        .set_account_proxy_options(second, &proxy, Some(false))
        .unwrap();
    let image = format!("data:image/png;base64,{}", crate::test_images::PNG);
    let events = sse_events(
        fixture
            .post(
                "/v1/images/workbench/generations",
                "test-key",
                // 首账号 429(busy)→ 轮换 second 重试:每次尝试必须整体重赋
                // attachments,不能把上一账号的过期 fileId 叠进 wire。
                json!({"account":EMAIL, "model":"draw", "endpoint":"flux", "prompt":"busy", "images":[image]}),
            )
            .await,
    )
    .await;
    assert_eq!(events.last().unwrap().0, "completed");
    // 两个账号各自上传一次(缓存按账号隔离,不命中对方)。
    assert_eq!(fixture.registers.load(Ordering::Relaxed), 2);
    let sent = fixture.posts.lock().unwrap();
    assert_eq!(sent.len(), 2);
    // 两次尝试各自只带 1 个引用,且第 2 次必须携带第 2 个账号的新 fileId
    // (递增 id 钉死"不是残留的旧账号引用")。
    assert_eq!(
        sent[0]["messages"][0]["content"]["attachments"],
        json!([{"id":"file-reference-1", "type":"file"}])
    );
    assert_eq!(
        sent[1]["messages"][0]["content"]["attachments"],
        json!([{"id":"file-reference-2", "type":"file"}])
    );
    // 失败账号(首账号 429 未启动生图)不应残留 Vision 幽灵记录,只记录最终
    // 执行生图的 second 账号。
    let id = events.last().unwrap().1["request_id"].as_str().unwrap();
    let rows = state
        .vision
        .list((1, 10), Some("vision"), None, Some(id))
        .unwrap();
    assert_eq!(rows.total, 1);
    assert_eq!(rows.items[0].account_email, second);
}

#[tokio::test]
async fn workbench_renews_expired_token_during_reference_upload_and_reuses_it_for_generation() {
    let fixture = ImageFixture::new().await;
    let state = &fixture.state;
    let proxy = state.accounts.usable_accounts()[0].proxy.clone();
    state
        .accounts
        .upsert(
            &serde_json::from_value(json!({
                "user":{"email":EMAIL},
                "device_id":"1".repeat(64),
                "access_token":"expired",
                "refresh_token":"refresh-old"
            }))
            .unwrap(),
        )
        .unwrap();
    state.accounts.set_use_status(EMAIL, "enable").unwrap();
    state
        .proxies
        .set_account_proxy_options(EMAIL, &proxy, Some(false))
        .unwrap();
    let image = format!("data:image/png;base64,{}", crate::test_images::PNG);
    let events = sse_events(
        fixture
            .post(
                "/v1/images/workbench/generations",
                "test-key",
                json!({"account":EMAIL, "model":"draw", "endpoint":"flux", "prompt":"edit", "images":[image]}),
            )
            .await,
    )
    .await;
    assert_eq!(events.last().unwrap().0, "completed", "{events:?}");
    // 续期后的新 token 必须原地写回 account,后续 generate_image 直接一次通过
    // (不会再拿着旧 token 打 401)。
    assert_eq!(fixture.registers.load(Ordering::Relaxed), 1);
    assert_eq!(fixture.posts.lock().unwrap().len(), 1);
    assert_eq!(
        state.accounts.get(EMAIL).unwrap().unwrap().access_token,
        "rca_renewed"
    );
}

#[tokio::test]
async fn workbench_rejects_reference_images_on_model_without_vision_or_over_count_upfront() {
    let fixture = ImageFixture::new().await;
    let image = format!("data:image/png;base64,{}", crate::test_images::PNG);
    // unnamed 模型仅声明 image_generation:true,无 abilities.vision:带参考图前置 400。
    let response = fixture
        .post(
            "/v1/images/workbench/generations",
            "test-key",
            json!({"model":"unnamed", "endpoint":"flux", "prompt":"edit", "images":[image.clone()]}),
        )
        .await;
    let value = json_response(response, StatusCode::BAD_REQUEST).await;
    assert!(value["message"].as_str().unwrap().contains("视觉"));
    assert!(fixture.posts.lock().unwrap().is_empty());

    // 超张数上限(> MAX_REFERENCE_IMAGES):前置 400,不静默降级。
    let too_many = vec![image; crate::server::constants::MAX_REFERENCE_IMAGES + 1];
    let response = fixture
        .post(
            "/v1/images/workbench/generations",
            "test-key",
            json!({"model":"draw", "endpoint":"flux", "prompt":"edit", "images":too_many}),
        )
        .await;
    let value = json_response(response, StatusCode::BAD_REQUEST).await;
    assert!(value["message"].as_str().unwrap().contains("最多"));
    assert!(fixture.posts.lock().unwrap().is_empty());
}

#[tokio::test]
async fn workbench_rejects_unsupported_reference_formats_upfront() {
    let fixture = ImageFixture::new().await;
    // AVIF 能通过 data URL 解码,但不在 VISION_FORMATS 内:前置 400,
    // 零上游调用(此前该错误要到流内选号后才报,已发 started/waiting)。
    let avif = format!("data:image/avif;base64,{}", crate::test_images::PNG);
    let response = fixture
        .post(
            "/v1/images/workbench/generations",
            "test-key",
            json!({"model":"draw", "endpoint":"flux", "prompt":"draw", "images":[avif]}),
        )
        .await;
    let value = json_response(response, StatusCode::BAD_REQUEST).await;
    assert!(value["message"].as_str().unwrap().contains("image/avif"));
    assert!(value["message"].as_str().unwrap().contains("image/png"));
    assert!(fixture.posts.lock().unwrap().is_empty());
}
