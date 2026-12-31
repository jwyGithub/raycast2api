use axum::{body::Body, http::Request};
use serde_json::json;
use tower::ServiceExt;

/// The harness contract: `POST /v1/messages/count_tokens` with a
/// Messages-shaped body answers `{"input_tokens": N}` without touching the
/// upstream — and the middleware stack (auth / logging / REST envelope)
/// leaves the Anthropic response shape alone.
#[tokio::test]
async fn count_tokens_answers_locally_in_anthropic_shape() {
    let state = crate::server::state::compact_test_state();
    let app = crate::server::build_router(state);

    let body = json!({
        "model": "test-model",
        "max_tokens": 64,
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "How many tokens is this?"}]}
        ]
    });
    let response = app
        .oneshot(
            Request::post("/v1/messages/count_tokens")
                .header("x-api-key", "test-key")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let value: serde_json::Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(value, json!({"input_tokens": 6}));
}

async fn assert_error(
    response: axum::response::Response,
    status: u16,
    kind: &str,
) -> serde_json::Value {
    assert_eq!(response.status(), status);
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["type"], "error");
    assert_eq!(body["error"]["type"], kind);
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty())
    );
    body["error"].clone()
}

#[tokio::test]
async fn both_messages_routes_render_auth_and_input_errors() {
    let app = crate::server::build_router(crate::server::state::compact_test_state());
    for path in ["/v1/messages", "/v1/messages/count_tokens"] {
        let response = app
            .clone()
            .oneshot(Request::post(path).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let error = assert_error(response, 401, "authentication_error").await;
        assert_eq!(error["code"], "invalid_api_key");

        for (content_type, body, status) in [
            ("text/plain", "{}", 415),
            ("application/json", "{", 400),
            ("application/json", r#"{"messages":2}"#, 422),
            (
                "application/json",
                r#"{"model":"test-model","max_tokens":64,"messages":[]}"#,
                400,
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::post(path)
                        .header("x-api-key", "test-key")
                        .header("content-type", content_type)
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_error(response, status, "invalid_request_error").await;
        }
    }
}

#[tokio::test]
async fn messages_preserves_admission_codes_and_retry_hints() {
    let state = crate::server::state::compact_test_state();
    let app = crate::server::build_router(state.clone());
    let send = |model: &str| app.clone().oneshot(message_request(model));
    let error = assert_error(send("missing").await.unwrap(), 404, "not_found_error").await;
    assert_eq!(error["code"], "model_not_found");

    let response = send("test-model").await.unwrap();
    assert_eq!(response.headers()["x-should-retry"], "false");
    assert_error(response, 503, "api_error").await;

    let slots = &state.inference_slots;
    let _busy = slots
        .try_acquire_many(slots.available_permits() as u32)
        .unwrap();
    assert_error(send("test-model").await.unwrap(), 503, "overloaded_error").await;
    let mut count = message_request("test-model");
    *count.uri_mut() = "/v1/messages/count_tokens".parse().unwrap();
    let response = app.oneshot(count).await.unwrap();
    assert_eq!(response.status(), 200);
}

fn message_request(model: &str) -> Request<Body> {
    let body = json!({"model":model,"max_tokens":64,"messages":[{"role":"user","content":"hi"}]});
    Request::post("/v1/messages")
        .header("x-api-key", "test-key")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[tokio::test]
async fn messages_aggregation_failure_uses_the_same_error_envelope() {
    let frames = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"text":"partial"}),
        json!({"error":{"http_status":429,"message":"limited"}}),
    );
    let (state, server) =
        crate::test_upstream::upstream_reply(axum::http::StatusCode::OK, frames).await;
    let response = crate::server::build_router(state)
        .oneshot(message_request("test-model"))
        .await
        .unwrap();
    server.abort();
    assert_error(response, 429, "rate_limit_error").await;
}
