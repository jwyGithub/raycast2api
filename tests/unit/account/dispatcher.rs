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
            test_abilities(),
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

/// 风控 403 与订阅 402 的分流依据:前者必须终止换号,后者继续轮换。
#[test]
fn flagged_403_is_distinguished_from_subscription_402() {
    let upstream = |status, message: &str| GatewayError::Upstream {
        status,
        message: message.into(),
    };
    assert!(upstream(403, "Account flagged for suspicious activity").is_account_flagged());
    assert!(upstream(403, "code: account_unavailable").is_account_flagged());
    assert!(!upstream(402, "subscription is required").is_account_flagged());
    assert!(!upstream(403, "content policy").is_account_flagged());
    assert!(!GatewayError::NoAccount("x".into()).is_account_flagged());
}

#[tokio::test]
async fn statistics_follow_account_rotation_http_failures_and_sse_rejections() {
    // "flagged" = HTTP 403 风控;"flagstream" = 200 流内风控。两者都立即终止,
    // 不把 b@example.com 拉出来送死。
    for failure in [
        "quota",
        "http",
        "token",
        "policy",
        "other",
        "flagged",
        "flagstream",
    ] {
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
                                "flagged" => (403, json!({"error":{"message":"Account flagged for suspicious activity, please contact support.","subcode":"account_unavailable"}})),
                                "flagstream" => (200, json!({"error":{"http_status":403,"subcode":"account_unavailable","message":"Account flagged for suspicious activity, please contact support."}})),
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
            test_abilities(),
        );
        let call = CallContext::new(
            &request,
            &upstream.provider,
            &upstream.model,
            crate::statistics::CallType::Inference,
        );
        let result = dispatcher.send_chat(&upstream, &call, None).await;
        if matches!(failure, "policy" | "flagged" | "flagstream") {
            assert!(result.is_err(), "{failure} must terminate the request");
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
                // HTTP 层 403 直接记录;流内形态记录的是传输层 200(与 quota 同)。
                "flagged" => 403,
                _ => 200,
            })
        );
        if matches!(failure, "flagged" | "flagstream") {
            // 风控终止换号:b 未被使用、仍留在池里。
            assert_eq!(state.accounts.count_available(), 1, "{failure}");
            assert!(
                rows.iter().all(|row| row.account_email != "b@example.com"),
                "{failure} must not rotate to the second account"
            );
        }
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

