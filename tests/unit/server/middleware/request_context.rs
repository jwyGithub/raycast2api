use super::*;
use axum::{Router, routing::post};
use tower::ServiceExt;

#[test]
fn bearer_fingerprint_and_forwarded_header_ignored() {
    let mut request = Request::builder()
        .header("authorization", "Bearer abcdefghijklmnop")
        .header("x-api-key", "ignored-key")
        .header("x-forwarded-for", "192.0.2.99, 198.51.100.7, 10.0.0.2")
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo("10.0.0.1:1234".parse::<SocketAddr>().unwrap()));
    let direct = from_request(&request);
    assert_eq!(direct.request_ip.as_deref(), Some("10.0.0.1"));
    assert_eq!(direct.api_key_masked.as_deref(), Some("abcd****mnop"));
    assert_eq!(direct.api_key.as_deref(), Some("abcdefghijklmnop"));
    request
        .headers_mut()
        .insert("x-forwarded-for", "spoofed".parse().unwrap());
    request.headers_mut().remove("authorization");
    request
        .headers_mut()
        .insert("x-api-key", "tiny".parse().unwrap());
    let invalid = from_request(&request);
    assert_eq!(invalid.request_ip.as_deref(), Some("10.0.0.1"));
    assert_eq!(invalid.api_key_masked.as_deref(), Some("****"));
}

#[tokio::test]
async fn admission_permit_lives_until_response_body_is_dropped() {
    let state = crate::server::state::compact_test_state();
    let app = Router::new()
        .route("/v1/responses", post(|| async { "ok" }))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            request_context,
        ));
    let request = || {
        Request::builder()
            .method("POST")
            .uri("/v1/responses")
            .body(Body::empty())
            .unwrap()
    };
    let response = app.clone().oneshot(request()).await.unwrap();
    assert_eq!(state.inference_slots.available_permits(), 63);
    drop(response);
    assert_eq!(state.inference_slots.available_permits(), 64);
    let permits = state
        .inference_slots
        .clone()
        .acquire_many_owned(64)
        .await
        .unwrap();
    assert_eq!(
        app.oneshot(request()).await.unwrap().status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    drop(permits);
}

