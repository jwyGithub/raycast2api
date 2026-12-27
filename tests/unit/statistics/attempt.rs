use super::*;
use crate::core::request::CanonicalRequest;
use crate::statistics::wire::ListParams;
use crate::test_upstream::{upstream_fixture, usage};
use crate::{
    core::{event::CanonicalEvent, protocol::Protocol},
    protocol::{InboundAdapter, messages::MessagesInbound, responses::ResponsesInbound},
    raycast::builder::build_chat_request,
    server::{build_router, state::compact_test_state},
    storage::db::Db,
};
use axum::{
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request},
    http::StatusCode,
};
use futures_util::StreamExt;
use serde_json::json;
use std::net::SocketAddr;
use tower::ServiceExt;

fn call(request_id: &str, kind: CallType) -> CallContext {
    let mut request = CanonicalRequest::new(Protocol::Responses, "client-model");
    request.requested_effort = Some("max".into());
    let mut call = CallContext::new(&request, "openai", "upstream-model", kind);
    call.request.request_id = request_id.into();
    call.request.requested_at = 0;
    call
}

fn response(attempt: Arc<Attempt>, payloads: &[Value]) -> reqwest::Response {
    let body: String = payloads
        .iter()
        .map(|value| format!("data: {value}\n\n"))
        .collect();
    let mut response = reqwest::Response::from(
        axum::http::Response::builder()
            .status(200)
            .body(reqwest::Body::from(body))
            .unwrap(),
    );
    attempt.set_http_status(200);
    response.extensions_mut().insert(attempt);
    response
}

#[test]
fn idempotent_completion_retains_costs_and_is_independent_of_log_cleanup() {
    use diesel::{RunQueryDsl, connection::SimpleConnection};
    let db = Db::open(":memory:").unwrap();
    let log = crate::log::store::RequestLogStore::new(db.clone());
    let store = Arc::new(StatisticsStore::new(db.clone()));
    let context = call("same-request", CallType::Compact);
    store
        .start("summary", &context, Some("summary@example.com"))
        .unwrap();
    assert!(
        store
            .start("summary", &context, Some("other@example.com"))
            .is_err()
    );
    store
        .finish(
            "summary",
            &Terminal {
                status: "completed".into(),
                http_status: Some(200),
                error: None,
                usage: Some(usage()),
                amounts: None,
            },
            None,
        )
        .unwrap();
    store
        .finish(
            "summary",
            &Terminal {
                status: "failed".into(),
                http_status: Some(500),
                error: Some("duplicate".into()),
                usage: None,
                amounts: None,
            },
            None,
        )
        .unwrap();
    store
        .start(
            "inference",
            &call("same-request", CallType::Inference),
            Some("main@example.com"),
        )
        .unwrap();
    db.lock()
        .batch_execute(
            "INSERT INTO request_logs(request_id, created_at) VALUES ('same-request', 0)",
        )
        .unwrap();
    assert_eq!(log.cleanup_expired(), 1);
    let row = store.detail("summary").unwrap().unwrap();
    assert_eq!(row.status, "completed");
    assert_eq!(row.account_email, "summary@example.com");
    let json = serde_json::to_value(row).unwrap();
    assert_eq!(json["usage_json"], usage());
    assert_eq!(json["requested_at"], "1970-01-01 08:00:00");
    assert_eq!(store.list(&ListParams::default()).unwrap().total, 2);
    assert_eq!(store.interrupt_unfinished().unwrap(), 1);
    assert_eq!(store.interrupt_unfinished().unwrap(), 0);
    let unfinished = store.detail("inference").unwrap().unwrap();
    assert_eq!(unfinished.status, "interrupted");
    assert!(unfinished.usage_json.is_none());
    assert!(store.detail("missing").unwrap().is_none());
    diesel::sql_query("DROP TABLE statistics")
        .execute(&mut *db.lock())
        .unwrap();
    assert!(store.detail("summary").is_err());
}

