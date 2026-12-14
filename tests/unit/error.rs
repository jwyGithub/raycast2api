use super::GatewayError;

#[tokio::test]
async fn reqwest_error_keeps_source_chain() {
    let e = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get("http://127.0.0.1:1/")
        .send()
        .await
        .unwrap_err();
    let head = format!("upstream request error: {e}");
    let error = GatewayError::from(e);
    let GatewayError::Upstream {
        status: 502,
        message,
    } = &error
    else {
        panic!("expected Upstream 502, got {error:?}");
    };
    assert!(message.len() > head.len(), "chain missing: {message}");
    println!("{message}");
    assert_eq!(
        axum::response::IntoResponse::into_response(error).status(),
        axum::http::StatusCode::BAD_GATEWAY
    );
}

#[test]
fn reqwest_builder_error_stays_internal() {
    let e = reqwest::Client::new().get("not a url").build().unwrap_err();
    assert!(matches!(GatewayError::from(e), GatewayError::Internal(_)));
}
