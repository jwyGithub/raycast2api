use super::*;
use axum::{Router, routing::get};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::core::{CanonicalRequest, Protocol};
use crate::statistics::CallType;
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;

#[tokio::test]
async fn both_transports_use_account_proxy_and_failure_never_reaches_direct() {
    let state = crate::server::state::compact_test_state();
    let record = serde_json::from_value(serde_json::json!({"user":{"email":"proxy@test"},"device_id":"1".repeat(64),"access_token":"fixture"})).unwrap();
    state.accounts.upsert(&record).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hit_count = hits.clone();
    let direct = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/test", direct.local_addr().unwrap());
    let direct_server = tokio::spawn(async move {
        axum::serve(
            direct,
            Router::new().route(
                "/test",
                get(move || {
                    let hits = hit_count.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        "direct"
                    }
                }),
            ),
        )
        .await
        .unwrap();
    });
    let account = state.accounts.get("proxy@test").unwrap().unwrap();
    let root = state.dispatcher.client.clone();
    let client = root.for_account(&account).unwrap();
    let response = client
        .send(
            client.http.client().get(&url).build().unwrap(),
            Transport::Got,
            SendContext::Untracked,
        )
        .await
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "direct");
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = proxy.local_addr().unwrap().port();
    let input = crate::raycast::proxies::ProxyInput {
        kind: "http".into(),
        host: "127.0.0.1".into(),
        port,
        user_name: String::new(),
        password: String::new(),
    };
    let row = state.proxies.save(None, input.clone()).unwrap();
    state
        .proxies
        .set_account_proxy("proxy@test", &row.id)
        .unwrap();
    let proxy_server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for _ in 0..2 {
            let (mut socket, _) = proxy.accept().await.unwrap();
            let mut bytes = [0; 4096];
            let n = socket.read(&mut bytes).await.unwrap();
            assert!(String::from_utf8_lossy(&bytes[..n]).starts_with("GET http://127.0.0.1:"));
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nproxy",
                )
                .await
                .unwrap();
        }
    });
    let account = state.accounts.get("proxy@test").unwrap().unwrap();
    let client = root.for_account(&account).unwrap();
    for transport in [Transport::Got, Transport::ChatFetch] {
        let response = client
            .send(
                client.http.client().get(&url).build().unwrap(),
                transport,
                SendContext::Untracked,
            )
            .await
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "proxy");
    }
    proxy_server.await.unwrap();
    state
        .proxies
        .save(
            Some(&row.id),
            crate::raycast::proxies::ProxyInput { port: 1, ..input },
        )
        .unwrap();
    let client = root.for_account(&account).unwrap();
    assert!(
        client
            .send(
                client.http.client().get(&url).build().unwrap(),
                Transport::Got,
                SendContext::Untracked
            )
            .await
            .is_err()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    direct_server.abort();
}

/// Drift guard: the two UA constants must claim the same client version and
/// the same OS build. The real client cannot desync (both UA variants derive
/// from the same `appVersion`/`platformVersion` at runtime); the gateway can,
/// if only one constant is bumped — and per doc/model-degradation.md the
/// failure is silent (HTTP 200, models quietly degraded). See
/// `API_USER_AGENT` / `STREAM_USER_AGENT` in src/raycast/endpoints.rs.
#[test]
fn user_agent_constants_share_version_and_build() {
    let version = |ua: &str| -> String {
        ua.strip_prefix("Raycast/")
            .and_then(|rest| rest.split(' ').next())
            .unwrap_or_else(|| panic!("no version in UA: {ua}"))
            .to_owned()
    };
    let build = |ua: &str| -> String {
        ua.rsplit(' ')
            .next()
            .unwrap_or_else(|| panic!("no build tail in UA: {ua}"))
            .to_owned()
    };
    assert_eq!(
        version(super::super::endpoints::API_USER_AGENT),
        version(super::super::endpoints::STREAM_USER_AGENT),
        "UA constants claim different client versions — bump both"
    );
    assert_eq!(
        build(super::super::endpoints::API_USER_AGENT),
        build(super::super::endpoints::STREAM_USER_AGENT),
        "UA constants claim different OS builds — bump both"
    );
}

