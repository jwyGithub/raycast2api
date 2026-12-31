use super::*;
use crate::{
    core::{message::ToolCall, response::FinishReason},
    storage::db::Db,
};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

#[tokio::test]
async fn large_output_is_preserved_without_retry() {
    let text = "x".repeat(2 * 1024 * 1024 + 1);
    let events: Vec<_> = canonical_events_with_retry(
        response(&[json!({"text":text})]),
        log(),
        std::time::Duration::from_secs(20),
        || panic!("oversized output must not be replayed"),
    )
    .collect()
    .await;
    assert_eq!(events[0], CanonicalEvent::TextDelta(text));
    assert!(matches!(
        events.last(),
        Some(CanonicalEvent::Error { status: 502, .. })
    ));
}

fn log() -> Arc<RequestLogStore> {
    Arc::new(RequestLogStore::new(Db::open(":memory:").unwrap()))
}

fn response(payloads: &[serde_json::Value]) -> reqwest::Response {
    let body: String = payloads.iter().map(|p| format!("data: {p}\n\n")).collect();
    reqwest::Response::from(
        axum::http::Response::builder()
            .status(200)
            .body(reqwest::Body::from(body))
            .unwrap(),
    )
}

fn finish() -> serde_json::Value {
    json!({"finish_reason":"stop","usage":{"input_tokens":1,"output_tokens":2}})
}

#[tokio::test]
async fn infer_cache_writes_only_when_the_bill_matches_the_model() {
    let mut target: crate::raycast::wire::RaycastRawModel = serde_json::from_value(json!({
        "id":"anthropic-claude-sonnet-5-5", "model":"claude-sonnet-5-5", "provider":"anthropic",
        "pricing":{"input_per_million_usd":"2.00", "cached_input_per_million_usd":0.1}
    }))
    .unwrap();
    let pricing = CachePricing::from_model(&target).unwrap();
    for (total, reads, cost, writes) in [
        (371, 0, json!(0.000742), 0),
        (669, 0, json!(0.0016705), 665),
        (669, 0, json!(0.0016725), 669),
        (131_940, 131_279, json!("0.0147794"), 659),
        (669, 0, json!(null), 0),
        (669, 0, json!("invalid"), 0),
        (669, 0, json!(0.0013375), 0), // below the ordinary input price
        (669, 0, json!(0.0016706), 0), // fractional write
        (669, 0, json!(0.001673), 0),  // more writes than input
    ] {
        let mut raw = json!({"input_tokens":total, "cached_tokens":reads});
        if !cost.is_null() {
            raw["input_cost"] = cost.clone();
        }
        let mut upstream = response(&[json!({"finish_reason":"stop", "usage":raw})]);
        upstream.extensions_mut().insert(pricing);
        let events: Vec<_> = canonical_events_with_retry(
            upstream,
            log(),
            std::time::Duration::from_secs(2),
            || panic!(),
        )
        .collect()
        .await;
        let [CanonicalEvent::Finish { usage, .. }] = events.as_slice() else {
            panic!("{events:?}")
        };
        assert_eq!(usage.input_tokens, total);
        assert_eq!(usage.cached_tokens, reads);
        assert_eq!(usage.cache_write_tokens, writes, "cost={cost}");
    }
    target.provider = "openai".into();
    assert!(CachePricing::from_model(&target).is_none());
    target.provider = "anthropic".into();
    target.extra.clear();
    assert!(CachePricing::from_model(&target).is_none());
}

