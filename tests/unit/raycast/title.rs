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