#[test]
fn schema_migration_preserves_existing_statistics() {
    use diesel::connection::SimpleConnection;

    let db = Db::open(":memory:").unwrap();
    let store = StatisticsStore::new(db.clone());
    store
        .start(
            "legacy",
            &call("request", CallType::Inference),
            Some("a@example.com"),
        )
        .unwrap();
    db.lock()
        .batch_execute(
            "DROP INDEX idx_statistics_session;
             ALTER TABLE statistics DROP COLUMN client_session;
             ALTER TABLE statistics DROP COLUMN upstream_locale;
             ALTER TABLE statistics DROP COLUMN upstream_timezone;",
        )
        .unwrap();

    let migrated = StatisticsStore::new(db.clone());
    let row = migrated.detail("legacy").unwrap().unwrap();
    assert_eq!(row.request_id, "request");
    assert_eq!(row.account_email, "a@example.com");
    assert!(row.upstream_locale.is_none());
    assert!(row.upstream_timezone.is_none());
    assert!(row.client_session.is_none());
    assert_eq!(
        StatisticsStore::new(db)
            .list(&ListParams::default())
            .unwrap()
            .total,
        1
    );
}

/// 旧约束表(CHECK 无 'title')→ 重建:数据原样保留、title 可插入、全部
/// 索引(含重建时随旧表消失的)补回。这是启动时对线上 store.db 跑的路径。
#[test]
fn check_constraint_rebuild_preserves_rows_indexes_and_accepts_title() {
    use diesel::{RunQueryDsl, connection::SimpleConnection};

    let db = Db::open(":memory:").unwrap();
    // 先按当前 SCHEMA 建库、写两行数据,再把表换回旧约束形态(模拟升级前
    // 的线上库:旧 CHECK + 尾部三列)。
    let store = StatisticsStore::new(db.clone());
    store
        .start(
            "legacy-a",
            &call("request-a", CallType::Inference),
            Some("a@example.com"),
        )
        .unwrap();
    store
        .start(
            "legacy-b",
            &call("request-b", CallType::Compact),
            Some("b@example.com"),
        )
        .unwrap();
    let old_sql = diesel::select(diesel::dsl::sql::<diesel::sql_types::Text>(
        "(SELECT sql FROM sqlite_master WHERE type='table' AND name='statistics')",
    ))
    .first::<String>(&mut *db.lock())
    .unwrap();
    let legacy_sql = old_sql.replace(
        "CHECK(call_type IN ('inference', 'compact', 'title'))",
        "CHECK(call_type IN ('inference', 'compact'))",
    );
    assert_ne!(legacy_sql, old_sql, "test premise: constraint rewritten");
    db.lock()
        .batch_execute(&format!(
            "ALTER TABLE statistics RENAME TO statistics_data;
             {legacy_sql};
             INSERT INTO statistics
                (id, request_id, api_key, api_key_masked, requested_at, started_at, finished_at,
                 request_ip, account_email, requested_model, upstream_provider, upstream_model,
                 requested_effort, requested_thinking_json, upstream_effort, call_type, status,
                 http_status, error_message, usage_json, upstream_locale, upstream_timezone,
                 client_session)
             SELECT id, request_id, api_key, api_key_masked, requested_at, started_at, finished_at,
                 request_ip, account_email, requested_model, upstream_provider, upstream_model,
                 requested_effort, requested_thinking_json, upstream_effort, call_type, status,
                 http_status, error_message, usage_json, upstream_locale, upstream_timezone,
                 client_session
             FROM statistics_data;
             DROP TABLE statistics_data;"
        ))
        .unwrap();
    drop(store);

    // 启动迁移:重建 + 索引补齐。
    let migrated = StatisticsStore::new(db.clone());
    for (id, expected_type, expected_email) in [
        ("legacy-a", "inference", "a@example.com"),
        ("legacy-b", "compact", "b@example.com"),
    ] {
        let row = migrated.detail(id).unwrap().unwrap();
        assert_eq!(row.call_type, expected_type, "{id} preserved");
        assert_eq!(row.account_email, expected_email, "{id} preserved");
    }
    // 'title' 现在可插入(重建后的约束接受)。
    migrated
        .start(
            "title-row",
            &call("request-title", CallType::Title),
            Some("a@example.com"),
        )
        .unwrap();
    let row = migrated.detail("title-row").unwrap().unwrap();
    assert_eq!(row.call_type, "title");
    // 全部索引存在(重建丢表连带丢索引,SCHEMA 必须补回)。
    #[derive(diesel::QueryableByName)]
    struct IndexRow {
        #[diesel(sql_type = diesel::sql_types::Text)]
        name: String,
    }
    let indexes: Vec<String> = diesel::dsl::sql_query(
        "SELECT name FROM sqlite_master WHERE type='index' AND tbl_name='statistics'",
    )
    .load::<IndexRow>(&mut *db.lock())
    .unwrap()
    .into_iter()
    .map(|row| row.name)
    .collect();
    for expected in [
        "idx_statistics_session",
        "idx_statistics_requested_at",
        "idx_statistics_started_at",
        "idx_statistics_request_id",
        "idx_statistics_account",
        "idx_statistics_model",
        "idx_statistics_upstream_model",
        "idx_statistics_key",
    ] {
        assert!(
            indexes.iter().any(|name| name == expected),
            "missing index {expected} after rebuild (have: {indexes:?})"
        );
    }
}