#[tokio::test]
async fn retry_keeps_prices_unless_the_upstream_changes_models() {
    let target = serde_json::from_value(json!({
        "id":"anthropic-claude-haiku-4-5", "model":"claude-haiku-4-5", "provider":"anthropic",
        "pricing":{"input_per_million_usd":1}
    }))
    .unwrap();
    for (notification, expected) in [("provider_status", 5_564), ("model_updated", 0)] {
        let mut first = response(&[]);
        first
            .extensions_mut()
            .insert(CachePricing::from_model(&target).unwrap());
        let retry = response(&[
            json!({"notification_type":notification}),
            json!({"finish_reason":"stop", "usage":{"input_tokens":5574, "cached_tokens":0, "input_cost":0.006965}}),
        ]);
        let events: Vec<_> = canonical_events_with_retry(
            first,
            log(),
            std::time::Duration::from_secs(2),
            move || Box::pin(async move { Ok(retry) }),
        )
        .collect()
        .await;
        assert!(
            matches!(events.last(), Some(CanonicalEvent::Finish { usage, .. }) if usage.cache_write_tokens == expected),
            "{notification}: {events:?}"
        );
    }
}

/// gemini 收尾形状(2026-12-07 抓包):finish 帧不带 usage,token 数挂在
/// `{"complete":true}` 哨兵帧上。Finish 必须合并到迟到 usage 才下发。
#[tokio::test]
async fn finish_without_usage_waits_for_late_usage_on_sentinel() {
    let events: Vec<_> = canonical_events_with_retry(
        response(&[
            json!({"text":"calling tool"}),
            json!({"finish_reason":"tool_calls","text":"","tool_calls":[
                {"id":"call_1","name":"Bash","arguments":"{}"}
            ]}),
            json!({"complete":true,"usage":{"input_tokens":5041,"output_tokens":996}}),
        ]),
        log(),
        std::time::Duration::from_secs(20),
        || panic!("a held finish must not be misread as truncation"),
    )
    .collect()
    .await;
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0], text("calling tool"));
    assert!(matches!(&events[1], CanonicalEvent::ToolCall(c) if c.id == "call_1"));
    assert!(
        matches!(&events[2], CanonicalEvent::Finish { reason: FinishReason::ToolCalls, usage }
                if usage.input_tokens == 5041 && usage.output_tokens == 996),
        "{events:?}"
    );
}

/// 迟到 usage 成独立帧(非哨兵):同样要合并。
#[tokio::test]
async fn finish_without_usage_waits_for_late_usage_on_dedicated_frame() {
    let events: Vec<_> = canonical_events_with_retry(
        response(&[
            json!({"text":"hi"}),
            json!({"finish_reason":"stop"}),
            json!({"usage":{"input_tokens":100,"output_tokens":50,"cached_tokens":10}}),
        ]),
        log(),
        std::time::Duration::from_secs(20),
        || panic!("a held finish must not be misread as truncation"),
    )
    .collect()
    .await;
    assert!(
        matches!(&events.last(), Some(CanonicalEvent::Finish { usage, .. })
                if usage.input_tokens == 100 && usage.output_tokens == 50 && usage.cached_tokens == 10),
        "{events:?}"
    );
}

/// 流尾也没等来 usage 帧:挂起的 Finish 原样下发(零 usage),不断流。
#[tokio::test]
async fn held_finish_flushes_at_stream_end_without_usage() {
    let events: Vec<_> = canonical_events_with_retry(
        response(&[json!({"text":"done"}), json!({"finish_reason":"stop"})]),
        log(),
        std::time::Duration::from_secs(20),
        || panic!("a held finish must not be misread as truncation"),
    )
    .collect()
    .await;
    assert!(
        matches!(events.last(), Some(CanonicalEvent::Finish { reason: FinishReason::Stop, usage })
                if usage.is_empty()),
        "{events:?}"
    );
}

/// 哨兵帧自带 usage(gemini 无 finish_reason 的生图收尾变体):Finish 带 usage 下发。
#[tokio::test]
async fn complete_sentinel_with_usage_yields_nonempty_finish() {
    let events: Vec<_> = canonical_events_with_retry(
        response(&[json!({"complete":true,"usage":{"input_tokens":9,"output_tokens":4}})]),
        log(),
        std::time::Duration::from_secs(20),
        || panic!("a held finish must not be misread as truncation"),
    )
    .collect()
    .await;
    assert!(
        matches!(events.last(), Some(CanonicalEvent::Finish { usage, .. })
                if usage.input_tokens == 9 && usage.output_tokens == 4),
        "{events:?}"
    );
}

