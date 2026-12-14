use super::*;

#[test]
fn record_extracts_email_from_user() {
    let rec: AccountRecord = serde_json::from_str(
        r#"{ "tag": "a", "user": { "email": "x@y.z", "id": 1 },
                "access_token": "rca_abc", "refresh_token": "r",
                "obtained_at": "2026-09-14T00:00:00Z" }"#,
    )
    .unwrap();
    assert_eq!(rec.email().as_deref(), Some("x@y.z"));
}

#[test]
fn record_without_email_or_user_is_tolerant() {
    // user 缺失或没有 email 都返回 None,而不是报错。
    let rec: AccountRecord = serde_json::from_str(r#"{ "access_token": "t" }"#).unwrap();
    assert_eq!(rec.email(), None);
}

#[test]
fn token_masking() {
    assert_eq!(mask_token("rca_1234567890abcdef"), "rca_1234...");
    assert_eq!(mask_token("short"), "short...");
}