#[test]
fn original_effort_and_thinking_survive_protocol_normalization() {
    let request = MessagesInbound::parse(
        serde_json::from_value(json!({
            "model":"anthropic-claude-test-think","messages":[{"role":"user","content":"hi"}],
            "output_config":{"effort":"max"},"thinking":{"type":"enabled","budget_tokens":32000}
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(request.requested_effort.as_deref(), Some("max"));
    assert_eq!(request.reasoning_effort.unwrap().as_str(), "xhigh");
    assert_eq!(request.requested_thinking.unwrap()["budget_tokens"], 32000);
    let request = ResponsesInbound::parse(
        serde_json::from_value(json!({
            "model":"anthropic-claude-test-think","input":"hi","reasoning":{"effort":"max"}
        }))
        .unwrap(),
    )
    .unwrap();
    assert_eq!(request.requested_effort.as_deref(), Some("max"));
}

#[tokio::test]
async fn costs_settle_before_terminal_delta_and_survive_response_peeking() {
    let state = compact_test_state();
    let context = call("finish", CallType::Inference);
    let attempt =
        Attempt::start(state.statistics.clone(), &context, Some("a@example.com")).unwrap();
    let response = response(
        attempt,
        &[json!({"text":"done","finish_reason":"stop","usage":usage()})],
    );
    let (error, response) =
        crate::raycast::peek::peek_first_payload(response, std::time::Duration::from_secs(1)).await;
    assert!(error.is_none());
    assert_eq!(
        state.statistics.list(&ListParams::default()).unwrap().items[0].status,
        "completed"
    );
    let upstream = build_chat_request(
        &CanonicalRequest::new(Protocol::Responses, "m"),
        "openai",
        "m",
        &crate::geo::test_region(),
        test_abilities(),
    );
    let events = state
        .dispatcher
        .events(response, upstream, state.log.clone(), context);
    let mut events = Box::pin(events);
    assert_eq!(
        events.next().await,
        Some(CanonicalEvent::TextDelta("done".into()))
    );
    let row = state
        .statistics
        .list(&ListParams::default())
        .unwrap()
        .items
        .remove(0);
    assert_eq!(row.status, "completed");
    assert_eq!(
        serde_json::from_str::<Value>(&row.usage_json.unwrap()).unwrap(),
        usage()
    );
    drop(events);
    assert_eq!(
        state.statistics.list(&ListParams::default()).unwrap().items[0].status,
        "completed"
    );
}

#[tokio::test]
async fn finish_without_usage_waits_for_trailing_usage_before_settlement() {
    let state = compact_test_state();
    let mut context = call("late-usage", CallType::Inference);
    context.request.managed_key_id = Some(crate::key::KeyId("managed".into()));
    let attempt =
        Attempt::start(state.statistics.clone(), &context, Some("a@example.com")).unwrap();
    let response = response(
        attempt,
        &[
            json!({"finish_reason":"stop"}),
            json!({"complete":true,"usage":usage()}),
        ],
    );
    let (_, response) =
        crate::raycast::peek::peek_first_payload(response, std::time::Duration::from_secs(1)).await;
    let upstream = build_chat_request(
        &CanonicalRequest::new(Protocol::Responses, "m"),
        "openai",
        "m",
        &crate::geo::test_region(),
        test_abilities(),
    );
    let events = state
        .dispatcher
        .events(response, upstream, state.log.clone(), context);
    let events: Vec<_> = events.collect().await;
    assert!(
        matches!(events.last(),Some(CanonicalEvent::Finish{usage: value,..}) if value.input_tokens > 0 && value.output_tokens > 0)
    );
    let row = state
        .statistics
        .list(&ListParams::default())
        .unwrap()
        .items
        .remove(0);
    assert_eq!(row.status, "completed");
    assert!(row.usage_json.unwrap().contains("total_cost"));
}

#[tokio::test]
async fn cancellation_records_unknown_usage_before_and_during_stream_polling() {
    for poll in [false, true] {
        let state = compact_test_state();
        let context = call("cancel", CallType::Inference);
        let attempt =
            Attempt::start(state.statistics.clone(), &context, Some("a@example.com")).unwrap();
        let upstream = build_chat_request(
            &CanonicalRequest::new(Protocol::Responses, "m"),
            "openai",
            "m",
            &crate::geo::test_region(),
            test_abilities(),
        );
        let mut events = Box::pin(state.dispatcher.events(
            response(attempt, &[json!({"text":"partial"})]),
            upstream,
            state.log.clone(),
            context,
        ));
        if poll {
            assert!(matches!(
                events.next().await,
                Some(CanonicalEvent::TextDelta(_))
            ));
        }
        drop(events);
        let row = state
            .statistics
            .list(&ListParams::default())
            .unwrap()
            .items
            .remove(0);
        assert_eq!(row.status, "cancelled");
        assert!(row.usage_json.is_none());
        assert!(row.finished_at.is_some());
    }
}

#[tokio::test]
async fn successful_finish_without_usage_remains_null_and_partial_usage_survives_cancellation() {
    for terminal in [false, true] {
        let state = compact_test_state();
        let context = call("unknown", CallType::Inference);
        let attempt =
            Attempt::start(state.statistics.clone(), &context, Some("a@example.com")).unwrap();
        let payload = if terminal {
            json!({"finish_reason":"stop"})
        } else {
            json!({"text":"partial","usage":usage()})
        };
        let upstream = build_chat_request(
            &CanonicalRequest::new(Protocol::Responses, "m"),
            "openai",
            "m",
            &crate::geo::test_region(),
            test_abilities(),
        );
        let mut events = Box::pin(state.dispatcher.events(
            response(attempt, &[payload]),
            upstream,
            state.log.clone(),
            context,
        ));
        assert!(events.next().await.is_some());
        drop(events);
        let row = state
            .statistics
            .list(&ListParams::default())
            .unwrap()
            .items
            .remove(0);
        assert_eq!(row.status, if terminal { "completed" } else { "cancelled" });
        if terminal {
            assert!(row.usage_json.is_none());
        } else {
            assert_eq!(
                serde_json::from_str::<Value>(&row.usage_json.unwrap()).unwrap(),
                usage()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_attempts_keep_account_and_usage_together() {
    let state = compact_test_state();
    let mut tasks = Vec::new();
    for n in 0..12 {
        let store = state.statistics.clone();
        tasks.push(tokio::spawn(async move {
            let context = call(&format!("request-{n}"), CallType::Inference);
            let attempt =
                Attempt::start(store, &context, Some(&format!("account-{n}@example.com"))).unwrap();
            tokio::task::yield_now().await;
            attempt.observe_payload(&json!({"usage":{"total_credits":n}}).to_string());
            attempt.finish("completed", None);
            attempt.finish("failed", Some("duplicate"));
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let page = state
        .statistics
        .list(&ListParams {
            page_size: Some(100),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.total, 12);
    for row in page.items {
        let n: i64 = row
            .request_id
            .strip_prefix("request-")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(row.account_email, format!("account-{n}@example.com"));
        assert_eq!(
            serde_json::from_str::<Value>(&row.usage_json.unwrap()).unwrap()["total_credits"],
            n
        );
        assert_eq!(row.status, "completed");
    }
}

async fn query(
    app: &axum::Router,
    path: &str,
    body: Value,
    authenticated: bool,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    if authenticated {
        builder = builder.header("authorization", "Bearer test-key");
    }
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn three_protocols_capture_metadata_for_streaming_and_non_streaming_requests() {
    for streaming in [false, true] {
        for (path, mut body) in [
            (
                "/v1/chat/completions",
                json!({"messages":[{"role":"user","content":"hello"}],"reasoning_effort":"xhigh"}),
            ),
            (
                "/v1/messages",
                json!({"messages":[{"role":"user","content":"hello"}],"output_config":{"effort":"max"},"thinking":{"type":"enabled","budget_tokens":32000}}),
            ),
            (
                "/v1/responses",
                json!({"input":"hello","reasoning":{"effort":"max"}}),
            ),
        ] {
            let (state, server) = upstream_fixture().await;
            body["stream"] = json!(streaming);
            body["model"] = json!("test-model");
            let mut request = Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .header("x-api-key", "test-key")
                .header("x-forwarded-for", "192.0.2.1")
                .header("x-test-repeat", "first")
                .header("x-test-repeat", "second")
                .body(Body::from(body.to_string()))
                .unwrap();
            request.extensions_mut().insert(ConnectInfo(
                "198.51.100.8:5678".parse::<SocketAddr>().unwrap(),
            ));
            let app = build_router(state.clone());
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "{path} streaming={streaming}"
            );
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            assert!(String::from_utf8_lossy(&bytes).contains("summary or answer"));
            let page = state.statistics.list(&ListParams::default()).unwrap();
            assert_eq!(page.total, 1, "{path} streaming={streaming}");
            let row = &page.items[0];
            assert_eq!(row.status, "completed");
            assert_eq!(row.request_ip.as_deref(), Some("198.51.100.8"));
            assert_eq!(row.account_email, "actual@example.com");
            assert_eq!(row.requested_model, "test-model");
            assert_eq!(row.upstream_model, "test");
            assert_eq!(
                row.requested_effort.as_deref(),
                Some(if path == "/v1/chat/completions" {
                    "xhigh"
                } else {
                    "max"
                })
            );
            assert_eq!(row.api_key.as_deref(), Some("test-key"));
            assert_ne!(row.request_id, "-");
            let (status, detail) = query(
                &app,
                "/v1/logs/detail",
                json!({"request_id":row.request_id}),
                true,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let detail = &detail["data"];
            let upstream_body: Value =
                serde_json::from_str(detail["upstream_json"].as_str().unwrap()).unwrap();
            let (status, statistic) =
                query(&app, "/v1/statistics/detail", json!({"id":row.id}), true).await;
            assert_eq!(status, StatusCode::OK);
            let statistic = &statistic["data"];
            assert_eq!(
                statistic["upstream_locale"].as_str().unwrap(),
                upstream_body["locale"].as_str().unwrap()
            );
            let timezone = statistic["upstream_timezone"].as_str().unwrap();
            assert!(
                upstream_body["additional_system_instructions"]
                    .as_str()
                    .unwrap()
                    .lines()
                    .any(|line| line.strip_prefix("  - Timezone: ") == Some(timezone))
            );
            assert!(upstream_body.get("timezone").is_none());
            let inbound = detail["inbound_headers"].as_str().unwrap();
            assert!(inbound.lines().any(|line| line == "x-api-key: test-key"));
            assert!(inbound.contains("x-test-repeat: first\nx-test-repeat: second"));
            let upstream = detail["upstream_headers"].as_str().unwrap();
            assert!(
                upstream
                    .lines()
                    .any(|line| line == "accept: application/json")
            );
            assert!(
                upstream
                    .lines()
                    .any(|line| line == "authorization: Bearer fixture-token")
            );
            assert!(
                upstream
                    .lines()
                    .filter_map(|line| line.strip_prefix("x-raycast-signature-v2: "))
                    .any(|value| !value.is_empty() && value != "[REDACTED]")
            );
            let response = detail["response_headers"].as_str().unwrap();
            assert!(response.contains("x-upstream-accept: application/json"));
            assert_eq!(
                response
                    .lines()
                    .filter(|line| line.starts_with("set-cookie: "))
                    .collect::<Vec<_>>(),
                ["set-cookie: a=secret-cookie", "set-cookie: b=secret-cookie"]
            );
            assert!(
                detail["response_text"]
                    .as_str()
                    .unwrap()
                    .contains("summary or answer")
            );
            assert_eq!(
                serde_json::from_str::<Value>(row.usage_json.as_ref().unwrap()).unwrap(),
                usage()
            );
            server.abort();
        }
    }
}

#[tokio::test]
async fn responses_summary_and_inference_share_request_but_keep_separate_usage() {
    for streaming in [false, true] {
        let (state, server) = upstream_fixture().await;
        let body = json!({"model":"test-model","stream":streaming,"reasoning":{"effort":"max"},"input":[
            {"role":"assistant","content":"x".repeat(90_000)},
            {"role":"user","content":"current task"}
        ]});
        let request = Request::builder()
            .method("POST")
            .uri("/v1/responses")
            .header("content-type", "application/json")
            .header("x-api-key", "test-key")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = build_router(state.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        let page = state.statistics.list(&ListParams::default()).unwrap();
        assert_eq!(page.total, 2, "streaming={streaming}");
        assert_eq!(
            page.items
                .iter()
                .filter(|row| row.call_type == "compact")
                .count(),
            1
        );
        assert_eq!(
            page.items
                .iter()
                .filter(|row| row.call_type == "inference")
                .count(),
            1
        );
        assert_eq!(page.items[0].request_id, page.items[1].request_id);
        assert_eq!(page.items[0].api_key, page.items[1].api_key);
        assert!(page.items[0].api_key.is_some());
        assert_eq!(page.items[0].requested_at, page.items[1].requested_at);
        for row in page.items {
            assert_eq!(row.status, "completed");
            assert_eq!(row.requested_effort.as_deref(), Some("max"));
            assert_eq!(
                serde_json::from_str::<Value>(row.usage_json.as_ref().unwrap()).unwrap(),
                usage()
            );
        }
        server.abort();
    }
}

#[tokio::test]
async fn authenticated_endpoints_paginate_filter_validate_and_return_details() {
    let state = compact_test_state();
    let mut context = call("request", CallType::Inference);
    context.request.api_key = Some("fingerprint".into());
    state
        .statistics
        .start("first", &context, Some("a@example.com"))
        .unwrap();
    state
        .statistics
        .finish(
            "first",
            &Terminal {
                status: "completed".into(),
                http_status: Some(200),
                error: None,
                usage: Some(usage()),
                amounts: None,
            },
            None,
        )
        .unwrap();
    state
        .statistics
        .start(
            "second",
            &call("other", CallType::Compact),
            Some("b@example.com"),
        )
        .unwrap();
    let app = build_router(state.clone());
    let (status, page) = query(&app, "/v1/statistics/list", json!({}), true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["code"], 200);
    assert_eq!(page["data"]["total"], 2);
    assert_eq!(page["data"]["page_size"], 10);
    for filter in [
        json!({"request_id":"request"}),
        json!({"account_email":"a@example.com"}),
        json!({"api_key":"fingerprint"}),
        json!({"call_type":"inference"}),
        json!({"status":"completed"}),
    ] {
        let (status, page) = query(&app, "/v1/statistics/list", filter, true).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["data"]["total"], 1);
        assert_eq!(page["data"]["items"][0]["id"], "first");
    }
    let (_, page) = query(&app, "/v1/statistics/list", json!({"requested_at_from":0,"requested_at_to":0,"requested_model":"client-model","upstream_model":"upstream-model","page":2,"page_size":1}), true).await;
    assert_eq!(page["data"]["total"], 2);
    assert_eq!(page["data"]["items"].as_array().unwrap().len(), 1);
    for filter in [
        json!({"requested_model":"missing"}),
        json!({"upstream_model":"missing"}),
        json!({"requested_at_from":1}),
        json!({"page":3,"page_size":1}),
    ] {
        let (_, page) = query(&app, "/v1/statistics/list", filter, true).await;
        assert!(page["data"]["items"].as_array().unwrap().is_empty());
    }
    let (_, detail) = query(&app, "/v1/statistics/detail", json!({"id":"first"}), true).await;
    assert_eq!(detail["data"]["usage_json"], usage());
    assert_eq!(detail["data"]["requested_at"], "1970-01-01 08:00:00");
    assert_eq!(
        query(&app, "/v1/statistics/detail", json!({"id":"missing"}), true)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    for path in ["/v1/statistics/list", "/v1/statistics/detail"] {
        assert_eq!(
            query(&app, path, json!({}), false).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    for filter in [
        json!({"page":0}),
        json!({"page_size":101}),
        json!({"page_size":0}),
        json!({"requested_at_from":2,"requested_at_to":1}),
        json!({"requested_at_from":-1}),
    ] {
        assert_eq!(
            query(&app, "/v1/statistics/list", filter, true).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        query(&app, "/v1/statistics/list", json!({"pageSize":1}), true)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(state.log.count().unwrap(), 0);
}

#[test]
fn client_session_extraction_priorities_and_guards() {
    use crate::statistics::client_session_from_headers;
    let headers = |pairs: &[(&str, &str)]| {
        let mut headers = axum::http::HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                axum::http::HeaderValue::from_str(value).unwrap(),
            );
        }
        headers
    };
    let claude = [("x-claude-code-session-id", "claude-session-uuid")];
    let codex = [(
        "x-codex-turn-metadata",
        r#"{"session_id":"codex-session-uuid","turn_id":"per-turn"}"#,
    )];

    assert_eq!(
        client_session_from_headers(&headers(&claude)).as_deref(),
        Some("claude-session-uuid")
    );
    assert_eq!(
        client_session_from_headers(&headers(&codex)).as_deref(),
        Some("codex-session-uuid")
    );
    // Claude header wins when both clients' headers are present.
    let mut both = headers(&claude);
    for (name, value) in codex {
        both.insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            axum::http::HeaderValue::from_str(value).unwrap(),
        );
    }
    assert_eq!(
        client_session_from_headers(&both).as_deref(),
        Some("claude-session-uuid")
    );
    // Malformed Codex metadata degrades to None instead of panicking.
    for bad in [
        r#"{"turn_id":"no-session"}"#,
        r#"{"session_id":12345}"#,
        r#"{"session_id":null}"#,
        "not-json",
    ] {
        assert_eq!(
            client_session_from_headers(&headers(&[("x-codex-turn-metadata", bad)])),
            None,
            "{bad}"
        );
    }
    // Claude Code UUIDs are 36 bytes; anything over the cap is dropped rather
    // than truncated (truncation would break exact-match filtering).
    let oversized = "s".repeat(129);
    assert_eq!(
        client_session_from_headers(&headers(&[("x-claude-code-session-id", &oversized)])),
        None
    );
    // Whitespace is trimmed away; whitespace-only is dropped.
    assert_eq!(
        client_session_from_headers(&headers(&[("x-claude-code-session-id", "  sid  ")]))
            .as_deref(),
        Some("sid")
    );
    assert_eq!(
        client_session_from_headers(&headers(&[("x-claude-code-session-id", "   ")])),
        None
    );
    assert_eq!(client_session_from_headers(&headers(&[])), None);
}

#[tokio::test]
async fn session_filter_and_column_round_trip_through_the_api() {
    let state = compact_test_state();
    let mut context = call("request", CallType::Inference);
    context.request.client_session = Some("sess-abc".into());
    state
        .statistics
        .start("first", &context, Some("a@example.com"))
        .unwrap();
    state
        .statistics
        .finish(
            "first",
            &Terminal {
                status: "completed".into(),
                http_status: Some(200),
                error: None,
                usage: Some(usage()),
                amounts: None,
            },
            None,
        )
        .unwrap();
    let app = build_router(state.clone());
    let (_, page) = query(
        &app,
        "/v1/statistics/list",
        json!({"client_session":"sess-abc"}),
        true,
    )
    .await;
    assert_eq!(page["data"]["total"], 1);
    assert_eq!(page["data"]["items"][0]["client_session"], "sess-abc");
    let (_, page) = query(
        &app,
        "/v1/statistics/list",
        json!({"client_session":"other"}),
        true,
    )
    .await;
    assert_eq!(page["data"]["total"], 0);
    let (_, detail) = query(&app, "/v1/statistics/detail", json!({"id":"first"}), true).await;
    assert_eq!(detail["data"]["client_session"], "sess-abc");
}

#[test]
fn settlement_retries_original_snapshot_and_cannot_charge_recreated_key() {
    use crate::key::{ApiKeyStore, wire::Create};
    use diesel::connection::SimpleConnection;
    const KEY: &str = "sk-settlement-test";
    const GLOBAL: &str = "test-key";
    let state = compact_test_state();
    let create = || {
        state
            .api_keys
            .create(
                serde_json::from_value::<Create>(json!({"mode":"custom","api_key":KEY})).unwrap(),
                &state.config,
            )
            .unwrap()
    };
    let old = create();
    let mut context = call("test", CallType::Inference);
    context.accounting = Some(Accounting {
        store: state.api_keys.clone(),
        id: state.api_keys.verify(KEY).unwrap(),
        required: false,
    });
    let start =
        || Attempt::start(state.statistics.clone(), &context, Some("a@example.com")).unwrap();
    let sample = json!({"usage":{"total_credits":1.25,"total_cost":0.0091105}}).to_string();
    let attempt = start();
    let id = attempt.id.clone();
    attempt.observe_payload(&sample);
    state.db.lock().batch_execute("CREATE TRIGGER fail_settle BEFORE UPDATE OF used_cost ON api_keys BEGIN SELECT RAISE(ABORT, 'test rollback'); END;").unwrap();
    attempt.finish("completed", None);
    assert_eq!(
        state.statistics.detail(&id).unwrap().unwrap().status,
        "in_progress"
    );
    state
        .db
        .lock()
        .batch_execute("DROP TRIGGER fail_settle;")
        .unwrap();
    attempt.observe_payload(r#"{"usage":{"total_credits":99,"total_cost":99}}"#);
    drop(attempt);
    assert_eq!(
        state.statistics.detail(&id).unwrap().unwrap().status,
        "completed"
    );
    let list = || {
        state
            .api_keys
            .list(serde_json::from_value(json!({"api_key":KEY})).unwrap())
            .unwrap()
            .items
            .remove(0)
    };
    assert_eq!(list().used_cost, "0.0091105");
    assert_eq!(list().used_credits, "1.25");
    let reloaded = ApiKeyStore::new(state.db.clone(), GLOBAL).unwrap();
    assert_eq!(
        reloaded
            .list(serde_json::from_value(json!({})).unwrap())
            .unwrap()
            .items[0]
            .used_cost,
        "0.0091105"
    );

    let attempt = start();
    let id = attempt.id.clone();
    state.api_keys.delete(&old.id).unwrap();
    let recreated = create();
    assert_ne!(recreated.id, old.id);
    attempt.observe_payload(&sample);
    attempt.finish("completed", None);
    attempt.finish("completed", None);
    assert_eq!(
        state.statistics.detail(&id).unwrap().unwrap().status,
        "completed"
    );
    assert_eq!(list().used_cost, "0");
}

/// A model that advertises mid-conversation support and nothing else.
fn test_abilities() -> crate::raycast::builder::ModelAbilities {
    crate::raycast::builder::ModelAbilities {
        mid_conversation: Some(crate::raycast::wire::RaycastMidConversation::Both),
        ..Default::default()
    }
}