/// 挂起 Finish 后,后续无 usage 的哨兵帧(如 `{"complete":true}`)不得
/// 穿透:它若成为适配器看到的第一个 Finish,流会以错误的 reason(Stop)
/// 结束,且挂起帧携带的真实 reason(如 tool_calls)丢失。空 Finish
/// 必须被丢弃,由 EOF 处刷新挂起帧。
#[tokio::test]
async fn empty_usage_finish_after_held_finish_does_not_penetrate() {
    let events: Vec<_> = canonical_events_with_retry(
        response(&[
            json!({"text":"calling tool"}),
            json!({"finish_reason":"tool_calls","text":"","tool_calls":[
                {"id":"call_1","name":"Bash","arguments":"{}"}
            ]}),
            json!({"complete":true}),
        ]),
        log(),
        std::time::Duration::from_secs(20),
        || panic!("a held finish must not be misread as truncation"),
    )
    .collect()
    .await;
    assert!(
        matches!(events.last(), Some(CanonicalEvent::Finish { reason: FinishReason::ToolCalls, usage })
                if usage.is_empty()),
        "held frame's reason must survive a trailing empty finish: {events:?}"
    );
}

fn text(s: &str) -> CanonicalEvent {
    CanonicalEvent::TextDelta(s.into())
}

#[tokio::test]
async fn statistics_keep_truncated_attempt_separate_from_successful_retry() {
    let state = crate::server::state::compact_test_state();
    let request = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::Responses,
        "client",
    );
    let call = crate::statistics::CallContext::new(
        &request,
        "openai",
        "upstream",
        crate::statistics::CallType::Compact,
    );
    let first = crate::statistics::Attempt::start(
        state.statistics.clone(),
        &call,
        Some("first@example.com"),
    )
    .unwrap();
    let mut first_response = response(&[]);
    first.set_http_status(200);
    first_response.extensions_mut().insert(first);
    let second = crate::statistics::Attempt::start(
        state.statistics.clone(),
        &call,
        Some("retry@example.com"),
    )
    .unwrap();
    let mut second_response = response(&[json!({"text":"partial done"}), finish()]);
    second.set_http_status(200);
    second_response.extensions_mut().insert(second);
    let events: Vec<_> = canonical_events_with_retry(
        first_response,
        state.log.clone(),
        std::time::Duration::from_secs(1),
        move || Box::pin(async move { Ok(second_response) }),
    )
    .collect()
    .await;
    assert!(matches!(events.last(), Some(CanonicalEvent::Finish { .. })));
    let page = state.statistics.list(&Default::default()).unwrap();
    assert_eq!(page.total, 2);
    let interrupted = page
        .items
        .iter()
        .find(|row| row.account_email == "first@example.com")
        .unwrap();
    assert_eq!(interrupted.status, "interrupted");
    assert!(
        interrupted
            .error_message
            .as_deref()
            .unwrap()
            .contains("EOF"),
        "{:?}",
        interrupted.error_message
    );
    assert!(interrupted.usage_json.is_none());
    let completed = page
        .items
        .iter()
        .find(|row| row.account_email == "retry@example.com")
        .unwrap();
    assert_eq!(completed.status, "completed");
    assert!(completed.usage_json.is_some());
    assert_eq!(interrupted.request_id, completed.request_id);
    assert_eq!(completed.call_type, "compact");
}

