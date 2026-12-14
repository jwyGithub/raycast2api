use super::*;
#[test]
fn starts_unready_and_claims_only_one_probe() {
    let health = BackendHealth::default();
    assert!(!health.is_working());
    assert!(health.begin_check());
    assert!(!health.begin_check());
}
