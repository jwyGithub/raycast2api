use super::*;
use crate::account::{store::AccountStore, wire::AccountRecord};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn input(port: u16) -> ProxyInput {
    ProxyInput {
        kind: "http".into(),
        host: "127.0.0.1".into(),
        port,
        user_name: "user".into(),
        password: "pass".into(),
    }
}
fn record(email: &str) -> AccountRecord {
    serde_json::from_value(serde_json::json!({"user":{"email":email},"device_id":"1".repeat(64),"access_token":"fixture"})).unwrap()
}

#[test]
fn imports_disable_rotation_and_settings_survive_reopen() {
    let path = std::env::temp_dir().join(format!("r2a-proxies-{}.db", new_ulid()));
    {
        let db = Db::open(path.to_str().unwrap()).unwrap();
        let accounts = AccountStore::new(db.clone());
        let proxies = ProxyStore::new(db).unwrap();
        accounts.upsert(&record("a@test")).unwrap();
        let account = accounts.get("a@test").unwrap().unwrap();
        assert_eq!(account.use_status, "disable");
        assert_eq!(account.proxy, "direct");
        assert_eq!(accounts.count_available(), 0);
        assert!(accounts.next_available().is_err());
        let proxy = proxies.save(None, input(8080)).unwrap();
        assert_eq!(proxy.latency_ms, None);
        assert!(proxies.set_account_proxy("a@test", "missing").is_err());
        proxies.set_account_proxy("a@test", &proxy.id).unwrap();
        accounts.set_use_status("a@test", "enable").unwrap();
        assert_eq!(accounts.next_available().unwrap().proxy, proxy.id);
        assert!(proxies.delete(&proxy.id).is_err());
        accounts
            .mark_unavailable("a@test", "token invalid")
            .unwrap();
        accounts.set_use_status("a@test", "disable").unwrap();
        accounts.reinstate("a@test").unwrap();
        assert_eq!(accounts.count_available(), 0);
        accounts.upsert(&record("a@test")).unwrap();
        assert_eq!(
            accounts.get("a@test").unwrap().unwrap().use_status,
            "disable"
        );
    }
    {
        let db = Db::open(path.to_str().unwrap()).unwrap();
        let accounts = AccountStore::new(db.clone());
        let proxies = ProxyStore::new(db).unwrap();
        let proxy = proxies.list().unwrap().pop().unwrap().proxy;
        assert_eq!(accounts.get("a@test").unwrap().unwrap().proxy, proxy.id);
        proxies.set_account_proxy("a@test", "direct").unwrap();
        proxies.delete(&proxy.id).unwrap();
        assert!(proxies.list().unwrap().is_empty());
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn old_accounts_migrate_as_enabled_and_new_imports_are_disabled() {
    let db = Db::open(":memory:").unwrap();
    let accounts = AccountStore::new(db.clone());
    accounts.upsert(&record("old@test")).unwrap();
    // Recreate the pre-migration shape, retaining an existing row.
    db.lock()
        .batch_execute(
            "ALTER TABLE accounts DROP COLUMN use_status; ALTER TABLE accounts DROP COLUMN proxy;",
        )
        .unwrap();
    let accounts = AccountStore::new(db);
    assert_eq!(
        accounts.get("old@test").unwrap().unwrap().use_status,
        "enable"
    );
    accounts.upsert(&record("new@test")).unwrap();
    assert_eq!(
        accounts.get("new@test").unwrap().unwrap().use_status,
        "disable"
    );
}

#[tokio::test]
async fn test_uses_selected_proxy_persists_latency_and_rejects_stale_results() {
    let target = ProbeTarget {
        url: "http://chat.invalid/chat",
        exit_url: "http://ip.invalid/json",
        user_agent: "local-probe-test",
    };
    let path = std::env::temp_dir().join(format!("r2a-latency-{}.db", new_ulid()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let db = Db::open(path.to_str().unwrap()).unwrap();
    let store = std::sync::Arc::new(ProxyStore::new(db).unwrap());
    let proxy = store.save(None, input(port)).unwrap();
    let (entered_send, entered_receive) = tokio::sync::oneshot::channel();
    let (release_send, release_receive) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut entered_send = Some(entered_send);
        let mut release_receive = Some(release_receive);
        for (index, status) in [401, 401, 407].into_iter().enumerate() {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut bytes = [0; 4096];
            let n = socket.read(&mut bytes).await.unwrap();
            let request = String::from_utf8_lossy(&bytes[..n]);
            assert!(
                request.starts_with("POST http://chat.invalid/chat"),
                "{request}"
            );
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("proxy-authorization: basic dxnlcjpwyxnz")
            );
            assert!(
                request
                    .to_ascii_lowercase()
                    .contains("user-agent: local-probe-test")
            );
            if index == 1 {
                entered_send.take().unwrap().send(()).unwrap();
                release_receive.take().unwrap().await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 {status} Test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            if status == 401 {
                // 出口接口也使用本地代理夹具，避免既有测试访问公共服务。
                let (mut socket, _) = listener.accept().await.unwrap();
                let n = socket.read(&mut bytes).await.unwrap();
                let request = String::from_utf8_lossy(&bytes[..n]);
                assert!(
                    request.starts_with("GET http://ip.invalid/json?"),
                    "{request}"
                );
                let body = r#"{"status":"success","query":"203.0.113.1","country":"Singapore","regionName":"Singapore","city":"Singapore"}"#;
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
        }
    });
    let latency = store
        .test_url(&proxy.id, Duration::from_secs(1), target)
        .await
        .unwrap()
        .probe
        .latency_ms;
    assert!(latency >= 20);
    assert_eq!(store.get(&proxy.id).unwrap().latency_ms, Some(latency));
    let reopened = ProxyStore::new(Db::open(path.to_str().unwrap()).unwrap()).unwrap();
    assert_eq!(reopened.get(&proxy.id).unwrap().latency_ms, Some(latency));
    let task_store = store.clone();
    let id = proxy.id.clone();
    let testing = tokio::spawn(async move {
        task_store
            .test_url(&id, Duration::from_secs(1), target)
            .await
    });
    entered_receive.await.unwrap();
    store.save(Some(&proxy.id), input(port)).unwrap();
    release_send.send(()).unwrap();
    assert!(testing.await.unwrap().is_err());
    assert_eq!(store.get(&proxy.id).unwrap().latency_ms, None);
    assert!(
        store
            .test_url(&proxy.id, Duration::from_secs(1), target,)
            .await
            .is_err()
    );
    assert_eq!(store.get(&proxy.id).unwrap().latency_ms, None);
    server.await.unwrap();
    drop(store);
    drop(reopened);
    std::fs::remove_file(path).unwrap();
}

#[tokio::test]
async fn changing_proxy_address_invalidates_cached_region() {
    async fn local_proxy(region: &'static str) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let router = axum::Router::new()
            .fallback(move || async move { axum::Json(serde_json::json!({"countryCode":region})) });
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (port, server)
    }
    let state = crate::server::state::compact_test_state();
    let (p1, s1) = local_proxy("JP").await;
    let (p2, s2) = local_proxy("US").await;
    let row = state.proxies.save(None, input(p1)).unwrap();
    state
        .accounts
        .upsert(&record("region@example.com"))
        .unwrap();
    state
        .proxies
        .set_account_proxy("region@example.com", &row.id)
        .unwrap();
    let account = state.accounts.get("region@example.com").unwrap().unwrap();
    let client = state.dispatcher.client.for_account(&account).unwrap();
    let first = client.resolve_region(&state.regions).await.unwrap();
    assert_eq!(first, crate::geo::country_identity("JP"));

    let new = state.proxies.save(Some(&row.id), input(p2)).unwrap();
    assert_eq!(new.id, row.id);
    assert_ne!(new.revision, row.revision);
    let client = state.dispatcher.client.for_account(&account).unwrap();
    let second = client.resolve_region(&state.regions).await.unwrap();
    s1.abort();
    s2.abort();
    assert_eq!(second, crate::geo::country_identity("US"));
}