#[tokio::test]
async fn read_timeout_is_reported_as_exit_reason() {
    let state = crate::server::state::compact_test_state();
    let request = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::Responses,
        "client",
    );
    let call = crate::statistics::CallContext::new(
        &request,
        "openai",
        "upstream",
        crate::statistics::CallType::Inference,
    );
    let attempt = crate::statistics::Attempt::start(
        state.statistics.clone(),
        &call,
        Some("slow@example.com"),
    )
    .unwrap();
    let mut stalled = reqwest::Response::from(
        axum::http::Response::builder()
            .status(200)
            .body(reqwest::Body::wrap_stream(futures_util::stream::pending::<
                Result<axum::body::Bytes, std::io::Error>,
            >()))
            .unwrap(),
    );
    attempt.set_http_status(200);
    stalled.extensions_mut().insert(attempt);
    // 超时后会重发一次;让重发返回 Err,保持测试只关心首个 attempt。
    let events: Vec<_> = canonical_events_with_retry(
        stalled,
        state.log.clone(),
        std::time::Duration::from_millis(50),
        || Box::pin(async { Err(GatewayError::Internal("no retry".into())) }),
    )
    .collect()
    .await;
    assert!(matches!(events.last(), Some(CanonicalEvent::Error { .. })));
    let page = state.statistics.list(&Default::default()).unwrap();
    let message = page.items[0].error_message.as_deref().unwrap();
    assert!(message.contains("read timeout"), "{message}");
}

#[tokio::test]
async fn retries_truncation_before_output_once_ignoring_empty_payloads_and_pings() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let retried = attempts.clone();
    let events: Vec<_> = canonical_events_with_retry(
        response(&[
            json!({"reasoning":"", "text":""}),
            json!({"notification_type":"ping", "text":""}),
        ]),
        log(),
        std::time::Duration::from_secs(20),
        move || {
            Box::pin(async move {
                retried.fetch_add(1, Ordering::SeqCst);
                Ok(response(&[
                    json!({"reasoning":"思"}),
                    json!({"reasoning":"考"}),
                    json!({"text":"你"}),
                    json!({"text":"好世界！"}),
                    finish(),
                ]))
            })
        },
    )
    .collect()
    .await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        &events[..4],
        &[
            CanonicalEvent::ReasoningDelta("思".into()),
            CanonicalEvent::ReasoningDelta("考".into()),
            text("你"),
            text("好世界！")
        ]
    );
    assert!(
        matches!(events.last(), Some(CanonicalEvent::Finish { usage, .. }) if usage.input_tokens == 1 && usage.output_tokens == 2)
    );
}

#[tokio::test]
async fn normal_finish_and_explicit_upstream_error_never_retry() {
    for payloads in [
        vec![json!({"text":"ok"}), finish()],
        vec![json!({"error":{"http_status":502,"message":"explicit error"}})],
    ] {
        let events: Vec<_> = canonical_events_with_retry(
            response(&payloads),
            log(),
            std::time::Duration::from_secs(20),
            || panic!("must not retry explicit terminal events"),
        )
        .collect()
        .await;
        assert!(matches!(
            events.last(),
            Some(CanonicalEvent::Finish { .. } | CanonicalEvent::Error { .. })
        ));
    }
}

#[tokio::test]
async fn second_truncation_is_failure_without_third_attempt() {
    let events: Vec<_> = canonical_events_with_retry(
        response(&[]),
        log(),
        std::time::Duration::from_secs(20),
        || Box::pin(async { Ok(response(&[json!({"text":"AB"})])) }),
    )
    .collect()
    .await;
    assert_eq!(events[0], text("AB"));
    assert!(
        matches!(events.last(), Some(CanonicalEvent::Error { status: 502, message }) if message.contains("prematurely"))
    );
    assert_eq!(events.len(), 2);
}