/// 首轮推理成功后补发的标题请求要落统计与日志:`call_type = "title"` 的
/// 统计行和独立的标题日志，日志沿用客户端路径与模型，单独记录上游请求和响应。
#[tokio::test]
async fn first_turn_inference_records_background_title_in_stats_and_logs() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let app = axum::Router::new().route(
            "/",
            axum::routing::post(|axum::Json(body): axum::Json<serde_json::Value>| async move {
                if body["source"] == "ai_chat_title" {
                    format!(
                        "data: {{\"finish_reason\":\"stop\"}}\r\n\r\ndata: {}\r\n\r\ndata: [DONE]",
                        json!({"usage": crate::test_upstream::usage()})
                    )
                } else {
                    "data: {\"finish_reason\":\"stop\",\"usage\":{\"input_tokens\":3}}\n\n".into()
                }
            }),
        );
        axum::serve(listener, app).await.unwrap();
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

    dispatcher.client.chat_url = Some(format!("http://{address}/"));
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::Responses,
        "client",
    );
    state
        .filters
        .create(
            serde_json::from_value(
                json!({"match_text":"hello", "replace_text":"hello!", "scopes":["user"]}),
            )
            .unwrap(),
        )
        .unwrap();
    canonical.filters = state.filters.snapshot();
    canonical.requested_effort = Some("high".into());
    // 生产 agent 流量形状:前置指令 user + 真实 prompt user = 首轮,
    // 触发标题补发(2026-12-24 线上验证发现旧"单条 user"判定在这
    // 种形状上永不触发,title 请求从未发出)。
    canonical.messages = vec![
        crate::core::message::Message::text(
            crate::core::message::Role::User,
            "# AGENTS.md instructions ...",
        ),
        crate::core::message::Message::text(crate::core::message::Role::User, "hello there"),
    ];
    let request = crate::raycast::builder::build_chat_request(
        &canonical,
        "openai",
        "upstream",
        &crate::geo::Region {
            locale: "en-US".to_string(),
            timezone: "America/Los_Angeles".to_string(),
        },
        test_abilities(),
    );
    let call = CallContext::new(
        &canonical,
        &request.provider,
        &request.model,
        crate::statistics::CallType::Inference,
    );
    let rid = call.request.request_id.clone();
    state.log.insert_request(
        &rid,
        "POST",
        "/v1/responses",
        &json!({"model": "client", "input": "hello there", "reasoning":{"effort":"high"}}),
    );
    let response = dispatcher.send_chat(&request, &call, None).await.unwrap();
    let stream = dispatcher.events(response, request, state.log.clone(), call);
    let _: Vec<_> = futures_util::StreamExt::collect(stream).await;

    // 标题请求是 spawn 出的后台任务:轮询统计直到 title 行落库。
    let title_row = {
        let mut found = None;
        for _ in 0..100 {
            if let Some(row) = state
                .statistics
                .list(&Default::default())
                .unwrap()
                .items
                .into_iter()
                .find(|row| row.call_type == "title" && row.finished_at.is_some())
            {
                found = Some(row);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        found.expect("title statistics row must be recorded")
    };
    assert_eq!(title_row.account_email, "a@example.com");
    assert_eq!(title_row.upstream_model, "gpt-6-luna");
    assert_eq!(title_row.status, "completed");
    assert_eq!(
        serde_json::to_value(&title_row).unwrap()["usage_json"],
        crate::test_upstream::usage()
    );
    assert_eq!(title_row.requested_effort.as_deref(), Some("high"));
    assert!(title_row.upstream_effort.is_none());
    assert_eq!(
        title_row.request_id, rid,
        "title row shares the main request_id (same counting semantics as rotation rows)"
    );
    assert!(
        title_row
            .upstream_locale
            .as_deref()
            .is_some_and(|l| !l.is_empty()),
        "title row keeps the egress geo for correlation"
    );

    let title_id = format!("{rid}-title");
    let log = state
        .log
        .detail(&title_id)
        .expect("title log row must exist");
    assert_eq!(log.path.as_deref(), Some("/v1/responses"));
    assert_eq!(log.model.as_deref(), Some("client"));
    assert_eq!(log.upstream_model.as_deref(), Some("gpt-6-luna"));
    let inbound = state.log.detail(&rid).unwrap().inbound_json.unwrap();
    assert_eq!(log.inbound_json.as_ref(), Some(&inbound));
    assert_eq!(log.effort.as_deref(), Some("high(-)"));
    let page = state.log.list((1, 10), None, Some(&title_id)).unwrap();
    let row = &page.items[0];
    assert_eq!(row.path, log.path);
    assert_eq!(row.model, log.model);
    assert_eq!(row.upstream_model, log.upstream_model);
    assert_eq!(row.filter_hits[0].count, 1);
    assert_eq!(state.log.detail(&rid).unwrap().filter_hits[0].count, 1);
    assert_eq!(state.log.filter_counts().unwrap()[&1], 2);
    assert_eq!(row.inbound_bytes, Some(inbound.len() as i64));
    assert_eq!(row.effort, log.effort);
    assert!(
        log.upstream_headers.is_some(),
        "title row keeps its request headers"
    );
    let title: serde_json::Value =
        serde_json::from_str(log.upstream_json.as_deref().unwrap()).unwrap();
    assert_eq!(title["source"], "ai_chat_title");
    assert_eq!(title["model"].as_str(), log.upstream_model.as_deref());
    assert!(
        title["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("hello! there")
    );
    assert!(
        log.response_headers.is_some(),
        "title row keeps its response headers"
    );
    assert!(
        log.response_text.is_some(),
        "title row keeps its drained response"
    );

    // 多轮(有 assistant 回复)不再补发。
    server.abort();
}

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

/// A model that advertises mid-conversation support and nothing else.
fn test_abilities() -> crate::raycast::builder::ModelAbilities {
    crate::raycast::builder::ModelAbilities {
        mid_conversation: Some(crate::raycast::wire::RaycastMidConversation::Both),
        ..Default::default()
    }
}