#[tokio::test]
async fn interleaved_bodies_restore_their_own_key_and_clear_their_channel() {
    let app = Router::new()
        .route(
            "/v1/responses",
            post(|| async {
                let id = debug::current_request_id();
                let frames = async_stream::stream! {
                    for _ in 0..2 {
                        assert_eq!(debug::current_request_id(), id);
                        REQUEST_CONTEXT.with(|context| assert_eq!(context.request_id, id));
                        let key = crate::server::pipeline::managed_key().unwrap();
                        debug::record_channel(&id, &key.0);
                        yield Ok::<_, std::convert::Infallible>(format!("{id}/{}", key.0));
                    }
                };
                Body::from_stream(scoped_body(frames))
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            crate::server::state::compact_test_state(),
            request_context,
        ));
    let open = |key: &str| {
        app.clone().oneshot(
            Request::post("/v1/responses")
                .extension(crate::key::KeyId(key.into()))
                .body(Body::empty())
                .unwrap(),
        )
    };
    let mut first = open("first").await.unwrap().into_body().into_data_stream();
    let mut second = open("second").await.unwrap().into_body().into_data_stream();
    let a = first.next().await.unwrap().unwrap();
    let b = second.next().await.unwrap().unwrap();
    let id = |bytes: &[u8], suffix: &str| {
        std::str::from_utf8(bytes)
            .unwrap()
            .strip_suffix(suffix)
            .unwrap()
            .to_owned()
    };
    let a_id = id(&a, "/first");
    let b_id = id(&b, "/second");
    assert_ne!(a_id, b_id);
    assert_eq!(first.next().await.unwrap().unwrap(), a);
    drop(first);
    assert!(debug::take_channel(&a_id).is_none());
    assert_eq!(second.next().await.unwrap().unwrap(), b);
    assert!(second.next().await.is_none());
    assert!(debug::take_channel(&b_id).is_none());
    assert!(REQUEST_CONTEXT.try_with(|_| ()).is_err());
    assert!(REQUEST_ID.try_with(|_| ()).is_err());
}

#[tokio::test]
async fn responses_without_log_capture_keep_both_permits_until_drop_or_eof() {
    use crate::server::{handlers::inference::responses::responses, middleware};
    use axum::{http::StatusCode, middleware::from_fn_with_state};
    use serde_json::{from_value, json};

    let payload = format!(
        "data: {}\n\ndata: {}\n\n",
        json!({"text":"partial", "finish_reason":"stop"}),
        json!({"complete":true, "usage":crate::test_upstream::usage()})
    );
    let (state, server) = crate::test_upstream::upstream_reply(StatusCode::OK, payload).await;
    let key = "sk-managed-test-123456";
    state
        .api_keys
        .create(
            from_value(json!({
                "mode":"custom", "api_key":key, "concurrency_limit":1,
                "quota_kind":"cost", "quota_limit":"1"
            }))
            .unwrap(),
            &state.settings.api_key,
        )
        .unwrap();
    let app = Router::new()
        .route("/v1/responses", post(responses))
        .layer(from_fn_with_state(
            state.clone(),
            middleware::request_context,
        ))
        .layer(from_fn_with_state(state.clone(), middleware::auth))
        .with_state(state.clone());
    let send = || async {
        let request = Request::post("/v1/responses")
            .header("x-api-key", key)
            .header("content-type", "application/json")
            .body(Body::from(
                // 使用多轮对话，避免首轮的后台标题请求混入推理统计。
                json!({"model":"test-model", "stream":true, "input":[
                    {"role":"assistant", "content":"previous"},
                    {"role":"user", "content":"hello"}
                ]})
                .to_string(),
            ))
            .unwrap();
        app.clone().oneshot(request).await.unwrap()
    };
    let slots = state.inference_slots.available_permits();
    for poll_first in [false, true] {
        let response = send().await;
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        if poll_first {
            let first = body.next().await.unwrap().unwrap();
            assert!(String::from_utf8_lossy(&first).contains("response.created"));
        }
        assert_eq!(send().await.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(state.inference_slots.available_permits(), slots - 1);
        drop(body);
        assert_eq!(state.inference_slots.available_permits(), slots);
        assert_eq!(state.statistics.list(&Default::default()).unwrap().total, 0);
    }
    // 已拿到正文，尚未轮询到下一帧的用量。只记录取消，不能按成功结算。
    let mut partial = send().await.into_body().into_data_stream();
    loop {
        let chunk = partial.next().await.unwrap().unwrap();
        if String::from_utf8_lossy(&chunk).contains("response.output_text.delta") {
            break;
        }
    }
    assert_eq!(send().await.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(partial);
    assert_eq!(state.inference_slots.available_permits(), slots);
    let rows = state.statistics.list(&Default::default()).unwrap();
    assert_eq!(rows.total, 1);
    assert_eq!(rows.items[0].status, "cancelled");
    assert!(rows.items[0].usage_json.is_none());
    let mut body = send().await.into_body().into_data_stream();
    while let Some(chunk) = body.next().await {
        chunk.unwrap();
    }
    assert_eq!(state.inference_slots.available_permits(), slots);
    assert_eq!(send().await.status(), StatusCode::OK);
    let rows = state.statistics.list(&Default::default()).unwrap();
    assert_eq!(rows.total, 2);
    assert_eq!(
        rows.items
            .iter()
            .filter(|row| row.status == "completed")
            .count(),
        1
    );
    let keys = state.api_keys.list(from_value(json!({})).unwrap()).unwrap();
    assert_eq!(keys.items[0].used_cost, "0.0198526");
    assert!(
        state
            .log
            .list((1, 10), None, None)
            .unwrap()
            .items
            .is_empty()
    );
    server.abort();
}
