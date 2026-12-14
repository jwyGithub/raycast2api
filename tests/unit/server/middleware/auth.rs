use super::*;

fn key_from(pairs: &[(&str, &str)]) -> Option<String> {
    let mut headers = axum::http::HeaderMap::new();
    for (name, value) in pairs {
        headers.insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            axum::http::HeaderValue::from_str(value).unwrap(),
        );
    }
    extract_api_key(&headers)
}

#[test]
fn bearer_header_is_recognized() {
    assert_eq!(
        key_from(&[("authorization", "Bearer sk-123")]),
        Some("sk-123".into())
    );
}

#[test]
fn anthropic_x_api_key_is_recognized() {
    assert_eq!(key_from(&[("x-api-key", "sk-123")]), Some("sk-123".into()));
}

#[test]
fn bearer_wins_over_x_api_key() {
    assert_eq!(
        key_from(&[
            ("authorization", "Bearer openai-key"),
            ("x-api-key", "anthropic-key")
        ]),
        Some("openai-key".into())
    );
}

#[test]
fn missing_or_non_bearer_authorization_falls_through() {
    // 无头
    assert_eq!(key_from(&[]), None);
    // Authorization 存在但不是 Bearer 形式 → 落到 x-api-key(缺失) → None
    assert_eq!(key_from(&[("authorization", "Basic abc")]), None);
    // 非 Bearer + x-api-key → 用 x-api-key
    assert_eq!(
        key_from(&[("authorization", "Basic abc"), ("x-api-key", "k")]),
        Some("k".into())
    );
}
