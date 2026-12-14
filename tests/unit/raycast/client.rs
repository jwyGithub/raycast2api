use super::*;
use axum::{Router, routing::get};
use std::sync::atomic::{AtomicUsize, Ordering};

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
            client.http.get(&url).build().unwrap(),
            Transport::Got,
            SendContext::Untracked,
        )
        .await
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "direct");
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = proxy.local_addr().unwrap().port();
    let input = crate::proxies::store::ProxyInput {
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
                client.http.get(&url).build().unwrap(),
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
            crate::proxies::store::ProxyInput { port: 1, ..input },
        )
        .unwrap();
    let client = root.for_account(&account).unwrap();
    assert!(
        client
            .send(
                client.http.get(&url).build().unwrap(),
                Transport::Got,
                SendContext::Untracked
            )
            .await
            .is_err()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    direct_server.abort();
}
