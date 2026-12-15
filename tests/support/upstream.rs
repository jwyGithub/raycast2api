use crate::server::state::compact_test_state;
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;

pub(crate) fn usage() -> Value {
    json!({"input_tokens":116861,"output_tokens":680,"cached_tokens":116291,
        "input_cost":0.0130526,"output_cost":0.0068,"input_credits":1.3053,
        "output_credits":0.68,"total_cost":0.0198526,"total_credits":1.9853,
        "future_field":{"preserved":true}})
}

pub(crate) async fn upstream_fixture() -> (
    crate::server::state::SharedState,
    tokio::task::JoinHandle<()>,
) {
    upstream_reply(
        StatusCode::OK,
        format!(
            "data: {}\n\n",
            json!({"text":"summary or answer", "finish_reason":"stop","usage":usage()})
        ),
    )
    .await
}

pub(crate) async fn upstream_reply(
    status: StatusCode,
    body: String,
) -> (
    crate::server::state::SharedState,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::Router::new().route(
                "/",
                axum::routing::post(
                    move |headers: axum::http::HeaderMap, _: axum::body::Bytes| async move {
                        let mut response_headers = axum::http::HeaderMap::new();
                        response_headers.insert("x-upstream-accept", headers["accept"].clone());
                        response_headers.append("set-cookie", "a=secret-cookie".parse().unwrap());
                        response_headers.append("set-cookie", "b=secret-cookie".parse().unwrap());
                        (status, response_headers, body)
                    },
                ),
            ),
        )
        .await
        .unwrap();
    });
    let mut state = compact_test_state();
    let inner = Arc::get_mut(&mut state).unwrap();

    // Keep region lookup inside this fixture as well. The local router has no geo response.
    let probe = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{address}")).unwrap())
        .build()
        .unwrap();
    let regions = Arc::new(crate::geo::EgressResolver::new(
        probe,
        crate::geo::test_region(),
    ));
    inner.dispatcher = inner.dispatcher.clone().with_regions(regions);
    inner.dispatcher.client.chat_url = Some(format!("http://{address}/"));
    inner
        .accounts
        .upsert(
            &serde_json::from_value(
                json!({"user":{"email":"actual@example.com"},"device_id":"1111111111111111111111111111111111111111111111111111111111111111","access_token":"fixture-token"}),
            )
            .unwrap(),
        )
        .unwrap();
    inner
        .accounts
        .set_use_status("actual@example.com", "enable")
        .unwrap();
    (state, server)
}