#[tokio::test]
async fn any_delivered_content_prevents_retry_and_preserves_partial_output() {
    for (payload, expected) in [
        (json!({"text":"半截代码"}), text("半截代码")),
        (
            json!({"reasoning":"thinking"}),
            CanonicalEvent::ReasoningDelta("thinking".into()),
        ),
        (
            json!({"extra_content":{"anthropic":{"thought_signature":"sig"}}}),
            CanonicalEvent::ThoughtSignature("sig".into()),
        ),
        (
            json!({"tool_calls":[{"id":"call_1","name":"edit","arguments":"{}"}]}),
            CanonicalEvent::ToolCall(ToolCall {
                id: "call_1".into(),
                name: "edit".into(),
                arguments: "{}".into(),
            }),
        ),
    ] {
        let events: Vec<_> = canonical_events_with_retry(
            response(&[payload]),
            log(),
            std::time::Duration::from_secs(20),
            || panic!("delivered content must never be replayed"),
        )
        .collect()
        .await;
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], expected);
        assert!(
            matches!(&events[1], CanonicalEvent::Error { status: 502, message } if message.contains("prematurely") && message.contains("continue"))
        );
    }
}

#[tokio::test]
async fn empty_web_search_marker_does_not_prevent_truncation_retry() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let retried = attempts.clone();
    let events: Vec<_> = canonical_events_with_retry(
        response(&[json!({
            "notification_type": "tool_calls",
            "tool_calls": [{"id": "search_1", "name": "web_search", "arguments": "{}"}]
        })]),
        log(),
        std::time::Duration::from_secs(20),
        move || {
            Box::pin(async move {
                retried.fetch_add(1, Ordering::SeqCst);
                Ok(response(&[finish()]))
            })
        },
    )
    .collect()
    .await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert!(matches!(events.last(), Some(CanonicalEvent::Finish { .. })));
}

#[tokio::test]
async fn retry_connection_failure_or_business_error_is_terminal() {
    for connection_error in [true, false] {
        let events: Vec<_> = canonical_events_with_retry(
            response(&[]),
            log(),
            std::time::Duration::from_secs(20),
            move || {
                Box::pin(async move {
                    if connection_error {
                        Err(GatewayError::NoAccount("no account".into()))
                    } else {
                        Ok(response(&[
                            json!({"error":{"http_status":429,"message":"limited"}}),
                        ]))
                    }
                })
            },
        )
        .collect()
        .await;
        assert!(matches!(events.as_slice(), [CanonicalEvent::Error { .. }]));
    }
}

#[tokio::test]
async fn transport_error_after_output_preserves_partial_log_and_request_id_without_retry() {
    let bytes = futures_util::stream::iter(vec![
        Ok(axum::body::Bytes::from_static(
            b"data: {\"text\":\"A\"}\n\n",
        )),
        Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "reset",
        )),
    ]);
    let first = reqwest::Response::from(
        axum::http::Response::builder()
            .status(200)
            .body(reqwest::Body::wrap_stream(bytes))
            .unwrap(),
    );
    let store = log();
    store.insert_request("retry-id", "POST", "/v1/responses", &json!({}));
    let events = debug::REQUEST_ID
        .scope("retry-id".into(), async {
            canonical_events_with_retry(
                first,
                store.clone(),
                std::time::Duration::from_secs(20),
                || panic!("transport errors after output must not replay the request"),
            )
        })
        .await;
    let events: Vec<_> = events.collect().await;
    assert_eq!(events, vec![text("A"), premature_error()]);
    let detail = store.detail("retry-id").unwrap();
    assert_eq!(detail.response_text.unwrap(), r#"{"text":"A"}"#);
}

