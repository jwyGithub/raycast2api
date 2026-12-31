use super::*;
use crate::account::wire::AccountInfo;

fn info(remaining: Option<f64>) -> AccountInfo {
    AccountInfo {
        remaining_credits: remaining,
        ..AccountInfo::default()
    }
}

#[test]
fn expired_trial_is_removed_even_without_pro_credits() {
    let store = Arc::new(AccountStore::new(
        crate::storage::db::Db::open(":memory:").unwrap(),
    ));
    let record = serde_json::from_value(
            serde_json::json!({"user":{"email":"trial@test"},"device_id":"1111111111111111111111111111111111111111111111111111111111111111","access_token":"rca_trial"}),
        )
        .unwrap();
    store.upsert(&record).unwrap();
    let info = AccountInfo {
        has_pro_features: Some(false),
        remaining_credits: Some(0.0),
        trial_days_left: Some(0),
        ..Default::default()
    };
    store
        .update_info_with_availability("trial@test", &info, decide(&info))
        .unwrap();
    assert!(!store.get("trial@test").unwrap().unwrap().available);
}

#[test]
fn refresh_errors_only_remove_explicitly_rejected_accounts() {
    let store = AccountStore::new(crate::storage::db::Db::open(":memory:").unwrap());
    let record = serde_json::from_value(serde_json::json!({
            "user": { "email": "refresh@x" },
            "device_id": "1111111111111111111111111111111111111111111111111111111111111111", "access_token": "test-token"
        }))
        .unwrap();
    store.upsert(&record).unwrap();

    for (status, message, unavailable) in [
        (
            403,
            r#"{"error":"Account flagged for suspicious activity, please contact support."}"#,
            true,
        ),
        (403, r#"{"subcode":"account_unavailable"}"#, true),
        (402, "A Raycast Pro subscription is required", true),
        (403, "<html>Forbidden</html>", false),
        (429, "Too many requests", false),
        (503, "Service unavailable", false),
    ] {
        store.set_available("refresh@x", true, None).unwrap();
        record_refresh_error(
            &store,
            "refresh@x",
            &GatewayError::Upstream {
                status,
                message: message.into(),
            },
        )
        .unwrap();
        let row = store.get("refresh@x").unwrap().unwrap();
        assert_eq!(row.available, !unavailable, "{status}: {message}");
        if unavailable {
            assert!(row.unavailable_reason.unwrap().contains(message));
            assert!(matches!(
                store.next_available(),
                Err(GatewayError::NoAccount(_))
            ));
        }
    }

    record_refresh_error(
        &store,
        "refresh@x",
        &GatewayError::Internal("network error".into()),
    )
    .unwrap();
    assert!(store.get("refresh@x").unwrap().unwrap().available);
    store
        .mark_unavailable("refresh@x", "existing reason")
        .unwrap();
    record_refresh_error(
        &store,
        "refresh@x",
        &GatewayError::Internal("network error".into()),
    )
    .unwrap();
    assert!(!store.get("refresh@x").unwrap().unwrap().available);
}

#[test]
fn zero_or_negative_credits_mark_unavailable() {
    assert!(matches!(
        decide(&info(Some(0.0))),
        AvailabilityDecision::MarkUnavailable(_)
    ));
    assert!(matches!(
        decide(&info(Some(-1.0))),
        AvailabilityDecision::MarkUnavailable(_)
    ));
}

#[test]
fn positive_credits_restore() {
    assert_eq!(
        decide(&info(Some(0.01))),
        AvailabilityDecision::MarkAvailable
    );
}

#[test]
fn unknown_credits_keep_state() {
    assert_eq!(decide(&info(None)), AvailabilityDecision::Keep);
}

#[test]
fn non_pro_zero_credits_keep_state() {
    // 试用号 credits 恒为 0:不摘、不恢复,交给冷却/试用到期逻辑。
    let mut i = info(Some(0.0));
    i.has_pro_features = Some(false);
    assert_eq!(decide(&i), AvailabilityDecision::Keep);

    // 正余额的试用号同样不触发 MarkAvailable(credits 对其无意义)。
    let mut j = info(Some(5.0));
    j.has_pro_features = Some(false);
    assert_eq!(decide(&j), AvailabilityDecision::Keep);
}

#[test]
fn unknown_pro_flag_keeps_credit_decision() {
    // has_pro_features = None:维持旧行为,credits 判定生效。
    assert!(matches!(
        decide(&info(Some(0.0))),
        AvailabilityDecision::MarkUnavailable(_)
    ));

    // 显式 Pro 号 credits=0 照旧摘除。
    let mut i = info(Some(0.0));
    i.has_pro_features = Some(true);
    assert!(matches!(
        decide(&i),
        AvailabilityDecision::MarkUnavailable(_)
    ));

    // Pro 号有余额照旧恢复。
    let mut j = info(Some(1.0));
    j.has_pro_features = Some(true);
    assert_eq!(decide(&j), AvailabilityDecision::MarkAvailable);
}

#[test]
fn trial_expiry_only_for_exhausted_days() {
    let mut i = info(Some(10.0));
    assert!(!trial_expired(&i));
    i.trial_days_left = Some(0);
    assert!(trial_expired(&i));
    i.trial_days_left = Some(-1);
    assert!(trial_expired(&i));
    i.trial_days_left = Some(3);
    assert!(!trial_expired(&i));
    i.trial_days_left = None;
    assert!(!trial_expired(&i));
}
