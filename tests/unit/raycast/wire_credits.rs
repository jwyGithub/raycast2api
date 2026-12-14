use super::*;

#[test]
fn error_classification() {
    let mk = |status: u16, message: &str| RaycastSseError {
        message: Some(message.into()),
        code: None,
        category: None,
        subcode: None,
        http_status: status,
        retry_after: None,
    };

    // 限额:429 / usage_limit / rate_limit。
    assert!(mk(429, "anything").is_usage_limit());
    assert!(!mk(200, "x").is_usage_limit());
    assert!(!mk(403, "confirm your email").is_usage_limit());

    // 邮箱未确认:403 + confirm your email。
    assert!(mk(403, "Please confirm your email address to use AI.").is_unconfirmed());
    assert!(!mk(429, "limit").is_unconfirmed());
    assert!(!mk(403, "forbidden other reason").is_unconfirmed());

    // 账号被风控:subcode=account_unavailable / "flagged for suspicious"。
    assert!(mk(403, "Account flagged for suspicious activity").is_flagged());
    assert!(!mk(403, "confirm your email").is_flagged());
    let by_subcode = RaycastSseError {
        message: None,
        code: None,
        category: None,
        subcode: Some("account_unavailable".into()),
        http_status: 403,
        retry_after: None,
    };
    assert!(by_subcode.is_flagged());
    let other_subcode = RaycastSseError {
        subcode: Some("usage_limit_reached".into()),
        ..by_subcode.clone()
    };
    assert!(!other_subcode.is_flagged());

    // 订阅缺失:402 / "subscription is required"。
    assert!(
        mk(
            402,
            "A Raycast Pro subscription is required to use Raycast AI."
        )
        .is_subscription_required()
    );
    assert!(mk(403, "A Raycast Pro subscription is required.").is_subscription_required());
    assert!(!mk(403, "flagged for suspicious activity").is_subscription_required());
    assert!(!mk(200, "x").is_subscription_required());
}

#[test]
fn content_policy_block_recognized_by_code_subcode_and_message() {
    // 真实样本:code/subcode 双字段齐全(2026-11 线上抓取)。
    let mk = |code: Option<&str>, subcode: Option<&str>, message: Option<&str>| RaycastSseError {
        message: message.map(Into::into),
        code: code.map(Into::into),
        category: None,
        subcode: subcode.map(Into::into),
        http_status: 400,
        retry_after: None,
    };
    assert!(
        mk(
            Some("content_policy_blocked"),
            Some("refusal_blocked"),
            Some("Your request was blocked by the AI provider's safety policy.")
        )
        .is_content_policy_blocked()
    );
    // 只有一个结构化字段也能识别(上游字段可能收敛)。
    assert!(mk(Some("content_policy_blocked"), None, None).is_content_policy_blocked());
    assert!(mk(None, Some("refusal_blocked"), None).is_content_policy_blocked());
    // message 兜底:结构化字段缺失时按特征串识别。
    assert!(
        mk(
            None,
            None,
            Some("blocked by the AI provider's safety policy.")
        )
        .is_content_policy_blocked()
    );
    // 其他错误不误报。
    assert!(
        !mk(Some("usage_limit_reached"), None, Some("limit reached")).is_content_policy_blocked()
    );
    assert!(!mk(None, None, Some("confirm your email")).is_content_policy_blocked());
}

/// 模型列表以 JSON 形式存进 Redis:往返必须保留 `extra`(含大数/浮点/null)。
#[test]
fn raw_model_round_trips_through_json() {
    let raw = r#"{"id":"a","model":"b","provider":"openai","availability":null,
            "context":128000,"pricing":{"in":0.0000025,"big":12345678901234567890},"n":null}"#;
    let model: RaycastRawModel = serde_json::from_str(raw).unwrap();
    let bytes = serde_json::to_vec(&[&model]).unwrap();
    let back: Vec<RaycastRawModel> = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(back[0].extra, model.extra);
    assert_eq!(back[0].availability, None);
    assert_eq!(
        back[0].extra["pricing"]["big"].to_string(),
        "12345678901234567890"
    );
}

#[test]
fn credits_parse_number_and_string_forms() {
    let c: RaycastCredits = serde_json::from_str(
        r#"{ "remaining_balance_credits": "5.5", "total_balance_credits": 10,
                "remaining_balance_usd": "0.55", "next_credits_at": "2026-10-01T00:00:00Z" }"#,
    )
    .unwrap();
    assert_eq!(c.remaining_balance_credits, Some(5.5));
    assert_eq!(c.total_balance_credits, Some(10.0));
    assert_eq!(c.remaining_balance_usd, Some(0.55));
    assert_eq!(c.next_credits_at.as_deref(), Some("2026-10-01T00:00:00Z"));
}
