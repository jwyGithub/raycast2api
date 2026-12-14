use super::*;
use futures_util::StreamExt;
use serde_json::json;

/// 测试用的合法 device_id(64 位小写 hex)。
const TEST_DEVICE_ID: &str = "1111111111111111111111111111111111111111111111111111111111111111";

fn sse(value: serde_json::Value) -> RaycastSseError {
    serde_json::from_value(value).unwrap()
}

/// 缓存集成:同账号同会话同内容图片只上传一次(mock 注册计数),第二轮
/// 命中缓存零上传;换会话或换账号不命中。走真实 FileIdCache(:memory:)。
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn upload_attachments_caches_file_ids_per_account_and_thread() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let registers = Arc::new(AtomicUsize::new(0));
    let counter = registers.clone();
    // mock 上游:POST /register 返回注册 id(presigned PUT 指回本 mock 的
    // /put),PUT /put 返回 200 —— upload_file 两个请求都得成功才算上传
    // 完成。
    let server = tokio::spawn(async move {
        let put_url = format!("http://{address}/put");
        axum::serve(
            listener,
            axum::Router::new()
                .route(
                    "/register",
                    axum::routing::post(move || {
                        counter.fetch_add(1, Ordering::Relaxed);
                        let put_url = put_url.clone();
                        async move {
                            (
                                axum::http::StatusCode::OK,
                                json!({
                                    "id": "file-cached",
                                    "direct_upload": {
                                        "url": put_url,
                                        "headers": {}
                                    }
                                })
                                .to_string(),
                            )
                        }
                    }),
                )
                .route(
                    "/put",
                    axum::routing::any(|| async { axum::http::StatusCode::OK }),
                ),
        )
        .await
        .unwrap();
    });
    let state = crate::server::state::compact_test_state();
    state
        .accounts
        .upsert(
            &serde_json::from_value(json!({
                "user":{"email":"a@example.com"},
                "device_id":TEST_DEVICE_ID,
                "access_token":"tok"
            }))
            .unwrap(),
        )
        .unwrap();
    state
        .accounts
        .set_use_status("a@example.com", "enable")
        .unwrap();
    let mut dispatcher = state.dispatcher.clone();

    dispatcher.client.files_url = Some(format!("http://{address}/register"));

    let png = |seed: u8| crate::core::message::Attachment::Inline {
        media_type: "image/png".into(),
        data: vec![0x89, b'P', seed],
    };
    let build = || {
        let mut canonical = crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::ChatCompletions,
            "client",
        );
        // 带图 user 消息占 message_index 0,与 pending_uploads 对齐。
        canonical.messages = vec![crate::core::message::Message::with_attachments(
            crate::core::message::Role::User,
            "look",
            vec![png(1)],
        )];
        let mut request = crate::raycast::builder::build_chat_request(
            &canonical,
            "openai",
            "m",
            &crate::geo::Region {
                locale: "en-US".into(),
                timezone: "UTC".into(),
            },
            false,
        );
        request.image_formats = vec!["image/png".into()];
        request
    };
    let account = state.accounts.get("a@example.com").unwrap().unwrap();
    // upload 走 Got 通道，request_channels 要求已选号;用 for_account
    // 生成 Direct 路由的客户端(与 send_chat 内部一致)。
    let upload_client = dispatcher.client.for_account(&account).unwrap();
    let upload_client = &upload_client;
    let call = crate::statistics::CallContext::new(
        &crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::ChatCompletions,
            "client",
        ),
        "openai",
        "m",
        crate::statistics::CallType::Inference,
    );

    // 第一轮:真实上传,写缓存。
    let mut first = build();
    dispatcher
        .upload_attachments(upload_client, &mut first, &account, TEST_DEVICE_ID, &call)
        .await;
    assert_eq!(registers.load(Ordering::Relaxed), 1, "first turn uploads");
    assert_eq!(
        first.messages[0].content.attachments.as_ref().unwrap()[0].id,
        "file-cached"
    );

    // 第二轮:同内容 → 缓存命中,零注册调用。
    let mut second = build();
    dispatcher
        .upload_attachments(upload_client, &mut second, &account, TEST_DEVICE_ID, &call)
        .await;
    assert_eq!(
        registers.load(Ordering::Relaxed),
        1,
        "cache hit must not re-register"
    );
    assert_eq!(
        second.messages[0].content.attachments.as_ref().unwrap()[0].id,
        "file-cached"
    );

    // 不同内容:缓存未命中,再次上传。
    let mut third = build();
    third.pending_uploads[0].attachment = png(2);
    dispatcher
        .upload_attachments(upload_client, &mut third, &account, TEST_DEVICE_ID, &call)
        .await;
    assert_eq!(registers.load(Ordering::Relaxed), 2, "new content uploads");
    server.abort();
}