#[test]
fn direct_clients_keep_their_connection_pool_when_the_upstream_timeout_changes() {
    let state = crate::server::state::compact_test_state();
    let root = state.dispatcher.client.clone();
    let clone = root.clone();
    assert!(root.http.same_pool(&clone.http));
    assert!(root.chat_http.same_pool(&clone.chat_http));
    // The two pipelines are separate pools: they negotiate different HTTP
    // versions.
    assert!(!root.http.same_pool(&root.chat_http));

    // 控制台修改上游超时后,直连客户端不重建:变化的是每个请求自带的超时,
    // 已建立的连接可以继续复用。
    state
        .config
        .update(|config| config.upstream_timeout_secs = 45);
    assert_eq!(
        state.config.get().upstream_timeout(),
        std::time::Duration::from_secs(45)
    );
    let _ = clone.chat_http.client();
    let _ = clone.http.client();
    assert!(root.http.same_pool(&clone.http));
    assert!(root.chat_http.same_pool(&clone.chat_http));
}

#[test]
fn replacing_a_direct_client_for_a_test_only_affects_that_handle() {
    let state = crate::server::state::compact_test_state();
    let mut root = state.dispatcher.client.clone();
    let earlier_clone = root.clone();
    assert!(root.http.same_pool(&earlier_clone.http));
    root.http
        .set(reqwest::Client::builder().no_proxy().build().unwrap());
    // `set` swaps the pool behind one handle. Clones taken before keep the
    // pool they were created with, so a test must call `set` on the very
    // handle it sends requests with.
    assert!(!root.http.same_pool(&earlier_clone.http));
    let later_clone = root.clone();
    assert!(root.http.same_pool(&later_clone.http));
}

#[test]
fn body_rules_are_applied_before_the_request_is_signed() {
    let state = crate::server::state::compact_test_state();
    state.config.update(|config| {
        config.body_rules = vec![
            ["You are Claude Code".into(), "You are Raycast Agent".into()],
            ["line\nbreak".into(), "one line".into()],
        ];
    });
    let client = &state.dispatcher.client;
    let body = r#"{"system":"You are Claude Code with a line\nbreak","n":1}"#;
    let request = client
        .build_chat_post("token", "device", body)
        .build()
        .unwrap();
    let sent = String::from_utf8(request.body().unwrap().as_bytes().unwrap().to_vec()).unwrap();
    assert_eq!(
        sent,
        r#"{"system":"You are Raycast Agent with a one line","n":1}"#
    );
    // 签名基于替换后的正文,与请求头里实际发出的一致。
    let headers = request.headers();
    let header = |name: &str| headers.get(name).unwrap().to_str().unwrap().to_owned();
    assert_eq!(
        header("x-raycast-signature-v2"),
        crate::signature::calculate_signature_v2(
            &header("x-raycast-timestamp"),
            "device",
            &sent,
            "secret"
        )
    );
}

/// A `RaycastClient` for a direct account of the test state, with its chat
/// endpoint pointed at `url`.
async fn direct_client_to(state: &crate::server::state::AppState, url: String) -> RaycastClient {
    let record = serde_json::from_value(serde_json::json!({
        "user":{"email":"direct@test"},
        "device_id":"1".repeat(64),
        "proxy":"direct",
        "access_token":"fixture"
    }))
    .unwrap();
    state.accounts.upsert(&record).unwrap();
    let account = state.accounts.get("direct@test").unwrap().unwrap();
    let mut root = state.dispatcher.client.clone();
    root.chat_url = Some(url);
    root.for_account(&account).unwrap()
}

