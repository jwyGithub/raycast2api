use super::*;
use crate::core::{
    message::{Message, Role},
    protocol::Protocol,
    response::FinishReason,
    usage::Usage,
};

#[tokio::test]
async fn finish_records_input_usage_and_preserves_client_usage_for_both_paths() {
    for streaming in [false, true] {
        let state = super::super::state::compact_test_state();
        let mut request = CanonicalRequest::new(Protocol::Responses, "test-model");
        request.stream = streaming;
        request.messages = vec![Message::text(Role::User, "seed")];
        let usage = Usage {
            input_tokens: 46_690,
            output_tokens: 1411,
            cached_tokens: 42_122,
        };
        let source = vec![
            CanonicalEvent::TextDelta("done".into()),
            CanonicalEvent::Finish {
                reason: FinishReason::Stop,
                usage,
            },
        ];
        let events = track_usage(
            state.clone(),
            UsageKey::new(&request),
            // Wire estimate well above the reported usage: no clamping.
            200_000,
            futures_util::stream::iter(source.clone()),
        );
        if streaming {
            assert_eq!(events.collect::<Vec<_>>().await, source);
        } else {
            let response = aggregate(events).await.unwrap();
            assert_eq!(response.text, "done");
            assert_eq!(response.usage, usage);
        }
        request.messages.extend([
            Message::text(Role::Assistant, "done"),
            Message::text(Role::User, "next"),
        ]);
        assert_eq!(state.compact.estimate_tokens(&request).await, Some(46_692));
    }
}

#[tokio::test]
async fn errors_and_missing_usage_do_not_create_measurements() {
    for terminal in [
        None,
        Some(CanonicalEvent::Error {
            status: 502,
            message: "failed".into(),
        }),
        Some(CanonicalEvent::Finish {
            reason: FinishReason::Stop,
            usage: Usage::default(),
        }),
    ] {
        let state = super::super::state::compact_test_state();
        let mut request = CanonicalRequest::new(Protocol::Responses, "test-model");
        request.messages = vec![Message::text(Role::User, "seed")];
        let events = track_usage(
            state.clone(),
            UsageKey::new(&request),
            200_000,
            futures_util::stream::iter(terminal),
        );
        let _: Vec<_> = events.collect().await;
        assert_eq!(state.compact.estimate_tokens(&request).await, None);
    }
}

#[tokio::test]
async fn web_search_stream_clamps_polluted_usage_on_finish() {
    // The upstream folds its server-side web_search turns into the final
    // usage: a ~20K-token request can report 500K+. After a
    // WebSearchReferences event the Finish usage must be clamped to the wire
    // ceiling (both on the yielded event and in the compact cache); a clean
    // stream with the same numbers passes through untouched.
    let references = vec![crate::core::event::WebReference {
        title: "doc".into(),
        url: "https://example.org".into(),
        summary: None,
    }];
    for polluted in [true, false] {
        let state = super::super::state::compact_test_state();
        let mut request = CanonicalRequest::new(Protocol::Responses, "test-model");
        request.messages = vec![Message::text(Role::User, "seed")];
        let mut source = Vec::new();
        if polluted {
            source.push(CanonicalEvent::WebSearchReferences(
                crate::core::event::WebSearch::from_references(references.clone()),
            ));
        }
        source.push(CanonicalEvent::Finish {
            reason: FinishReason::Stop,
            usage: Usage {
                input_tokens: 500_000,
                output_tokens: 100,
                cached_tokens: 490_000,
            },
        });
        let events = track_usage(
            state.clone(),
            UsageKey::new(&request),
            // Wire ceiling ~20K: the reported 500K is far above it.
            20_000,
            futures_util::stream::iter(source),
        );
        let out: Vec<_> = events.collect().await;
        let expected_input = if polluted { 20_000 } else { 500_000 };
        let expected_cached = if polluted { 20_000 } else { 490_000 };
        match &out[if polluted { 1 } else { 0 }] {
            CanonicalEvent::Finish { usage, .. } => {
                assert_eq!(usage.input_tokens, expected_input);
                assert_eq!(usage.cached_tokens, expected_cached);
            }
            other => panic!("expected Finish, got {other:?}"),
        }
        if polluted {
            assert_eq!(
                state.compact.estimate_tokens(&request).await,
                Some(20_000),
                "the cache must hold the clamped count"
            );
        }
    }
}