#[tokio::test]
async fn read_timeout_retries_only_before_output_and_preserves_request_id() {
    for partial in [false, true] {
        let chunk = if partial {
            "data: {\"text\":\"A\"}\n\n"
        } else {
            "data: {\"notification_type\":\"ping\"}\n\n"
        };
        let bytes =
            futures_util::stream::iter([Ok::<_, std::io::Error>(axum::body::Bytes::from(chunk))])
                .chain(futures_util::stream::pending());
        let first = reqwest::Response::from(
            axum::http::Response::builder()
                .status(200)
                .body(reqwest::Body::wrap_stream(bytes))
                .unwrap(),
        );
        let store = log();
        store.insert_request("timeout-id", "POST", "/v1/responses", &json!({}));
        let events = debug::REQUEST_ID
            .scope("timeout-id".into(), async {
                canonical_events_with_retry(
                    first,
                    store.clone(),
                    std::time::Duration::from_millis(5),
                    move || {
                        Box::pin(async move {
                            assert!(!partial, "read timeout after output must not retry");
                            Ok(response(&[json!({"text":"recovered"}), finish()]))
                        })
                    },
                )
            })
            .await;
        let events: Vec<_> = events.collect().await;
        if partial {
            assert_eq!(events, vec![text("A"), premature_error()]);
            assert_eq!(
                store.detail("timeout-id").unwrap().response_text.unwrap(),
                r#"{"text":"A"}"#
            );
        } else {
            assert_eq!(events[0], text("recovered"));
            assert!(matches!(events.last(), Some(CanonicalEvent::Finish { .. })));
            assert!(
                store
                    .detail("timeout-id")
                    .unwrap()
                    .response_text
                    .unwrap()
                    .contains("recovered")
            );
        }
    }
}

#[tokio::test]
async fn dropping_first_stream_never_starts_retry() {
    let events = canonical_events_with_retry(
        response(&[json!({"text":"A"})]),
        log(),
        std::time::Duration::from_secs(20),
        || panic!("cancelled stream must not retry"),
    );
    let mut events = Box::pin(events);
    assert_eq!(events.next().await, Some(text("A")));
    drop(events);
}