/// Accept one POST, answer it with `head`, then hold the connection open
/// without sending anything more and without closing it.
async fn stalled_upstream(head: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        // The request headers and body arrive before the response is written.
        let mut request = vec![0; 8192];
        let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await;
        let _ = socket.write_all(head.as_bytes()).await;
        // Keep the connection open until the test ends.
        std::future::pending::<()>().await;
    });
    (url, server)
}

#[tokio::test]
async fn a_stalled_image_generation_stream_ends_with_the_upstream_timeout() {
    let state = crate::server::state::compact_test_state();
    state
        .config
        .update(|config| config.upstream_timeout_secs = 1);
    let log = state.log.clone();
    let (url, server) = stalled_upstream(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
         data: {\"text\":\"Preparing your image\"}\n\n",
    )
    .await;
    let client = direct_client_to(&state, url).await;

    let started = std::time::Instant::now();
    // Longer than the upstream timeout: if the request is still running when
    // this elapses, nothing bounds the wait for the rest of the stream. The
    // whole request is inside it, including reading the stream: waiting for
    // the response headers alone ends as soon as the headers arrive.
    let failure = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let updates = client
            .generate_image("token", "{}", &log, "req-1", None)
            .await
            .expect("response headers were sent");
        let mut updates = std::pin::pin!(updates);
        let mut failure = None;
        while let Some(update) = updates.next().await {
            if let Err(error) = update {
                failure = Some(error);
            }
        }
        failure
    })
    .await;
    server.abort();
    let error = failure
        .expect("the generation request must not hang")
        .expect("a stalled stream is a failed generation");
    // The stream must be cut by the timeout while it is still open. A stream
    // that ends on its own is reported as "no image" instead, and would pass
    // a check on the status code alone.
    let GatewayError::Upstream { status, message } = &error else {
        panic!("unexpected error: {error:?}")
    };
    assert_eq!(*status, 502, "unexpected error: {error:?}");
    assert!(
        message.starts_with("读取上游响应失败"),
        "stream was not cut by a read timeout: {message} (after {:?})",
        started.elapsed()
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

#[tokio::test]
async fn a_stalled_chat_error_body_ends_with_the_upstream_timeout() {
    let state = crate::server::state::compact_test_state();
    state
        .config
        .update(|config| config.upstream_timeout_secs = 1);
    let (url, server) = stalled_upstream("HTTP/1.1 429 Too Many Requests\r\n\r\n{\"error\":").await;
    let client = direct_client_to(&state, url).await;

    let error = chat_error_body(&client).await;
    server.abort();
    assert!(
        matches!(error, GatewayError::Upstream { status: 429, .. }),
        "unexpected error: {error:?}"
    );
}

/// 上游用 401 回答,响应头之后不再发送数据。状态码仍然要认:账号调度只凭
/// `TokenInvalid` 判断 token 失效并续期,读不到响应体不能让请求变成普通的
/// 上游错误。
#[tokio::test]
async fn a_stalled_401_error_body_is_still_reported_as_an_invalid_token() {
    let state = crate::server::state::compact_test_state();
    state
        .config
        .update(|config| config.upstream_timeout_secs = 1);
    let (url, server) = stalled_upstream("HTTP/1.1 401 Unauthorized\r\n\r\n{\"error\":").await;
    let client = direct_client_to(&state, url).await;

    let error = chat_error_body(&client).await;
    server.abort();
    assert!(
        matches!(error, GatewayError::TokenInvalid { .. }),
        "a 401 must renew the token, whatever became of its body: {error:?}"
    );
}

/// 发送一次对话请求并返回它的错误;读取响应体卡住时测试在 5 秒内失败。
async fn chat_error_body(client: &RaycastClient) -> GatewayError {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        client
            .chat(
                "direct@test",
                "token",
                "device",
                "{}",
                &CallContext::new(
                    &CanonicalRequest::new(Protocol::ChatCompletions, "m"),
                    "p",
                    "m",
                    CallType::Inference,
                ),
                None,
            )
            .await
            .expect_err("a non-2xx status is an error")
    })
    .await
    .expect("reading the error body must not hang")
}
