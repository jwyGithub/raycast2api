use super::*;
use serde_json::json;

#[test]
fn large_bodies_survive_reopen_retry_and_expire_with_the_log() {
    let path = std::env::temp_dir().join(format!("r2a-log-{}.db", crate::util::new_ulid()));
    let open = || RequestLogStore::new(Db::open(path.to_str().unwrap()).unwrap());
    let log = open();
    let large = json!({"model":"original","text":"中".repeat(INLINE_LIMIT)});
    let pretty = serde_json::to_string_pretty(&large).unwrap();
    log.insert_request("one", "POST", "/v1/responses", &large);
    log.insert_request(
        "one",
        "POST",
        "/v1/responses",
        &json!({"text":"z".repeat(INLINE_LIMIT)}),
    );
    log.update_upstream("one", &large);
    log.update_response("one", "ok");
    drop(log);
    let log = open();
    let detail = log.detail("one").unwrap();
    assert_eq!(detail.response_text.as_deref(), Some("ok"));
    assert_eq!(detail.inbound_json.as_ref(), Some(&pretty));
    assert_eq!(detail.upstream_json.as_ref(), Some(&pretty));
    let page = log.list((1, 10), None, None).unwrap();
    assert_eq!(page.items[0].inbound_bytes, Some(pretty.len() as i64));
    assert_eq!(page.items[0].upstream_bytes, Some(pretty.len() as i64));
    let bodies = || {
        diesel::select(sql::<BigInt>("(SELECT count(*) FROM request_log_bodies)"))
            .get_result::<i64>(&mut *log.db.read())
            .unwrap()
    };
    assert_eq!(bodies(), 2);
    log.update_upstream("one", &json!({"model":"retry"}));
    log.flush().unwrap();
    assert_eq!(bodies(), 1);
    assert!(
        log.detail("one")
            .unwrap()
            .upstream_json
            .unwrap()
            .contains("retry")
    );
    log.db
        .lock()
        .batch_execute("UPDATE request_logs SET created_at=0")
        .unwrap();
    assert_eq!(log.cleanup_expired(), 1);
    assert_eq!(bodies(), 0);
    drop(log);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn body_failure_rolls_back_metadata_and_preserves_previous_attempt() {
    let log = store();
    let large = json!({"model":"large","text":"a".repeat(INLINE_LIMIT)});
    log.insert_request_without_body("a", "POST", "/v1/responses");
    log.update_upstream("a", &json!({"model":"initial"}));
    log.db.lock().batch_execute("CREATE TRIGGER fail_body BEFORE INSERT ON request_log_bodies BEGIN SELECT RAISE(ABORT, 'test rollback'); END;").unwrap();
    log.update_upstream("a", &large);
    log.insert_request("b", "POST", "/v1/responses", &large);
    assert_eq!(
        log.detail("a").unwrap().upstream_model.as_deref(),
        Some("initial")
    );
    assert!(log.detail("b").is_none());
    assert_eq!(
        log.flush().unwrap_err(),
        "2 request log writes failed since startup"
    );
    log.update_response("a", "after failure");
    assert_eq!(
        log.detail("a").unwrap().response_text.as_deref(),
        Some("after failure")
    );
}
fn store() -> RequestLogStore {
    RequestLogStore::new(Db::open(":memory:").unwrap())
}
#[test]
fn insert_update_duplicate_and_list() {
    let s = store();
    s.insert_request("a", "POST", "/v1/x", &json!({"n":1,"model":"gpt-4o"}));
    assert!(s.detail("a").unwrap().upstream_model.is_none());
    s.update_upstream("a", &json!({"ok":true,"model":"mapped-model"}));
    s.update_response("a", "你好");
    s.insert_request("a", "POST", "/x", &json!({"n":2}));
    let d = s.detail("a").unwrap();
    assert_eq!(d.model.as_deref(), Some("gpt-4o"));
    assert_eq!(d.upstream_model.as_deref(), Some("mapped-model"));
    assert!(d.inbound_json.unwrap().contains("1"));
    assert!(d.upstream_json.unwrap().contains("true"));
    let rows = s.list((1, 10), None, None).unwrap();
    assert_eq!(rows.items[0].response_bytes, Some(6));
    assert_eq!(rows.items[0].model.as_deref(), Some("gpt-4o"));
    assert_eq!(
        rows.items[0].upstream_model.as_deref(),
        Some("mapped-model")
    );
}
#[test]
fn effort_combines_request_and_upstream_and_survives_retry() {
    let s = store();
    s.insert_request("a", "POST", "/v1/x", &json!({"reasoning":{"effort":"max"}}));
    assert_eq!(s.detail("a").unwrap().effort.as_deref(), Some("max"));
    for _ in 0..2 {
        s.update_upstream("a", &json!({"reasoning_effort":"xhigh"}));
        assert_eq!(s.detail("a").unwrap().effort.as_deref(), Some("max(xhigh)"));
    }
    s.insert_request_without_body("b", "POST", "/v1/x");
    s.update_upstream("b", &json!({"reasoning_effort":"high"}));
    assert_eq!(
        s.list((1, 10), None, None).unwrap().items[0]
            .effort
            .as_deref(),
        Some("-(high)")
    );
    s.update_upstream("b", &json!({}));
    assert!(s.detail("b").unwrap().effort.is_none());
}
#[test]
fn upstream_model_follows_final_body_even_without_inbound_capture() {
    let s = store();
    s.insert_request_without_body("a", "POST", "/v1/responses");
    for body in [
        json!({"model":"first-model"}),
        json!({"model":"retry-model"}),
        json!({}),
        json!({"model":123}),
    ] {
        s.update_upstream("a", &body);
        let detail = s.detail("a").unwrap();
        assert!(detail.model.is_none());
        assert!(detail.inbound_json.is_none());
        assert_eq!(detail.upstream_model.as_deref(), body["model"].as_str());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&detail.upstream_json.unwrap()).unwrap(),
            body
        );
    }
}
#[test]
fn new_upstream_request_keeps_previous_response_until_a_new_one_arrives() {
    let s = store();
    s.insert_request_without_body("a", "POST", "/v1/responses");
    let client = reqwest::Client::new();
    let request = |attempt: &str| {
        client
            .post("http://127.0.0.1/")
            .header("x-test-attempt", attempt)
            .body(json!({"model": "mapped-model", "attempt": attempt}).to_string())
            .build()
            .unwrap()
    };
    let hit = FilterHit {
        id: 4,
        name: "original".into(),
        match_mode: "regex".into(),
        count: 2,
        scopes: [(crate::filter::Scope::User, 2)].into(),
    };
    s.record_upstream_request("a", &request("first"), &[hit]);
    assert_eq!(s.filter_counts().unwrap()[&4], 2);
    assert_eq!(s.detail("a").unwrap().filter_hits[0].name, "original");
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "text/event-stream".parse().unwrap());
    s.record_response_headers("a", &headers);
    s.update_response("a", "upstream error");
    s.record_upstream_request("a", &request("retry"), &[]);
    assert!(s.filter_counts().unwrap().is_empty());
    s.update_upstream("a", &json!({"model":"unsent"}));

    let detail = s.detail("a").unwrap();
    assert_eq!(
        detail.upstream_headers.as_deref(),
        Some("x-test-attempt: retry")
    );
    assert_eq!(detail.upstream_model.as_deref(), Some("mapped-model"));
    assert!(detail.upstream_json.unwrap().contains("retry"));
    // 重试尚未收到响应:上一轮的响应仍保留,便于排查重试为何失败。
    assert_eq!(
        detail.response_headers.as_deref(),
        Some("content-type: text/event-stream")
    );
    assert_eq!(detail.response_text.as_deref(), Some("upstream error"));

    // 新响应到达后整体覆盖。
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "application/json".parse().unwrap());
    s.record_response_headers("a", &headers);
    s.update_response("a", "ok");
    let detail = s.detail("a").unwrap();
    assert_eq!(
        detail.response_headers.as_deref(),
        Some("content-type: application/json")
    );
    assert_eq!(detail.response_text.as_deref(), Some("ok"));
}
#[test]
fn legacy_schema_migration_preserves_rows_and_can_run_repeatedly() {
    for has_model in [false, true] {
        let db = Db::open(":memory:").unwrap();
        let model_column = if has_model { "model TEXT," } else { "" };
        {
            let mut conn = db.lock();
            conn.batch_execute(&format!(
                    "CREATE TABLE request_logs (id INTEGER PRIMARY KEY AUTOINCREMENT, request_id TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL, method TEXT, path TEXT, {model_column} inbound_json TEXT, upstream_json TEXT, response_text TEXT);"
                )).unwrap();
            diesel::insert_into(request_logs::table)
                .values((
                    request_logs::request_id.eq("legacy"),
                    request_logs::created_at.eq(unix_secs() as i64),
                    request_logs::upstream_json.eq(r#"{"model":"historical-model"}"#),
                ))
                .execute(&mut *conn)
                .unwrap();
            if has_model {
                diesel::update(request_logs::table)
                    .set(request_logs::model.eq("client-model"))
                    .execute(&mut *conn)
                    .unwrap();
            }
        }
        let s = RequestLogStore::new(db.clone());
        let legacy = s.detail("legacy").unwrap();
        assert!(legacy.inbound_headers.is_none());
        assert!(legacy.upstream_headers.is_none());
        assert!(legacy.response_headers.is_none());
        assert_eq!(legacy.model.as_deref(), has_model.then_some("client-model"));
        assert!(legacy.upstream_model.is_none());
        assert_eq!(
            legacy.upstream_json.as_deref(),
            Some(r#"{"model":"historical-model"}"#)
        );
        assert!(
            s.list((1, 10), None, None).unwrap().items[0]
                .upstream_model
                .is_none()
        );
        s.update_upstream("legacy", &json!({"model":"mapped-model"}));
        drop(s);
        let reopened = RequestLogStore::new(db);
        let detail = reopened.detail("legacy").unwrap();
        assert_eq!(detail.model.as_deref(), has_model.then_some("client-model"));
        assert_eq!(detail.upstream_model.as_deref(), Some("mapped-model"));
    }
}
#[test]
fn legacy_title_logs_link_large_inbound_without_inheriting_chat_effort() {
    let db = Db::open(":memory:").unwrap();
    let log = RequestLogStore::new(db.clone());
    let mut headers = HeaderMap::new();
    headers.insert("x-trace", "client".parse().unwrap());
    let body = json!({"model":"client-alias", "output_config":{"effort":"high"},
        "messages":[{"role":"user","content":"中".repeat(INLINE_LIMIT)}]});
    log.insert_inbound("main", "POST", "/v1/messages", Some(&headers), Some(&body));
    log.update_upstream(
        "main",
        &json!({"model":"chat-model", "reasoning_effort":"medium"}),
    );
    log.insert_request_without_body("main-title", "POST", "ai_chat_title");
    log.update_upstream("main-title", &json!({"model":"title-model"}));
    log.insert_request_without_body("missing-title", "POST", "ai_chat_title");
    drop(log);

    let reopened = RequestLogStore::new(db);
    let title = reopened.detail("main-title").unwrap();
    assert_eq!(title.path.as_deref(), Some("/v1/messages"));
    assert_eq!(title.model.as_deref(), Some("client-alias"));
    assert_eq!(title.upstream_model.as_deref(), Some("title-model"));
    assert_eq!(title.effort.as_deref(), Some("high(-)"));
    assert_eq!(title.inbound_headers.as_deref(), Some("x-trace: client"));
    let pretty = serde_json::to_string_pretty(&body).unwrap();
    assert_eq!(title.inbound_json.as_ref(), Some(&pretty));
    let page = reopened.list((1, 10), None, Some("main-title")).unwrap();
    assert_eq!(page.items[0].inbound_bytes, Some(pretty.len() as i64));
    assert_eq!(page.items[0].effort, title.effort);
    let orphan = reopened.detail("missing-title").unwrap();
    assert_eq!(orphan.path.as_deref(), Some("ai_chat_title"));
    assert!(orphan.model.is_none());
    assert!(orphan.inbound_json.is_none());
    assert!(orphan.inbound_headers.is_none());
    assert!(orphan.effort.is_none());
}
#[test]
fn pagination_and_cleanup() {
    let s = store();
    let now = unix_secs() as i64;
    for (id, t) in [("old", now - RETENTION_SECS - 1), ("new", now)] {
        let mut c = s.db.lock();
        diesel::insert_into(request_logs::table)
            .values((
                request_logs::request_id.eq(id),
                request_logs::created_at.eq(t),
            ))
            .execute(&mut *c)
            .unwrap();
    }
    s.db.lock().batch_execute("WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n + 1 FROM seq WHERE n < 260) INSERT INTO request_logs(request_id, created_at) SELECT n,0 FROM seq;").unwrap();
    assert_eq!(s.cleanup_expired(), 261);
    assert!(s.detail("old").is_none());
    assert!(
        matches!(s.list((1, 1), None, None).unwrap(), page if page.total == 1 && page.items.len() == 1)
    );
}
