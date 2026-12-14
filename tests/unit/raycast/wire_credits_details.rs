use super::*;

#[test]
fn parses_credits_details_shape() {
    let raw = r#"{
            "total_credits": "12.5",
            "buckets": [
                {"amount_credits": 3.2, "starts_at": "2026-10-29T00:00:00Z", "ends_at": "2026-10-29T01:00:00Z"}
            ],
            "grants": [
                {"kind": "allowance", "amount_credits": "500", "remaining_credits": 12.5,
                 "created_at": "2026-10-01T00:00:00Z", "expires_at": null}
            ]
        }"#;
    let d: RaycastCreditsDetails = serde_json::from_str(raw).unwrap();
    assert_eq!(d.total_credits, Some(12.5));
    assert_eq!(d.buckets.len(), 1);
    assert_eq!(d.buckets[0].amount_credits, Some(3.2));
    assert_eq!(d.grants[0].kind.as_deref(), Some("allowance"));
    assert_eq!(d.grants[0].remaining_credits, Some(12.5));
    assert!(d.grants[0].expires_at.is_none());
}

#[test]
fn parses_trial_status_tolerantly() {
    let d: RaycastTrialStatus =
        serde_json::from_str(r#"{"trial_limits": {"ai_requests_per_hour": 25}}"#).unwrap();
    assert_eq!(d.trial_limits.unwrap().ai_requests_per_hour, Some(25.0));
    let empty: RaycastTrialStatus = serde_json::from_str(r#"{}"#).unwrap();
    assert!(empty.trial_limits.is_none());
}