#[tokio::test]
async fn responses_adapter_completes_retry_before_output_and_reports_partial_stream_failure() {
    use crate::protocol::{OutboundAdapter, responses::ResponsesOutbound};
    for partial in [false, true] {
        let events = canonical_events_with_retry(
            response(&if partial {
                vec![json!({"text":"A"})]
            } else {
                vec![]
            }),
            log(),
            std::time::Duration::from_secs(20),
            move || {
                Box::pin(async move {
                    assert!(!partial, "partial output must not be replayed");
                    Ok(response(&[json!({"text":"AB"}), finish()]))
                })
            },
        );
        let rendered = ResponsesOutbound::stream("model", events);
        let bytes = axum::body::to_bytes(rendered.into_body(), usize::MAX)
            .await
            .unwrap();
        let frames: Vec<serde_json::Value> = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        let terminal = frames.last().unwrap();
        if partial {
            assert_eq!(terminal["type"], "response.failed");
            assert!(!frames.iter().any(|f| f["type"] == "response.completed"));
            assert!(
                frames
                    .iter()
                    .any(|f| f["type"] == "response.output_text.delta" && f["delta"] == "A")
            );
            assert!(
                terminal["response"]["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("continue")
            );
        } else {
            assert_eq!(terminal["type"], "response.completed");
            assert_eq!(
                terminal["response"]["output"][0]["content"][0]["text"],
                "AB"
            );
            assert_eq!(terminal["response"]["usage"]["output_tokens"], 2);
        }
    }
}

/// web_search 三帧关联(对齐真实客户端回放,charles/extracted_sonnet):
/// tool_calls 帧(调用 id + verbatim arguments)→ references 帧(引用列表)
/// → tool_completed 帧(冒号 key 结果 JSON)。references 事件必须等它的
/// tool_completed 到达后合并下发:call 与 raw_result 都挂上,且在 Finish
/// 之前。
#[tokio::test]
async fn web_search_triplet_merges_call_and_raw_result_before_finish() {
    let raw = r#"[{":title":"T",":url":"https://example.com",":images":[],":summary":"s"}]"#;
    let events: Vec<_> = canonical_events_with_retry(
        response(&[
            json!({
                "notification_type": "tool_calls",
                "tool_calls": [{"name": "web_search", "id": "toolu_01F7Pi2wwJUJvE1cwRxfqWEi",
                                "arguments": "{\"queries\": [\"a b\"], \"country\": \"\"}"}]
            }),
            json!({"references": [{"title": "T", "url": "https://example.com",
                                    "images": [], "summary": "s"}], "text": ""}),
            json!({"notification_type": "tool_completed", "content": raw}),
            json!({"text": "done"}),
            finish(),
        ]),
        log(),
        std::time::Duration::from_secs(20),
        || panic!("complete stream must not be replayed"),
    )
    .collect()
    .await;

    // 事件序:合并事件在 tool_completed 帧下发,必须先于其后到达的 text
    // delta 和 Finish — 不能被暂扣步骤二次吞掉(review 抓过:merged 插回
    // events 后又被 hold 捞走,顺序全乱)。
    let search = events
        .iter()
        .find_map(|event| match event {
            CanonicalEvent::WebSearchReferences(search) if !search.references.is_empty() => {
                Some(search)
            }
            _ => None,
        })
        .expect("merged web search event");
    let call = search.call.as_ref().expect("call attached");
    assert_eq!(call.id, "toolu_01F7Pi2wwJUJvE1cwRxfqWEi");
    assert!(call.arguments.contains("\"queries\": [\"a b\"]"));
    assert_eq!(search.raw_result.as_deref(), Some(raw));
    assert_eq!(search.references.len(), 1);
    let search_pos = events
        .iter()
        .position(|event| matches!(event, CanonicalEvent::WebSearchReferences(s) if !s.references.is_empty()))
        .unwrap();
    let text_pos = events
        .iter()
        .position(|event| matches!(event, CanonicalEvent::TextDelta(t) if t == "done"))
        .unwrap();
    let finish_pos = events
        .iter()
        .position(|event| matches!(event, CanonicalEvent::Finish { .. }))
        .unwrap();
    assert!(
        search_pos < text_pos,
        "the merged event is delivered at its tool_completed frame, before later deltas: {events:?}"
    );
    assert!(search_pos < finish_pos, "{events:?}");
}

/// 同一流里两次搜索:各自的 call/raw_result 不能互串,第一个不能被
/// 第二个的 references 顶掉。
#[tokio::test]
async fn two_web_searches_in_one_stream_keep_their_own_round_trips() {
    let raw1 = r#"[{":title":"one",":url":"https://one.example"}]"#;
    let raw2 = r#"[{":title":"two",":url":"https://two.example"}]"#;
    let events: Vec<_> = canonical_events_with_retry(
        response(&[
            json!({"notification_type": "tool_calls",
                   "tool_calls": [{"name": "web_search", "id": "toolu_a", "arguments": "{\"queries\": [\"first\"]}"}]}),
            json!({"references": [{"title": "one", "url": "https://one.example"}], "text": ""}),
            json!({"notification_type": "tool_completed", "content": raw1}),
            json!({"text": "mid"}),
            json!({"notification_type": "tool_calls",
                   "tool_calls": [{"name": "web_search", "id": "toolu_b", "arguments": "{\"queries\": [\"second\"]}"}]}),
            json!({"notification_type": "tool_completed", "content": raw2}),
            json!({"references": [{"title": "two", "url": "https://two.example"}], "text": "after"}),
            finish(),
        ]),
        log(),
        std::time::Duration::from_secs(20),
        || panic!("complete stream must not be replayed"),
    )
    .collect()
    .await;
    let searches: Vec<&crate::core::event::WebSearch> = events
        .iter()
        .filter_map(|event| match event {
            CanonicalEvent::WebSearchReferences(search) if !search.references.is_empty() => {
                Some(search)
            }
            _ => None,
        })
        .collect();
    assert_eq!(searches.len(), 2, "{events:?}");
    assert_eq!(searches[0].call.as_ref().unwrap().id, "toolu_a");
    assert_eq!(searches[0].raw_result.as_deref(), Some(raw1));
    assert_eq!(searches[1].call.as_ref().unwrap().id, "toolu_b");
    assert_eq!(searches[1].raw_result.as_deref(), Some(raw2));
    // 第一个合并事件在两次搜索之间的 text delta 之前下发。
    let positions: Vec<usize> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| {
            matches!(event, CanonicalEvent::WebSearchReferences(s) if !s.references.is_empty())
                .then_some(index)
        })
        .collect();
    let text_pos = events
        .iter()
        .position(|event| matches!(event, CanonicalEvent::TextDelta(t) if t == "mid"))
        .unwrap();
    assert!(positions[0] < text_pos, "{events:?}");
    assert!(text_pos < positions[1], "{events:?}");
    assert_eq!(events[positions[1] + 1], text("after"), "{events:?}");
}

