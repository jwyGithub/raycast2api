use super::*;

#[test]
fn renewal_preserves_error_kinds_and_requires_persistence() {
    use crate::error::GatewayError;
    let store = AccountStore::new(crate::storage::db::Db::open(":memory:").unwrap());
    assert!(matches!(
        persist_outcome(&store, "missing", TokenRenewalOutcome::InvalidGrant),
        Err(GatewayError::TokenInvalid { .. })
    ));
    assert!(matches!(
        persist_outcome(
            &store,
            "missing",
            TokenRenewalOutcome::Failed("network".into())
        ),
        Err(GatewayError::Upstream { status: 502, .. })
    ));
    assert!(matches!(
        persist_outcome(
            &store,
            "missing",
            TokenRenewalOutcome::Renewed {
                access_token: "rca_new".into(),
                refresh_token: Some("new".into())
            }
        ),
        Err(GatewayError::Internal(_))
    ));
}

#[tokio::test]
async fn concurrent_stale_snapshots_reuse_rotated_credentials() {
    let state = crate::server::state::compact_test_state();
    let record: crate::account::wire::AccountRecord = serde_json::from_value(serde_json::json!({"user":{"email":"renew@test"},"device_id":"1111111111111111111111111111111111111111111111111111111111111111","access_token":"rca_old","refresh_token":"old"})).unwrap();
    state.accounts.upsert(&record).unwrap();
    let old = state.accounts.get("renew@test").unwrap().unwrap();
    let lock = state.accounts.renewal_lock("renew@test");
    let guard = lock.lock().await;
    let a = auto_renew(&state.accounts, &state.dispatcher.client, &old);
    let b = auto_renew(&state.accounts, &state.dispatcher.client, &old);
    state
        .accounts
        .update_tokens("renew@test", "rca_new", Some("new"))
        .unwrap();
    drop(guard);
    let (a, b) = tokio::join!(a, b);
    assert_eq!(a.unwrap(), "rca_new");
    assert_eq!(b.unwrap(), "rca_new");
}

#[test]
fn outcome_is_debug() {
    // 简单保证枚举可打印(日志用)。
    let o = TokenRenewalOutcome::Failed("x".into());
    assert!(format!("{o:?}").contains("x"));
}
