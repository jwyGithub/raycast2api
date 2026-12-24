use super::*;

#[test]
fn in_stream_error_payload_becomes_error_event() {
    // Real capture: Raycast rejects an exhausted account inside a 200 SSE
    // stream instead of returning an HTTP error status.
    let payload = r#"{"error":{"message":"You've reached your free trial limit of 25 AI requests per hour. Upgrade to Raycast Pro to continue, or try again in 7 minutes.","type":"model_rate_limit_reached_error","category":"usage_limit","code":"usage_limit_reached","subcode":"model_usage_limited","retryable":true,"request_id":"334ff406","retry_after":447,"http_status":429}}"#;
    let events = parse_events(payload, &mut Vec::new());
    assert_eq!(events.len(), 1);
    match &events[0] {
        CanonicalEvent::Error { status, message } => {
            assert_eq!(*status, 429);
            assert!(message.contains("free trial limit"));
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn content_policy_block_gets_gateway_hint() {
    // Real capture: the provider's safety policy blocked the request
    // content (CoT-extraction phrasing in a Claude Code system reminder).
    let payload = r#"{"error":{"message":"Your request was blocked by the AI provider's safety policy. Please rephrase your message and try again.","type":"refusal_error","category":"provider","code":"content_policy_blocked","subcode":"refusal_blocked","retryable":false,"request_id":"415c5146","http_status":400}}"#;
    let events = parse_events(payload, &mut Vec::new());
    match &events[0] {
        CanonicalEvent::Error { status, message } => {
            assert_eq!(*status, 400);
            assert!(message.contains("safety policy"));
            assert!(message.contains("[gateway hint]"));
            assert!(message.contains("thinking process"));
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn content_policy_hint_not_appended_for_other_errors() {
    let payload = r#"{"error":{"message":"explicit error","http_status":502}}"#;
    let events = parse_events(payload, &mut Vec::new());
    match &events[0] {
        CanonicalEvent::Error { message, .. } => {
            assert!(!message.contains("[gateway hint]"));
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

/// 生图生命周期:`generating_image` 通知 → started 事件;带 `image` URL
/// 的 chunk → markdown 图文 delta(三个协议客户端都能渲染)。
#[test]
fn image_generation_lifecycle_yields_started_and_image_event() {
    let mut notifications = Vec::new();
    let events = parse_events(
        r#"{"notification_type":"generating_image","image_size":"1024x1024","image_count":2}"#,
        &mut notifications,
    );
    match &events[0] {
        CanonicalEvent::ImageGenerationStarted { size, count } => {
            assert_eq!(size.as_deref(), Some("1024x1024"));
            assert_eq!(*count, Some(2));
        }
        other => panic!("expected ImageGenerationStarted, got {other:?}"),
    }

    // 生成完成现在发 ImageGenerated,由 stream 层下载转 data URL。
    let events = parse_events(
        r#"{"image":"https://cdn.example.com/gen/abc.png","text":""}"#,
        &mut Vec::new(),
    );
    match &events[0] {
        CanonicalEvent::ImageGenerated { url } => {
            assert_eq!(url, "https://cdn.example.com/gen/abc.png");
        }
        other => panic!("expected ImageGenerated, got {other:?}"),
    }
}

#[test]
fn ignores_notifications_pings_and_sentinels() {
    let mut notifications = Vec::new();
    assert!(parse_events(DONE_SENTINEL, &mut notifications).is_empty());
    assert!(
        parse_events(
            r#"{"notification_type":"ping","notification":"","text":""}"#,
            &mut notifications
        )
        .is_empty()
    );
    assert!(parse_events("not json", &mut notifications).is_empty());
}

/// `{"complete":true}` 是生图流的正常收尾(usage 在前一 payload):
/// 必须发 Finish,否则 stream 层把干净收尾误判为断流。
#[test]
fn complete_sentinel_terminates_the_stream_normally() {
    let events = parse_events(r#"{"complete":true}"#, &mut Vec::new());
    assert!(
        matches!(events.as_slice(), [CanonicalEvent::Finish { reason: FinishReason::Stop, usage } ]
                if usage.input_tokens == 0 && usage.output_tokens == 0)
    );
    // finish_reason 优先:两者同时出现时只发一个 Finish。
    let events = parse_events(
        r#"{"complete":true,"finish_reason":"stop","usage":{"input_tokens":5,"output_tokens":2}}"#,
        &mut Vec::new(),
    );
    assert!(
        matches!(events.as_slice(), [CanonicalEvent::Finish { usage, .. }] if usage.input_tokens == 5)
    );
}

/// 服务端已执行的 remote tool_call(notification_type:"tool_calls"):
/// 不下发 ToolCall 事件(harness 会去应答一个上游已结算的调用),
/// 只留日志。
#[test]
fn image_tool_arguments_are_extracted_from_remote_tool_calls() {
    // 真实捕获形态(image.txt):arguments 是字符串化的 JSON。
    let payload = r#"{"text":"","notification":"","notification_type":"tool_calls","tool_calls":[{"name":"gpt_image","arguments":"{\"image_description\":\"an icon\",\"resolution\":\"square\"}","id":"call_x"}]}"#;
    let arguments = extract_image_tool_arguments(payload).unwrap();
    assert!(arguments.contains("image_description"));
    assert!(arguments.contains("square"));

    // 上游自选其他图像工具(抓包 2026-12-10:flux)同样提取。
    let flux = r#"{"notification_type":"tool_calls","tool_calls":[{"name":"flux","arguments":"{\"aspect_ratio\":\"9:16\",\"image_description\":\"portrait\"}","id":"call_f"}]}"#;
    let arguments = extract_image_tool_arguments(flux).unwrap();
    assert!(arguments.contains("aspect_ratio"));

    // 非 gpt_image 工具 / 非 tool_calls 载荷:None。
    assert!(extract_image_tool_arguments(
            r#"{"notification_type":"tool_calls","tool_calls":[{"name":"other","arguments":"{}","id":"c"}]}"#
        )
        .is_none());
    assert!(extract_image_tool_arguments(r#"{"text":"hi"}"#).is_none());
    assert!(extract_image_tool_arguments("not json").is_none());
}

#[test]
fn server_executed_remote_tool_calls_are_dropped_not_forwarded() {
    let mut notifications = Vec::new();
    let events = parse_events(
        r#"{"text":"","notification":"","notification_type":"tool_calls","tool_calls":[{"name":"gpt_image","arguments":"{\"prompt\":\"cat\"}","id":"call_1"}]}"#,
        &mut notifications,
    );
    assert!(
        events.is_empty(),
        "remote tool calls must not reach the client"
    );
}

#[test]
fn server_executed_web_search_keeps_internal_marker_without_forwarding_call() {
    let events = parse_events(
        r#"{"notification_type":"tool_calls","tool_calls":[{"name":"web_search","arguments":"{}","id":"t1"}]}"#,
        &mut Vec::new(),
    );
    assert!(
        matches!(events.as_slice(), [CanonicalEvent::WebSearchReferences(search)]
            if search.references.is_empty() && search.call.is_none() && search.raw_result.is_none())
    );
}

#[test]
fn preceding_notification_is_attached_to_stream_error() {
    let mut notifications = Vec::new();
    assert!(parse_events(
            r#"{"notification_type":"model_updated","notification":"No valid Advanced AI subscription. Using claude-haiku-5-5 instead"}"#,
            &mut notifications,
        )
        .is_empty());

    let events = parse_events(
        r#"{"error":{"message":"Something went wrong. Please try again in a few minutes.","http_status":500}}"#,
        &mut notifications,
    );
    assert!(matches!(
        events.as_slice(),
        [CanonicalEvent::Error { status: 500, message }]
            if message.contains("Something went wrong")
                && message.contains("No valid Advanced AI subscription")
                && message.contains("Using claude-haiku-5-5 instead")
    ));
    assert!(notifications.is_empty());
}

#[test]
fn text_delta_becomes_text_event() {
    let events = parse_events(r#"{"text":"hello"}"#, &mut Vec::new());
    assert_eq!(events.len(), 1);
    matches!(&events[0], CanonicalEvent::TextDelta(t) if t == "hello");
}

#[test]
fn reasoning_and_signature_events() {
    let events = parse_events(r#"{"reasoning":"think","text":""}"#, &mut Vec::new());
    assert!(matches!(events.as_slice(), [CanonicalEvent::ReasoningDelta(t)] if t == "think"));

    let events = parse_events(
        r#"{"reasoning":"","text":"","extra_content":{"anthropic":{"thought_signature":"sig"}}}"#,
        &mut Vec::new(),
    );
    assert!(matches!(events.as_slice(), [CanonicalEvent::ThoughtSignature(s)] if s == "sig"));
}

#[test]
fn same_payload_signature_comes_after_reasoning_delta() {
    // The Anthropic encoder can only attach a signature to an OPEN thinking
    // block, so for a payload carrying both the delta must be emitted first
    // (observed: gemini-4-neon imagegen workbench payloads ride
    // extra_content.openai.thought_signature next to reasoning text).
    let events = parse_events(
        r#"{"reasoning":"thought","text":"","extra_content":{"openai":{"thought_signature":"sig"}}}"#,
        &mut Vec::new(),
    );
    assert!(matches!(
        events.as_slice(),
        [CanonicalEvent::ReasoningDelta(t), CanonicalEvent::ThoughtSignature(s)]
            if t == "thought" && s == "sig"
    ));
}

#[test]
fn finish_with_usage() {
    let events = parse_events(
        r#"{"text":"","finish_reason":"stop","usage":{"input_tokens":5,"output_tokens":7,"cached_tokens":1}}"#,
        &mut Vec::new(),
    );
    assert_eq!(events.len(), 1);
    match &events[0] {
        CanonicalEvent::Finish { reason, usage } => {
            assert_eq!(*reason, FinishReason::Stop);
            assert_eq!(usage.input_tokens, 5);
            assert_eq!(usage.output_tokens, 7);
            assert_eq!(usage.cached_tokens, 1);
        }
        other => panic!("expected Finish, got {other:?}"),
    }
}

#[test]
fn tool_calls_then_finish() {
    let events = parse_events(
        r#"{"finish_reason":"tool_calls","text":"","tool_calls":[{"name":"ask","arguments":"{}","id":"t1"}],"usage":{"input_tokens":1,"output_tokens":2,"cached_tokens":0}}"#,
        &mut Vec::new(),
    );
    assert_eq!(events.len(), 2);
    assert!(matches!(&events[0], CanonicalEvent::ToolCall(c) if c.id == "t1" && c.name == "ask"));
    assert!(matches!(
        &events[1],
        CanonicalEvent::Finish {
            reason: FinishReason::ToolCalls,
            ..
        }
    ));
}

/// Server-side web_search citations ride their own `{references:[...],
/// text:""}` payload (real capture 2026-12-15: 15 entries with
/// title/url/images/summary). They must surface as a first-class event.
#[test]
fn references_payload_becomes_web_search_references_event() {
    let payload = r#"{"references":[
        {"title":"Langfuse gateways","url":"https://langfuse.com/gateways","images":[],"summary":"Comparison table"},
        {"title":"https://flockllm.com/","url":"https://flockllm.com/","images":[],"summary":""},
        {"url":"https://example.org/no-title"},
        {"title":"","url":""}
    ],"text":""}"#;
    let events = parse_events(payload, &mut Vec::new());
    assert_eq!(events.len(), 1);
    match &events[0] {
        CanonicalEvent::WebSearchReferences(search) => {
            let references = &search.references;
            // The empty-url entry is dropped; the title-less one falls back to
            // the URL; the empty-summary one carries no summary.
            assert_eq!(references.len(), 3);
            assert_eq!(references[0].title, "Langfuse gateways");
            assert_eq!(references[0].url, "https://langfuse.com/gateways");
            assert_eq!(references[0].summary.as_deref(), Some("Comparison table"));
            assert_eq!(references[1].title, "https://flockllm.com/");
            assert!(references[1].summary.is_none());
            assert_eq!(references[2].title, "https://example.org/no-title");
        }
        other => panic!("expected WebSearchReferences, got {other:?}"),
    }
}

#[test]
fn empty_references_payload_keeps_web_search_marker() {
    let events = parse_events(r#"{"references":[],"text":""}"#, &mut Vec::new());
    assert!(
        matches!(events.as_slice(), [CanonicalEvent::WebSearchReferences(search)]
            if search.references.is_empty())
    );
}

/// The `tool_calls` frame's web_search call is captured as Frame metadata
/// (real id + verbatim arguments string) while the client-visible event stays
/// the empty marker (the server already ran the call; forwarding it would make
/// harnesses answer a settled function_call).
#[test]
fn web_search_tool_calls_frame_captures_call_metadata() {
    let frame = parse_frame(
        r#"{"text":"","notification":"","notification_type":"tool_calls","tool_calls":[{"name":"web_search","arguments":"{\"queries\": [\"a b\", \"c\"], \"exploratory_query\": \"a b\", \"exact_query\": \"a b\", \"country\": \"\"}","id":"toolu_01F7Pi2wwJUJvE1cwRxfqWEi"}]}"#,
        &mut Vec::new(),
    );
    let call = frame.web_search_call.expect("call captured");
    assert_eq!(call.id, "toolu_01F7Pi2wwJUJvE1cwRxfqWEi");
    assert_eq!(call.name, "web_search");
    // Verbatim, not re-serialized: the spacing inside must survive.
    assert!(call.arguments.contains("\"queries\": [\"a b\", \"c\"]"));
    assert!(
        matches!(frame.events.as_slice(), [CanonicalEvent::WebSearchReferences(search)]
            if search.references.is_empty())
    );
}

/// The `tool_completed` frame's content string — the colon-keyed references
/// JSON the real client replays verbatim as the tool message's `content.text`
/// — is captured as Frame metadata and produces no client-visible event.
#[test]
fn web_search_tool_completed_frame_captures_raw_result() {
    let frame = parse_frame(
        r#"{"text":"","notification":"","notification_type":"tool_completed","content":"[{\":title\":\"T\",\":url\":\"https://example.com\",\":images\":[],\":summary\":\"s\"}]"}"#,
        &mut Vec::new(),
    );
    let raw = frame.web_search_result.expect("content captured");
    // Verbatim, byte-for-byte — the replay must send exactly what the
    // upstream produced, including the colon-keyed field names.
    assert_eq!(
        raw,
        r#"[{":title":"T",":url":"https://example.com",":images":[],":summary":"s"}]"#
    );
    assert!(frame.events.is_empty());
    assert!(frame.web_search_call.is_none());
}

#[test]
fn image_tool_failed_frame_is_extracted_with_call_id() {
    let mut notes = Vec::new();
    let frame = parse_frame(
        r#"{"notification":"blocked","notification_type":"tool_failed","id":"call_1","image_generation":true,"text":""}"#,
        &mut notes,
    );
    assert_eq!(frame.tool_failed, Some(("call_1".into(), "blocked".into())));
    let frame = parse_frame(
        r#"{"notification_type":"tool_calls","tool_calls":[{"name":"gpt_image","arguments":"{}","id":"call_2"}]}"#,
        &mut notes,
    );
    assert_eq!(frame.image_call_id.as_deref(), Some("call_2"));
}

/// 网关让模型在每个 host 工具调用里填 `__raycast_tool_call_description`
/// (见 builder),但它是 Raycast 界面用的摘要,客户端协议没有它的位置。
/// 真客户端执行工具前同样先剥掉它(bundle `TOt`);留在参数里会作为未知
/// 参数进入客户端工具,严格校验的工具会直接拒绝。只有带该参数的调用才被
/// 重新序列化,其余调用的 arguments 保持逐字节原样。
#[test]
fn client_call_description_argument_never_leaves_the_gateway() {
    // 真实回放形态(charles/extracted_sonnet/18-req.json 的 bash 调用)。
    let payload = r#"{"tool_calls":[
        {"id":"c1","name":"bash","arguments":"{\"command\":\"ls\",\"__raycast_tool_call_description\":\"List files in the registry\"}"},
        {"id":"c2","name":"bash","arguments":"{ \"command\": \"ls\" }"},
        {"id":"c3","name":"bash","arguments":"not json"},
        {"id":"c4","name":"web_search","arguments":"{\"queries\":[\"a\"]}"},
        {"id":"c5","name":"write","arguments":"{\"file_path\":\"__raycast_tool_call_description.md\",\"content\":\"x\"}"}
    ]}"#;
    let events = parse_events(payload, &mut Vec::new());
    let calls: Vec<ToolCall> = events
        .into_iter()
        .filter_map(|event| match event {
            CanonicalEvent::ToolCall(call) => Some(call),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 5);
    assert_eq!(calls[0].arguments, r#"{"command":"ls"}"#);
    // 不带该参数的调用保持原样(包括空白与非法 JSON)。
    assert_eq!(calls[1].arguments, "{ \"command\": \"ls\" }");
    assert_eq!(calls[2].arguments, "not json");
    assert_eq!(calls[3].arguments, r#"{"queries":["a"]}"#);
    // 键名只出现在某个值里,并不是顶层键:解析后没有东西可删,原样返回。
    assert_eq!(
        calls[4].arguments,
        r#"{"file_path":"__raycast_tool_call_description.md","content":"x"}"#
    );
}