#[tokio::test]
async fn incomplete_search_cannot_consume_the_next_result_and_flushes_before_late_finish() {
    let events: Vec<_> = canonical_events_with_retry(
        response(&[
            json!({"references":[{"url":"https://first.example"}]}),
            json!({"notification_type":"tool_calls","tool_calls":[{"name":"web_search","id":"second","arguments":"{}"}]}),
            json!({"notification_type":"tool_completed","content":"second result"}),
            json!({"references":[{"url":"https://second.example"}]}),
            json!({"references":[{"url":"https://third.example"}]}),
            json!({"finish_reason":"tool_calls"}),
            json!({"complete":true}),
            json!({"usage":{"input_tokens":3,"output_tokens":6}}),
        ]),
        log(),
        std::time::Duration::from_secs(2),
        || panic!("completed stream"),
    )
    .collect()
    .await;
    use CanonicalEvent::{Finish, WebSearchReferences as Search};
    let [
        Search(first),
        Search(marker),
        Search(second),
        Search(third),
        Finish { reason, usage },
    ] = events.as_slice()
    else {
        panic!("unexpected order: {events:?}")
    };
    assert_eq!(first.references[0].url, "https://first.example");
    assert!(first.raw_result.is_none());
    assert!(marker.references.is_empty());
    assert_eq!(second.call.as_ref().unwrap().id, "second");
    assert_eq!(second.raw_result.as_deref(), Some("second result"));
    assert_eq!(third.references[0].url, "https://third.example");
    assert_eq!(*reason, FinishReason::ToolCalls);
    assert_eq!((usage.input_tokens, usage.output_tokens), (3, 6));
}

#[tokio::test]
async fn error_replaces_pending_finish_after_flushing_references() {
    let events: Vec<_> = canonical_events_with_retry(
        response(&[
            json!({"references":[{"url":"https://first.example"}]}),
            json!({"finish_reason":"stop"}),
            json!({"error":{"http_status":429,"message":"limited"},"usage":{"input_tokens":3}}),
            finish(),
        ]),
        log(),
        std::time::Duration::from_secs(2),
        || panic!("upstream error"),
    )
    .collect()
    .await;
    assert!(
        matches!(events.as_slice(), [CanonicalEvent::WebSearchReferences(search), CanonicalEvent::Error{status:429,..}] if search.references.len() == 1),
        "{events:?}"
    );
}

#[tokio::test]
async fn incomplete_references_flush_before_finish_or_truncation_without_retry() {
    for terminal in [Some(finish()), Some(json!({"finish_reason":"stop"})), None] {
        let mut payloads = vec![json!({"references":[{"url":"https://example.com"}]})];
        let truncated = terminal.is_none();
        payloads.extend(terminal);
        let events: Vec<_> = canonical_events_with_retry(
            response(&payloads),
            log(),
            std::time::Duration::from_secs(2),
            || panic!("references were delivered"),
        )
        .collect()
        .await;
        let [CanonicalEvent::WebSearchReferences(search), last] = events.as_slice() else {
            panic!("unexpected order: {events:?}");
        };
        assert_eq!(search.references.len(), 1);
        assert!(search.raw_result.is_none());
        if truncated {
            assert_eq!(*last, premature_error());
        } else {
            assert!(matches!(last, CanonicalEvent::Finish { .. }));
        }
    }
}