#[test]
fn web_search_clamp_covers_moderately_polluted_boundary() {
    assert_eq!(
        super::super::compact::clamp_input_usage(947_501, 239_000),
        239_000
    );
    assert_eq!(
        super::super::compact::clamp_input_usage(239_000, 239_000),
        239_000
    );
}

#[tokio::test]
async fn body_rules_rewrite_what_the_gateway_sends_upstream() {
    use crate::test_upstream::usage;
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{HeaderMap, Method, StatusCode};
    use std::sync::Mutex;
    use tower::ServiceExt;

    // 本地上游:记录收到的请求头和正文,回复一段固定的流。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let received = Arc::new(Mutex::new(Vec::<(HeaderMap, String)>::new()));
    let record = received.clone();
    tokio::spawn(async move {
        let reply = format!(
            "data: {}\n\n",
            serde_json::json!({"text":"ok","finish_reason":"stop","usage":usage()})
        );
        let upstream = axum::routing::post(move |headers: HeaderMap, body: axum::body::Bytes| {
            let record = record.clone();
            let reply = reply.clone();
            async move {
                record
                    .lock()
                    .unwrap()
                    .push((headers, String::from_utf8_lossy(&body).into_owned()));
                reply
            }
        });
        axum::serve(listener, axum::Router::new().route("/", upstream))
            .await
            .unwrap();
    });
    let mut state = super::super::state::compact_test_state();
    {
        let inner = Arc::get_mut(&mut state).unwrap();
        // 出口地区解析指向本地测试上游,不访问外网。
        let probe = reqwest::Client::builder()
            .proxy(reqwest::Proxy::all(format!("http://{address}")).unwrap())
            .build()
            .unwrap();
        let regions = Arc::new(crate::geo::EgressResolver::new(
            probe,
            crate::geo::test_region(),
        ));
        inner.dispatcher = inner.dispatcher.clone().with_regions(regions);
        inner.dispatcher.client.chat_url = Some(format!("http://{address}/"));
        let account = serde_json::from_value(serde_json::json!({
            "user": {"email": "actual@example.com"},
            "device_id": "1".repeat(64),
            "access_token": "fixture-token"
        }))
        .unwrap();
        inner.accounts.upsert(&account).unwrap();
        inner
            .accounts
            .set_use_status("actual@example.com", "enable")
            .unwrap();
    }
    state.config.update(|config| {
        config.body_rules = vec![["You are Claude Code".into(), "You are Raycast Agent".into()]]
    });
    let app = crate::server::build_router(state.clone());
    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .header("authorization", "Bearer test-key")
        .body(Body::from(
            serde_json::json!({
                "model": "test-model",
                "messages": [{"role": "user", "content": "You are Claude Code, say hi"}],
                "stream": false
            })
            .to_string(),
        ))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));

    let received = received.lock().unwrap();
    assert!(!received.is_empty(), "the request never reached upstream");
    for (headers, body) in received.iter() {
        // 发往上游的正文是替换后的内容。
        assert!(body.contains("You are Raycast Agent"), "{body}");
        assert!(!body.contains("You are Claude Code"), "{body}");
        // 签名与实际发出的正文一致。
        let header = |name: &str| headers.get(name).unwrap().to_str().unwrap().to_owned();
        assert_eq!(
            header("x-raycast-signature-v2"),
            crate::signature::calculate_signature_v2(
                &header("x-raycast-timestamp"),
                &header("x-raycast-deviceid"),
                body,
                "secret"
            )
        );
    }
}
