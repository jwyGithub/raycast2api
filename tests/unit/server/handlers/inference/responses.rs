use super::*;
use crate::core::{
    message::{Message, Role},
    protocol::Protocol,
    response::FinishReason,
    usage::Usage,
};
use crate::log::context::{self as debug, REQUEST_ID};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn request() -> CanonicalRequest {
    let mut request = CanonicalRequest::new(Protocol::Responses, "test-model");
    request.stream = true;
    request.messages = vec![
        Message::text(Role::Assistant, "x".repeat(90_000)),
        Message::text(Role::User, "CURRENT_TASK"),
    ];
    request
}

fn decode(bytes: &[u8]) -> Vec<Value> {
    std::str::from_utf8(bytes)
        .unwrap()
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

#[tokio::test]
async fn progress_arrives_before_summary_then_inference_in_same_response() {
    let state = crate::server::state::compact_test_state();
    let stage = Arc::new(AtomicUsize::new(0));
    let summary_stage = stage.clone();
    let inference_stage = stage.clone();
    let response = REQUEST_ID
        .scope("compact-stream-test".into(), async {
            stream_response_with(
                state.clone(),
                request(),
                state.resolve_model("test-model").await.unwrap(),
                move |_| {
                    Box::pin(async move {
                        assert_eq!(debug::current_request_id(), "compact-stream-test");
                        assert_eq!(summary_stage.fetch_add(1, Ordering::SeqCst), 0);
                        Ok("summary".into())
                    })
                },
                move |request| {
                    Box::pin(async move {
                        assert_eq!(debug::current_request_id(), "compact-stream-test");
                        assert_eq!(request.messages.last().unwrap().text, "CURRENT_TASK");
                        assert_eq!(inference_stage.fetch_add(1, Ordering::SeqCst), 1);
                        Ok(futures_util::stream::iter(vec![
                            CanonicalEvent::ReasoningDelta("MODEL_REASONING".into()),
                            CanonicalEvent::TextDelta("NEW_ANSWER".into()),
                            CanonicalEvent::Finish {
                                reason: FinishReason::Stop,
                                usage: Usage::default(),
                            },
                        ])
                        .boxed())
                    })
                },
            )
        })
        .await;
    let mut body = response.into_body().into_data_stream();
    let mut bytes = Vec::new();
    loop {
        let chunk = body.next().await.unwrap().unwrap();
        bytes.extend_from_slice(&chunk);
        if decode(&bytes)
            .iter()
            .any(|v| v["type"] == "response.reasoning_summary_text.delta")
        {
            break;
        }
    }
    assert_eq!(
        stage.load(Ordering::SeqCst),
        0,
        "progress must be delivered before waiting for summary"
    );
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(stage.load(Ordering::SeqCst), 2);
    let frames = decode(&bytes);
    for (i, frame) in frames.iter().enumerate() {
        assert_eq!(frame["sequence_number"], i);
    }
    assert_eq!(
        frames
            .iter()
            .filter(|f| f["type"] == "response.created")
            .count(),
        1
    );
    assert_eq!(
        frames
            .iter()
            .filter(|f| f["type"] == "response.completed")
            .count(),
        1
    );
    let created = &frames[0]["response"]["id"];
    let completed = frames.last().unwrap();
    assert_eq!(&completed["response"]["id"], created);
    let output = completed["response"]["output"].as_array().unwrap();
    assert_eq!(output[0]["type"], "reasoning");
    assert!(
        output[0]["summary"][0]["text"]
            .as_str()
            .unwrap()
            .contains("上下文压缩完成")
    );
    assert_eq!(output[1]["summary"][0]["text"], "MODEL_REASONING");
    assert_eq!(output[2]["content"][0]["text"], "NEW_ANSWER");
    let mut active = None;
    for frame in &frames {
        match frame["type"].as_str().unwrap() {
            "response.output_item.added" => {
                assert!(active.is_none());
                active = Some(frame["item"]["id"].clone());
            }
            "response.reasoning_summary_text.delta" => {
                assert_eq!(active.as_ref(), Some(&frame["item_id"]))
            }
            "response.output_item.done" => {
                assert_eq!(active.take(), Some(frame["item"]["id"].clone()))
            }
            _ => {}
        }
    }
    assert!(active.is_none());
}

#[tokio::test]
async fn summary_failure_emits_failed_without_inference_or_completed() {
    let state = crate::server::state::compact_test_state();
    let response = stream_response_with(
        state.clone(),
        request(),
        state.resolve_model("test-model").await.unwrap(),
        |_| {
            Box::pin(async {
                Err(GatewayError::Upstream {
                    status: 503,
                    message: "summary failed".into(),
                })
            })
        },
        |_| panic!("inference must not run after failed compaction"),
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let frames = decode(&bytes);
    assert_eq!(frames.last().unwrap()["type"], "response.failed");
    assert!(!frames.iter().any(|v| v["type"] == "response.completed"));
    assert!(
        frames.last().unwrap()["response"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("summary failed")
    );
}

#[tokio::test]
async fn dropping_progress_stream_cancels_compaction() {
    let state = crate::server::state::compact_test_state();
    let response = stream_response_with(
        state.clone(),
        request(),
        state.resolve_model("test-model").await.unwrap(),
        |_| panic!("summary must not start after cancellation"),
        |_| panic!("inference must not start"),
    );
    let mut body = response.into_body().into_data_stream();
    let mut bytes = Vec::new();
    loop {
        bytes.extend_from_slice(&body.next().await.unwrap().unwrap());
        if decode(&bytes)
            .iter()
            .any(|v| v["type"] == "response.reasoning_summary_text.delta")
        {
            break;
        }
    }
    drop(body);
}

#[tokio::test]
async fn short_request_skips_progress_and_keeps_custom_tools() {
    let state = crate::server::state::compact_test_state();
    let mut request = request();
    request.messages.remove(0);
    request.tools.push(crate::core::tools::ToolDef::Custom {
        name: "apply_patch".into(),
        description: None,
        grammar: String::new(),
    });
    let response = stream_response_with(
        state.clone(),
        request,
        state.resolve_model("test-model").await.unwrap(),
        |_| panic!("no compaction needed"),
        |_| {
            Box::pin(async {
                Ok(futures_util::stream::iter(vec![
                    CanonicalEvent::ToolCall(crate::core::message::ToolCall {
                        id: "call_1".into(),
                        name: "apply_patch".into(),
                        arguments: json!({"input": "PATCH"}).to_string(),
                    }),
                    CanonicalEvent::Finish {
                        reason: FinishReason::ToolCalls,
                        usage: Usage::default(),
                    },
                ])
                .boxed())
            })
        },
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let frames = decode(&bytes);
    let output = &frames.last().unwrap()["response"]["output"];
    assert_eq!(output.as_array().unwrap().len(), 1);
    assert_eq!(output[0]["type"], "custom_tool_call");
    assert_eq!(output[0]["input"], "PATCH");
}
#[tokio::test]
async fn disconnect_drops_in_flight_summary_and_cleans_request_channel() {
    struct Cancelled(Arc<AtomicUsize>);
    impl Drop for Cancelled {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let state = crate::server::state::compact_test_state();
    let cancelled = Arc::new(AtomicUsize::new(0));
    let summary_cancelled = cancelled.clone();
    let response = REQUEST_ID
        .scope("compact-cancel-test".into(), async {
            stream_response_with(
                state.clone(),
                request(),
                state.resolve_model("test-model").await.unwrap(),
                move |_| {
                    Box::pin(async move {
                        let _guard = Cancelled(summary_cancelled);
                        debug::record_channel(&debug::current_request_id(), "test-proxy");
                        std::future::pending().await
                    })
                },
                |_| panic!("inference must not start"),
            )
        })
        .await;
    let mut body = response.into_body().into_data_stream();
    // Poll through all progress frames until the summary is actually pending.
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(30), async {
            while let Some(chunk) = body.next().await {
                chunk.unwrap();
            }
        })
        .await
        .is_err()
    );
    assert_eq!(cancelled.load(Ordering::SeqCst), 0);
    drop(body);
    assert_eq!(cancelled.load(Ordering::SeqCst), 1);
    assert!(debug::take_channel("compact-cancel-test").is_none());
}

#[tokio::test]
async fn inference_connection_failure_after_compaction_emits_failed() {
    let state = crate::server::state::compact_test_state();
    let response = stream_response_with(
        state.clone(),
        request(),
        state.resolve_model("test-model").await.unwrap(),
        |_| Box::pin(async { Ok("summary".into()) }),
        |_| Box::pin(async { Err(GatewayError::NoAccount("no account".into())) }),
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let frames = decode(&bytes);
    assert_eq!(frames.last().unwrap()["type"], "response.failed");
    assert!(!frames.iter().any(|f| f["type"] == "response.completed"));
    assert!(frames.iter().any(|f| {
        f["type"] == "response.output_item.done"
            && f["item"]["summary"][0]["text"]
                .as_str()
                .is_some_and(|s| s.contains("上下文压缩完成"))
    }));
}

#[tokio::test]
async fn compaction_trigger_emits_single_compaction_item_without_inference() {
    let state = crate::server::state::compact_test_state();
    let mut request = request();
    request.compaction_trigger = true;
    let response = stream_response_with(
        state.clone(),
        request,
        state.resolve_model("test-model").await.unwrap(),
        |_| Box::pin(async { Ok(format!("{}\nSUMMARY", compact::SUMMARY_PREFIX)) }),
        |_| panic!("no inference for a compaction trigger"),
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let frames = decode(&bytes);
    let output = frames.last().unwrap()["response"]["output"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(frames.last().unwrap()["type"], "response.completed");
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["type"], "compaction");
    assert!(
        output[0]["encrypted_content"]
            .as_str()
            .unwrap()
            .ends_with("SUMMARY")
    );
}

#[tokio::test]
async fn compaction_json_matches_the_completed_stream_response() {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let (state, upstream) = crate::test_upstream::upstream_fixture().await;
    let app = crate::server::build_router(state);
    let mut responses = Vec::new();
    for stream in [false, true] {
        let request = Request::post("/v1/responses")
            .header("content-type", "application/json")
            .header("x-api-key", "test-key")
            .body(Body::from(
                json!({
                    "model":"test-model", "stream":stream,
                    "input":[{"role":"user","content":"hello"},{"type":"compaction_trigger"}]
                })
                .to_string(),
            ))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 65536).await.unwrap();
        let mut completed: Value = if stream {
            let frames = decode(&body);
            let last = frames.last().unwrap();
            assert_eq!(last["type"], "response.completed");
            last["response"].clone()
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        assert!(
            completed["id"]
                .take()
                .as_str()
                .unwrap()
                .starts_with("resp_")
        );
        assert!(completed["created_at"].take().is_u64());
        assert!(
            completed["output"][0]["id"]
                .take()
                .as_str()
                .unwrap()
                .starts_with("cmp_")
        );
        assert_eq!(
            completed["usage"],
            json!({"input_tokens":0,"output_tokens":0,"total_tokens":0})
        );
        responses.push(completed);
    }
    assert_eq!(responses[0], responses[1]);
    upstream.abort();
}

#[tokio::test]
async fn remote_images_are_omitted_before_network_for_both_response_modes() {
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let (state, upstream) = crate::test_upstream::upstream_fixture().await;
    let app = crate::server::build_router(state.clone());
    let image_server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let image_url = format!("https://{}/picture.png", image_server.local_addr().unwrap());
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let image_task = tokio::spawn(async move {
        while let Ok((socket, _)) = image_server.accept().await {
            observed.fetch_add(1, Ordering::SeqCst);
            drop(socket);
        }
    });
    for streaming in [false, true] {
        let request = Request::post("/v1/responses")
            .header("content-type", "application/json")
            .header("x-api-key", "test-key")
            .body(Body::from(
                json!({
                    "model":"test-model","stream":streaming, "input":[
                        {"role":"assistant", "content":"prior"},
                        {"role":"user","content":[
                            {"type":"input_text","text":"look"},
                            {"type":"input_image","image_url":image_url}
                        ]}
                    ]
                })
                .to_string(),
            ))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 65536).await.unwrap();
        let completed = if streaming {
            let events = decode(&body);
            let last = events.last().unwrap();
            assert_eq!(last["type"], "response.completed");
            last["response"].clone()
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        assert_eq!(completed["status"], "completed");
        assert!(
            completed["output"]
                .to_string()
                .contains("summary or answer")
        );
        let rows = state.log.list((1, 1), None, None).unwrap();
        let log = state.log.detail(&rows.items[0].request_id).unwrap();
        let wire = log.upstream_json.unwrap();
        assert!(wire.contains(crate::core::message::IMAGE_OMITTED_PLACEHOLDER));
        assert!(!wire.contains(&image_url));
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    image_task.abort();
    upstream.abort();
}