#[test]
fn classify_maps_each_in_stream_error_to_one_account_action() {
    let reaction = |value| classify(&sse(value), "m");
    assert!(matches!(
        reaction(json!({"code":"content_policy_blocked","http_status":403})),
        StreamReaction::Abort { .. }
    ));
    // 限额:retry_after 被夹到配置的上下限内。
    assert!(matches!(
        reaction(json!({"http_status":429,"retry_after":999})),
        StreamReaction::Cooldown { secs: 999, .. }
    ));
    assert!(matches!(
        reaction(json!({"http_status":429,"retry_after":5})),
        StreamReaction::Cooldown { secs, .. } if secs == MIN_COOLDOWN_SECS
    ));
    assert!(matches!(
        reaction(json!({"http_status":429,"retry_after":30 * 60 * 60})),
        StreamReaction::Cooldown { secs, .. } if secs == MAX_COOLDOWN_SECS
    ));
    assert!(matches!(
        reaction(json!({"http_status":429})),
        StreamReaction::Cooldown { secs, .. } if secs == DEFAULT_COOLDOWN_SECS.clamp(MIN_COOLDOWN_SECS, MAX_COOLDOWN_SECS)
    ));
    assert!(matches!(
        reaction(json!({"http_status":403,"subcode":"account_unavailable"})),
        StreamReaction::Remove { .. }
    ));
    assert!(matches!(
        reaction(json!({"http_status":402})),
        StreamReaction::Remove { .. }
    ));
    assert!(matches!(
        reaction(json!({"http_status":502,"message":"other"})),
        StreamReaction::PassThrough
    ));
}

#[test]
fn dead_account_http_errors_are_recognised() {
    let upstream = |status, message: &str| GatewayError::Upstream {
        status,
        message: message.into(),
    };
    assert!(upstream(402, "x").is_account_dead());
    assert!(upstream(403, "Account flagged for suspicious activity").is_account_dead());
    assert!(!upstream(500, "boom").is_account_dead());
    assert!(!GatewayError::NoAccount("x".into()).is_account_dead());
}

