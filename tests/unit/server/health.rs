use super::*;

#[test]
fn only_upstream_server_errors_clear_readiness() {
    use crate::error::GatewayError;
    let health = BackendHealth::default();
    health.mark_working();
    health.observe_error(&GatewayError::UsageTrackingUnavailable);
    health.observe_error(&GatewayError::NoAccount("empty".into()));
    health.observe_upstream_status(429);
    assert!(health.is_working());
    health.observe_error(&GatewayError::Upstream {
        status: 504,
        message: "timeout".into(),
    });
    assert!(!health.is_working());
}

#[test]
fn starts_unready_and_claims_only_one_probe() {
    let health = BackendHealth::default();
    assert!(!health.is_working());
    assert!(health.begin_check());
    assert!(!health.begin_check());
}
