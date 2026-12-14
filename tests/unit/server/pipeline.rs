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
            futures_util::stream::iter(terminal),
        );
        let _: Vec<_> = events.collect().await;
        assert_eq!(state.compact.estimate_tokens(&request).await, None);
    }
}
