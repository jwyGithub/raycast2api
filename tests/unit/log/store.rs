use super::*;
use serde_json::json;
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
    s.record_upstream_request("a", &request("first"));
    let mut headers = HeaderMap::new();
    headers.insert("content-type", "text/event-stream".parse().unwrap());
    s.record_response_headers("a", &headers);
    s.update_response("a", "upstream error");
    s.record_upstream_request("a", &request("retry"));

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
        let reopened = RequestLogStore::new(db);
        let detail = reopened.detail("legacy").unwrap();
        assert_eq!(detail.model.as_deref(), has_model.then_some("client-model"));
        assert_eq!(detail.upstream_model.as_deref(), Some("mapped-model"));
    }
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
    assert_eq!(s.cleanup_expired(), 1);
    assert!(s.detail("old").is_none());
    assert!(
        matches!(s.list((1, 1), None, None).unwrap(), page if page.total == 1 && page.items.len() == 1)
    );
}
