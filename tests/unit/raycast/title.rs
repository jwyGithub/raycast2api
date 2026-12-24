use super::*;

fn base_request() -> RaycastChatRequest {
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = vec![crate::core::message::Message::text(
        crate::core::message::Role::User,
        "window11最新版本架构号是多少",
    )];
    crate::raycast::builder::build_chat_request(
        &canonical,
        "anthropic",
        "claude-sonnet-5-5",
        &crate::geo::Region {
            locale: "zh-CN".into(),
            timezone: "Asia/Shanghai".into(),
        },
        test_abilities(),
    )
}

#[test]
fn single_user_message_is_first_turn() {
    assert!(is_first_turn(&base_request()));
}

#[test]
fn agent_preamble_user_message_still_first_turn() {
    // codex agent 首轮:AGENTS.md 指令作为第一条 user 前置 + 真实 prompt,
    // 生产流量形状是 [user, user]——旧"恰好一条 user"判定在这上面永不触发。
    let mut request = base_request();
    request
        .messages
        .insert(0, super::super::wire::RaycastMessage::text("user", "# AGENTS.md instructions"));
    assert!(is_first_turn(&request));
    // 标题文本取最后一条 user(真实 prompt),不是前置指令。
    assert_eq!(
        first_user_text(&request).as_deref(),
        Some("window11最新版本架构号是多少")
    );
}

#[test]
fn assistant_history_disqualifies_first_turn() {
    let mut request = base_request();
    request
        .messages
        .push(super::super::wire::RaycastMessage::text(
            "assistant",
            "earlier reply",
        ));
    request
        .messages
        .push(super::super::wire::RaycastMessage::text(
            "user",
            "follow-up",
        ));
    assert!(!is_first_turn(&request));
}

#[test]
fn tool_history_disqualifies_first_turn() {
    // 上一轮遗留的 tool 结果同样说明不是首轮(网关重建历史时
    // tool 消息只出现在 assistant 轮次之后,但独立防御)。
    let mut request = base_request();
    request
        .messages
        .push(super::super::wire::RaycastMessage::text(
            "tool",
            "result",
        ));
    assert!(!is_first_turn(&request));
}

#[test]
fn compaction_summary_history_disqualifies_first_turn() {
    // 服务端 auto-compact rebuild 产出 [user, user(摘要), user(新prompt)],
    // codex 客户端压缩回放是 [user(摘要), user(prompt)]——都以 user 消息
    // 回放且无 assistant 历史,但那是已进行中的会话,不是新会话。
    let summary = format!(
        "{}\nprevious work summary",
        crate::server::compact::SUMMARY_PREFIX
    );
    let mut request = base_request();
    // 服务端 rebuild 形状:摘要插在中间。
    request
        .messages
        .insert(1, super::super::wire::RaycastMessage::text("user", &summary));
    assert!(!is_first_turn(&request));
    // 客户端回放形状:摘要是首条。
    let mut replayed = base_request();
    replayed
        .messages
        .insert(0, super::super::wire::RaycastMessage::text("user", &summary));
    assert!(!is_first_turn(&replayed));
}

#[test]
fn empty_message_list_is_not_first_turn() {
    // all() 对空列表返回 true,但空请求发标题毫无意义;判定本身兜住,
    // 不依赖 build_title_body 的 None 下游兜底。
    let mut request = base_request();
    request.messages.clear();
    assert!(!is_first_turn(&request));
}

#[test]
fn title_body_matches_capture_shape() {
    let body = build_title_body(&base_request()).unwrap();
    // 键序对齐抓包:locale → additional_system_instructions → messages →
    // source → temperature → model → provider → buffer_id(serde 保留
    // 结构体字段序;serde_json::Value 会丢键序,所以直接对字符串断言)。
    for (key, next) in [
        ("\"locale\"", "\"additional_system_instructions\""),
        ("\"additional_system_instructions\"", "\"messages\""),
        ("\"messages\"", "\"source\""),
        ("\"source\"", "\"temperature\""),
        ("\"temperature\"", "\"model\""),
        ("\"model\"", "\"provider\""),
        ("\"provider\"", "\"buffer_id\""),
    ] {
        let key_pos = body.find(key).unwrap_or_else(|| panic!("{key} missing"));
        let next_pos = body.find(next).unwrap_or_else(|| panic!("{next} missing"));
        assert!(key_pos < next_pos, "key order: {key} must precede {next}");
    }
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(json["source"], "ai_chat_title");
    assert_eq!(json["model"], "gpt-6-luna");
    assert_eq!(json["provider"], "openai");
    assert_eq!(json["temperature"], 0.0);
    let text = json["messages"][0]["content"]["text"].as_str().unwrap();
    assert!(text.starts_with("<user_message>\n"));
    assert!(text.contains("</user_message>\n\nGenerate a specific, descriptive title"));
    assert_eq!(json["locale"], "zh-CN");
    assert_eq!(
        json["additional_system_instructions"],
        "Generate a specific, descriptive title for this chat in 3-6 words. Return only the final title on a single line, with no surrounding quotes, markdown, or punctuation wrapping. Keep it close to the user's original request and use concrete nouns and actions. Keep the concrete identifiers the request or context names, such as pull request and issue numbers (#1234, XRAY-123), channel names, and repository names, instead of generic words like \"inquiry\", \"investigation\", or \"request\". Write it in the same language as the user message when that language can be identified confidently. Otherwise, use English. Do not infer a non-English language from a single ambiguous or misspelled word."
    );
}

/// A model that advertises mid-conversation support and nothing else.
fn test_abilities() -> crate::raycast::builder::ModelAbilities {
    crate::raycast::builder::ModelAbilities {
        mid_conversation: Some(crate::raycast::wire::RaycastMidConversation::Both),
        ..Default::default()
    }
}
