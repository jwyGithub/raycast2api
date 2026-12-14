use super::*;

#[test]
fn rest_envelope_scope_excludes_protocol_and_probe_routes() {
    for path in [
        "/v1/images/generations",
        "/v1/chat/completions",
        "/v1/messages",
        "/v1/messages/count_tokens",
        "/v1/responses",
        "/v1/models",
        "/health",
        "/ready",
    ] {
        assert!(
            !is_rest_api_path(path),
            "{path} must keep its response format"
        );
    }

    for path in [
        "/v1/images/workbench/generations",
        "/v1/accounts",
        "/v1/logs/list",
        "/v1/logs/detail",
    ] {
        assert!(is_rest_api_path(path), "{path} must use the REST envelope");
    }
}
