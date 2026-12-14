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

/// The endpoint shares the inference auth arm; a missing key must be
/// rejected before the estimate runs.
#[tokio::test]
async fn count_tokens_requires_an_api_key() {
    let state = crate::server::state::compact_test_state();
    let app = crate::server::build_router(state);

    let response = app
        .oneshot(
            Request::post("/v1/messages/count_tokens")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "test-model", "messages": [{"role": "user", "content": "hi"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), axum::http::StatusCode::UNAUTHORIZED);
}
