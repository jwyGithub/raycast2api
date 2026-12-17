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
                json!({"account":EMAIL, "model":"draw", "endpoint":"flux", "prompt":"busy"}),
            )
            .await,
    )
    .await;
    assert_eq!(
        events[2].1,
        json!({"stage":"waiting", "attempt":2, "account":second})
    );
    assert_eq!(events.last().unwrap().0, "completed");
    assert_eq!(fixture.posts.lock().unwrap().len(), 2);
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
    let sent = fixture.posts.lock().unwrap();
    let message = &sent[0]["messages"][0];
    assert_eq!(message["content"]["text"], "edit this");
    assert_eq!(
        message["content"]["attachments"],
        json!([
            {"id":"file-reference", "type":"file"},
            {"id":"file-reference", "type":"file"}
        ])
    );
    // 上传只发生一次(第二张同内容命中 fileId 缓存,注册计数 1),没有
    // 多余的上游调用。
    assert_eq!(sent.len(), 1);
    assert_eq!(fixture.registers.load(Ordering::Relaxed), 1, "cache hit must not re-register");
    // 参考图按识图记录落盘(便于在 Vision 管理回看本次生图用了什么图);
    // 每张参考图一行,同内容共享同一落盘文件。
    let id = events.last().unwrap().1["request_id"].as_str().unwrap();
    let rows = state
        .vision
        .list((1, 10), Some("vision"), Some(EMAIL), Some(id))
        .unwrap();
    assert_eq!(rows.total, 2);
    assert_eq!(rows.items[0].media_type, "image/png");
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
    // 两个尝试的 wire 都只带 1 个引用,且来自当次上传(同 mock id,但
    // 数量必须恰为 1 —— 叠加缺陷会让它变成 2)。
    for attempt in sent.iter() {
        assert_eq!(
            attempt["messages"][0]["content"]["attachments"],
            json!([{"id":"file-reference", "type":"file"}])
        );
    }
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