#[tokio::test]
async fn statistics_follow_account_rotation_http_failures_and_sse_rejections() {
    for failure in ["quota", "http", "token", "policy", "other"] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().route("/", axum::routing::post(
                    move |headers: axum::http::HeaderMap| async move {
                        if headers.get("authorization").unwrap() == "Bearer first" {
                            let (status, payload) = match failure {
                                "quota" => (200, json!({"error":{"http_status":429,"message":"quota"},"usage":{"total_cost":0.1}})),
                                "http" => (402, json!({"error":"subscription is required"})),
                                "token" => (401, json!({"error":"invalid token"})),
                                "policy" => (200, json!({"error":{"http_status":403,"code":"content_policy_blocked","message":"blocked"}})),
                                _ => (200, json!({"error":{"http_status":502,"message":"other"}})),
                            };
                            (axum::http::StatusCode::from_u16(status).unwrap(), format!("data: {payload}\n\n"))
                        } else {
                            (axum::http::StatusCode::OK, "data: {\"finish_reason\":\"stop\",\"usage\":{\"input_tokens\":3,\"total_credits\":2.5}}\n\n".into())
                        }
                    }
                ))).await.unwrap();
        });
        let state = crate::server::state::compact_test_state();
        for (email, token) in [("a@example.com", "first"), ("b@example.com", "second")] {
            state
                    .accounts
                    .upsert(
                        &serde_json::from_value(
                            json!({"user":{"email":email},"device_id":TEST_DEVICE_ID,"access_token":token}),
                        )
                        .unwrap(),
                    )
                    .unwrap();
            state.accounts.set_use_status(email, "enable").unwrap();
        }
        let mut dispatcher = state.dispatcher.clone();

        dispatcher.client.chat_url = Some(format!("http://{address}/"));
        let request = crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::Responses,
            "client",
        );
        let upstream = crate::raycast::builder::build_chat_request(
            &request,
            "openai",
            "upstream",
            &crate::geo::Region {
                locale: "zh-CN".to_string(),
                timezone: "Asia/Shanghai".to_string(),
            },
            false,
        );
        let call = CallContext::new(
            &request,
            &upstream.provider,
            &upstream.model,
            crate::statistics::CallType::Inference,
        );
        let result = dispatcher.send_chat(&upstream, &call, None).await;
        if failure == "policy" {
            assert!(result.is_err());
        } else {
            let stream = dispatcher.events(result.unwrap(), upstream, state.log.clone(), call);
            let _: Vec<_> = stream.collect().await;
        }
        let rows = state.statistics.list(&Default::default()).unwrap().items;
        let rotated = matches!(failure, "quota" | "http" | "token");
        assert_eq!(rows.len(), if rotated { 2 } else { 1 }, "{failure}");
        let failed = rows
            .iter()
            .find(|row| row.account_email == "a@example.com")
            .unwrap();
        assert_eq!(failed.status, "failed", "{failure}");
        assert!(failed.finished_at.is_some());
        assert_eq!(
            failed.http_status,
            Some(match failure {
                "http" => 402,
                "token" => 401,
                _ => 200,
            })
        );
        if failure == "quota" {
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(failed.usage_json.as_ref().unwrap())
                    .unwrap()["total_cost"],
                0.1
            );
        }
        if rotated {
            let completed = rows
                .iter()
                .find(|row| row.account_email == "b@example.com")
                .unwrap();
            assert_eq!(completed.status, "completed");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(completed.usage_json.as_ref().unwrap())
                    .unwrap()["total_credits"],
                2.5
            );
            assert_eq!(failed.request_id, completed.request_id);
        }
        server.abort();
    }
}

/// `fetch_models` 现在做换号:第一个账号被上游拒绝(402)时用下一个账号成功。
#[tokio::test]
async fn fetch_models_rotates_past_dead_account() {
    let _ = json!({});
    let state = crate::server::state::compact_test_state();
    for (email, token) in [("a@example.com", "first"), ("b@example.com", "second")] {
        state
            .accounts
            .upsert(
                &serde_json::from_value(
                    json!({"user":{"email":email},"device_id":TEST_DEVICE_ID,"access_token":token}),
                )
                .unwrap(),
            )
            .unwrap();
        state.accounts.set_use_status(email, "enable").unwrap();
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route(
                "/",
                axum::routing::get(|headers: axum::http::HeaderMap| async move {
                    if headers.get("authorization").unwrap() == "Bearer first" {
                        (
                            axum::http::StatusCode::PAYMENT_REQUIRED,
                            "subscription is required".to_string(),
                        )
                    } else {
                        (
                            axum::http::StatusCode::OK,
                            json!({"models":[{"id":"m","model":"m","provider":"openai"}]})
                                .to_string(),
                        )
                    }
                }),
            ),
        )
        .await
        .unwrap();
    });
    let mut dispatcher = state.dispatcher.clone();

    dispatcher.client.models_url = Some(format!("http://{address}/"));
    let models = dispatcher.fetch_models().await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(state.accounts.count_available(), 1);
    server.abort();
}
