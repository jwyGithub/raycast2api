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
            cache_write_tokens: 0,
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
                cache_write_tokens: 9_998,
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
                assert_eq!(usage.cache_write_tokens, if polluted { 0 } else { 9_998 });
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
async fn messages_split_input_from_upstream_cost_for_json_and_sse() {
    use crate::protocol::messages::MessagesOutbound;
    use serde_json::{Value, json};

    let target = serde_json::from_value(json!({
        "id":"anthropic-claude-sonnet-5-5", "provider":"anthropic", "model":"claude-sonnet-5-5",
        "pricing":{"input_per_million_usd":2,"cached_input_per_million_usd":0.1}
    }))
    .unwrap();
    for stream in [false, true] {
        let usage = crate::test_upstream::usage();
        let frames = if stream {
            vec![json!({"finish_reason":"stop"}), json!({"usage":usage})]
        } else {
            vec![json!({"finish_reason":"stop", "usage":usage})]
        };
        let frames = frames
            .iter()
            .map(|frame| format!("data: {frame}\n\n"))
            .collect();
        let (state, server) =
            crate::test_upstream::upstream_reply(axum::http::StatusCode::OK, frames).await;
        let mut request = CanonicalRequest::new(Protocol::Messages, "client-alias");
        request.messages = vec![Message::text(Role::User, "hi")];
        request.stream = stream;
        let response = run::<MessagesOutbound>(&state, request, &target, None)
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        server.abort();
        let result: Value = if stream {
            std::str::from_utf8(&body)
                .unwrap()
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .map(|data| serde_json::from_str::<Value>(data).unwrap())
                .find(|data| data["type"] == "message_delta")
                .unwrap()
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        assert_eq!(
            result["usage"],
            json!({
                "input_tokens":3, "output_tokens":680,
                "cache_read_input_tokens":116291, "cache_creation_input_tokens":567
            }),
            "stream={stream}"
        );
    }
}
