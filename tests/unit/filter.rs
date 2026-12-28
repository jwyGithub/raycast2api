use super::*;
use crate::test_images::{IMAGE_MODEL, ImageFixture, json_response};
use axum::http::StatusCode;
use serde_json::json;

#[tokio::test]
async fn filter_changes_are_ordered_atomic_and_persistent() {
    let fixture = ImageFixture::new().await;
    let store = &fixture.state.filters;
    let post = |path, body| fixture.post(path, "test-key", body);
    let list = json_response(post("/v1/filter/list", json!({})).await, StatusCode::OK).await;
    assert_eq!(list["data"], json!([]));
    assert!(store.snapshot().is_none());
    for (from, to) in [(" a\n", "b"), ("b", "bb")] {
        json_response(
            post(
                "/v1/filter/create",
                json!({"match_text":from,"replace_text":to}),
            )
            .await,
            StatusCode::OK,
        )
        .await;
    }
    let apply = |filters: Snapshot| {
        let mut text = " a\n a\nA".to_string();
        filters.unwrap().apply([&mut text]).unwrap();
        text
    };
    let original = store.snapshot();
    assert_eq!(apply(original.clone()), "bbbbA");
    for ids in [json!([2, 2]), json!([2]), json!([2, 99])] {
        assert!(
            post("/v1/filter/reorder", json!({"ids":ids}))
                .await
                .status()
                .is_client_error()
        );
    }
    assert_eq!(apply(store.snapshot()), "bbbbA");
    assert_eq!(
        apply(
            FilterStore::new(fixture.state.db.clone())
                .unwrap()
                .snapshot()
        ),
        "bbbbA"
    );
    json_response(
        post("/v1/filter/reorder", json!({"ids":[2,1]})).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(apply(store.snapshot()), "bbA");
    assert_eq!(apply(original), "bbbbA");
    for invalid in [json!({"id":1}), json!({"id":1,"match_text":""})] {
        assert_eq!(
            post("/v1/filter/update", invalid).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    json_response(
        post("/v1/filter/update", json!({"id":1,"replace_text":""})).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(apply(store.snapshot()), "A");
    json_response(
        post("/v1/filter/update", json!({"id":1,"enabled":false})).await,
        StatusCode::OK,
    )
    .await;
    json_response(
        post("/v1/filter/delete", json!({"id":2})).await,
        StatusCode::OK,
    )
    .await;
    assert!(store.snapshot().is_none());
}

#[tokio::test]
async fn filter_only_changes_outgoing_instruction_and_message_text() {
    let fixture = ImageFixture::new().await;
    let rule = json!({"name":"literal", "match_text":"draw", "replace_text":"draw!"});
    json_response(
        fixture.post("/v1/filter/create", "test-key", rule).await,
        StatusCode::OK,
    )
    .await;
    let messages = json!([{"role":"user","content":"draw"},{"role":"assistant","content":"draw"},{"role":"user","content":"draw"}]);
    for (path, body) in [
        (
            "/v1/messages",
            json!({"model":"draw","max_tokens":100,"system":"draw","messages":messages}),
        ),
        (
            "/v1/responses",
            json!({"model":"draw","instructions":"draw","input":messages,"stream":true}),
        ),
        (
            "/v1/chat/completions",
            json!({"model":"draw","messages":[{"role":"system","content":"draw"},{"role":"assistant","content":"draw"},{"role":"user","content":"draw"}]}),
        ),
        (
            "/v1/images/generations",
            json!({"model":IMAGE_MODEL,"prompt":"draw"}),
        ),
    ] {
        let response = fixture.post(path, "test-key", body).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        axum::body::to_bytes(response.into_body(), 256 * 1024)
            .await
            .unwrap();
        let sent = fixture.posts.lock().unwrap();
        let request = sent.last().unwrap();
        assert!(request.get("filters").is_none());
        assert!(!request["model"].as_str().unwrap().contains('!'));
        if path != "/v1/images/generations" {
            assert!(
                request["additional_system_instructions"]
                    .as_str()
                    .unwrap()
                    .contains("draw!"),
                "{path}"
            );
        }
        for message in request["messages"].as_array().unwrap() {
            assert_eq!(message["content"]["text"], "draw!", "{path}");
        }
    }
}

#[test]
fn filter_rejects_excess_growth_before_allocation() {
    let filters = Filters {
        rules: vec![("x".into(), "x".repeat(4096))],
        fingerprint: [0; 32],
    };
    let mut text = "x".repeat(4096);
    assert!(filters.apply([&mut text]).is_err());
    assert_eq!(text.len(), 4096);
}
