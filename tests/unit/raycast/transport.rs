use super::SendContext;
use crate::raycast::client::{AccountProxy, AccountRoute};
use axum::{Router, routing::get};
#[tokio::test]
async fn statistics_record_each_network_channel_and_pending_header_cancellation() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/", get(|| async { "ok" })).route(
                "/pending",
                get(|| async { std::future::pending::<&'static str>().await }),
            ),
        )
        .await
        .unwrap();
    });
    let state = crate::server::state::compact_test_state();
    let mut client = state.dispatcher.client.clone();
    client.http = reqwest::Client::builder().no_proxy().build().unwrap();
    client.account_route = AccountRoute::Proxy(AccountProxy {
        id: "unreachable".into(),
        revision: "v1".into(),
        fallback_direct: true,
        http: reqwest::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap())
            .build()
            .unwrap(),
        chat_http: client.chat_http.clone(),
    });
    let canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::Responses,
        "client",
    );
    let mut call = crate::statistics::CallContext::new(
        &canonical,
        "openai",
        "upstream",
        crate::statistics::CallType::Inference,
    );
    let reserved =
        crate::statistics::Attempt::start(state.statistics.clone(), &call, None).unwrap();
    let region = crate::geo::test_region();
    call.upstream_region = Some(region.clone());
    let request = client
        .http
        .get(format!("http://{address}/"))
        .build()
        .unwrap();
    let response = client
        .send(
            request,
            crate::raycast::client::Transport::Got,
            SendContext::Inference {
                hits: &[],
                call: &call,
                email: "a@example.com",
                reserved: Some(reserved),
            },
        )
        .await
        .unwrap();
    assert_eq!(state.statistics.list(&Default::default()).unwrap().total, 2);
    drop(response);
    client.http = reqwest::Client::builder().no_proxy().build().unwrap();
    client.account_route = AccountRoute::Direct;
    let request = client
        .http
        .get(format!("http://{address}/pending"))
        .build()
        .unwrap();
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(30),
            client.send(
                request,
                crate::raycast::client::Transport::Got,
                SendContext::Inference {
                    hits: &[],
                    call: &call,
                    email: "b@example.com",
                    reserved: None
                }
            )
        )
        .await
        .is_err()
    );
    let page = state.statistics.list(&Default::default()).unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(
        page.items
            .iter()
            .filter(|row| row.status == "failed")
            .count(),
        1
    );
    assert_eq!(
        page.items
            .iter()
            .filter(|row| row.status == "cancelled")
            .count(),
        2
    );
    assert!(page.items.iter().all(|row| row.usage_json.is_none()));
    for row in page.items {
        assert_eq!(row.upstream_locale.as_deref(), Some(region.locale.as_str()));
        assert_eq!(
            row.upstream_timezone.as_deref(),
            Some(region.timezone.as_str())
        );
    }
    server.abort();
}
#[tokio::test]
async fn configured_timeout_limits_response_header_wait() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/",
                get(|| async {
                    std::future::pending::<()>().await;
                    "unreachable"
                }),
            ),
        )
        .await
        .unwrap();
    });
    let state = crate::server::state::compact_test_state();
    let mut client = state.dispatcher.client.clone();
    std::sync::Arc::make_mut(&mut client.settings).upstream_timeout_secs = 1;
    client.account_route = AccountRoute::Direct;
    client.http = reqwest::Client::builder().no_proxy().build().unwrap();
    let request = client
        .http
        .get(format!("http://{address}/"))
        .build()
        .unwrap();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.send(
            request,
            crate::raycast::client::Transport::Got,
            SendContext::Untracked,
        ),
    )
    .await
    .unwrap();
    assert!(matches!(
        result,
        Err(crate::error::GatewayError::Upstream { status: 504, .. })
    ));
    server.abort();
}

#[tokio::test]
async fn account_proxy_fallback_handles_network_failure_without_replaying_http_errors() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route(
                "/",
                get(|| async { axum::http::StatusCode::TOO_MANY_REQUESTS }),
            ),
        )
        .await
        .unwrap();
    });
    let state = crate::server::state::compact_test_state();
    let mut client = state.dispatcher.client.clone();
    let direct_ok = || reqwest::Client::builder().no_proxy().build().unwrap();
    let dead = || {
        reqwest::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap())
            .build()
            .unwrap()
    };
    let proxy = |http: reqwest::Client, fallback_direct| {
        AccountRoute::Proxy(AccountProxy {
            id: "selected-proxy".into(),
            revision: "v1".into(),
            fallback_direct,
            chat_http: http.clone(),
            http,
        })
    };
    let get = |client: &crate::raycast::client::RaycastClient| {
        client
            .http
            .get(format!("http://{address}/"))
            .build()
            .unwrap()
    };
    // 账号勾选回退：其指定代理连接失败后直连；HTTP 429 不重放。
    client.account_route = proxy(dead(), true);
    client.http = direct_ok();
    assert_eq!(
        client
            .send(
                get(&client),
                crate::raycast::client::Transport::Got,
                SendContext::Untracked
            )
            .await
            .unwrap()
            .status(),
        429
    );
    // 账号未勾选回退：指定代理失败即报错，即使直连可达。
    client.account_route = proxy(dead(), false);
    assert!(
        client
            .send(
                get(&client),
                crate::raycast::client::Transport::Got,
                SendContext::Untracked
            )
            .await
            .is_err()
    );
    // 指定代理返回 HTTP 429：原样返回，不尝试直连。
    client.http = dead();
    client.account_route = proxy(direct_ok(), true);
    assert_eq!(
        client
            .send(
                get(&client),
                crate::raycast::client::Transport::Got,
                SendContext::Untracked
            )
            .await
            .unwrap()
            .status(),
        429
    );
    // 账号选择直连：直连失败即报错，不使用任何代理。
    client.account_route = AccountRoute::Direct;
    client.http = dead();
    let request = client
        .http
        .get(format!("http://{address}/"))
        .build()
        .unwrap();
    assert!(
        client
            .send(
                request,
                crate::raycast::client::Transport::Got,
                SendContext::Untracked
            )
            .await
            .is_err()
    );
    server.abort();
}

#[tokio::test]
async fn chat_transport_selects_the_chat_pool_not_the_got_pool() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/", get(|| async { "ok" })))
            .await
            .unwrap();
    });
    let state = crate::server::state::compact_test_state();
    let mut client = state.dispatcher.client.clone();
    // got 池指向死客户端:ChatFetch 若误用 got 池,请求必失败;
    // 正确选中 chat 池(loopback)则成功。
    let dead = || {
        reqwest::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap())
            .build()
            .unwrap()
    };
    let ok = || reqwest::Client::builder().no_proxy().build().unwrap();
    client.http = dead();
    client.account_route = AccountRoute::Direct;
    client.chat_http = ok();
    let request = client
        .chat_http
        .get(format!("http://{address}/"))
        .build()
        .unwrap();
    let response = client
        .send(
            request,
            crate::raycast::client::Transport::ChatFetch,
            SendContext::Untracked,
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    // 反向:Got 走死掉的 got 池,必须失败(证明两池确实分离)。
    let request = client
        .http
        .get(format!("http://{address}/"))
        .build()
        .unwrap();
    assert!(
        client
            .send(
                request,
                crate::raycast::client::Transport::Got,
                SendContext::Untracked
            )
            .await
            .is_err()
    );
    server.abort();
}
