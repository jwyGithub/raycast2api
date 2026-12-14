use super::*;

#[test]
fn background_id_is_dash() {
    // 不在请求作用域内 → current_request_id 返回 "-"。
    assert_eq!(current_request_id(), BACKGROUND_REQUEST_ID);
    assert!(!in_request_scope());
}
