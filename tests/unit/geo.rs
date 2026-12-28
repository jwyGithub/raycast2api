use std::time::Duration;

use super::*;

// 本地 HTTP 代理在收到请求后挂起，测试按到达数放行，无需访问公网或猜测时延。
async fn gated_proxy() -> (
    Arc<EgressResolver>,
    Arc<Semaphore>,
    Arc<Semaphore>,
    tokio::task::JoinHandle<()>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let arrivals = Arc::new(Semaphore::new(0));
    let gate = Arc::new(Semaphore::new(0));
    let app = axum::Router::new().fallback({
        let arrivals = arrivals.clone();
        let gate = gate.clone();
        move || async move {
            arrivals.add_permits(1);
            gate.acquire().await.unwrap().forget();
            r#"{"countryCode":"JP","timezone":"Asia/Tokyo"}"#
        }
    });
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://{address}")).unwrap())
        .build()
        .unwrap();
    (
        Arc::new(EgressResolver::new(client, country_identity("CN"))),
        arrivals,
        gate,
        server,
    )
}

#[tokio::test]
async fn cold_channels_share_one_probe_each_and_respect_global_limit() {
    let (resolver, arrivals, gate, server) = gated_proxy().await;
    let mut tasks = Vec::new();
    for channel in 0..=MAX_PROBES {
        for _ in 0..3 {
            let resolver = resolver.clone();
            tasks.push(tokio::spawn(async move {
                resolver.resolve_for(&channel.to_string(), None).await
            }));
        }
    }
    tokio::time::timeout(PROBE_TIMEOUT, arrivals.acquire_many(MAX_PROBES as u32))
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert_eq!(resolver.probe_slots.available_permits(), 0);
    gate.add_permits(MAX_PROBES + 1);
    for task in tasks {
        assert_eq!(task.await.unwrap(), country_identity("JP"));
    }
    assert_eq!(
        resolver.resolve_for("0", None).await,
        country_identity("JP")
    );
    assert_eq!(arrivals.available_permits(), 1);
    assert_eq!(resolver.probe_slots.available_permits(), MAX_PROBES);
    server.abort();
}

#[tokio::test]
async fn slot_timeout_falls_back_and_negative_cache_expires_per_channel() {
    let (resolver, arrivals, gate, server) = gated_proxy().await;
    let permits = resolver
        .probe_slots
        .acquire_many(MAX_PROBES as u32)
        .await
        .unwrap();
    let machine = resolver.machine_identity();
    let fallback = tokio::time::timeout(
        PROBE_TIMEOUT + Duration::from_secs(1),
        resolver.resolve_for("busy", None),
    )
    .await
    .unwrap();
    assert_eq!(fallback, machine);
    drop(permits);
    gate.add_permits(2);
    assert_eq!(resolver.resolve_for("busy", None).await, machine);
    assert_eq!(arrivals.available_permits(), 0);
    assert_eq!(
        resolver.resolve_for("other", None).await,
        country_identity("JP")
    );
    let slot = resolver.cache.lock().unwrap()["busy"].clone();
    slot.lock().await.as_mut().unwrap().expires = Instant::now();
    assert_eq!(
        resolver.resolve_for("busy", None).await,
        country_identity("JP")
    );
    assert_eq!(arrivals.available_permits(), 2);
    server.abort();
}

#[tokio::test]
async fn cancelled_probe_releases_channel_and_global_permit() {
    let (resolver, arrivals, gate, server) = gated_proxy().await;
    let first = tokio::spawn({
        let resolver = resolver.clone();
        async move { resolver.resolve_for("direct", None).await }
    });
    tokio::time::timeout(PROBE_TIMEOUT, arrivals.acquire())
        .await
        .unwrap()
        .unwrap()
        .forget();
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    assert_eq!(resolver.probe_slots.available_permits(), MAX_PROBES);
    gate.add_permits(2);
    assert_eq!(
        resolver.resolve_for("direct", None).await,
        country_identity("JP")
    );
    assert_eq!(arrivals.available_permits(), 1);
    server.abort();
}

#[test]
fn country_identity_covers_common_proxies() {
    assert_eq!(country_identity("US").locale, "en-US");
    assert_eq!(country_identity("US").timezone, "America/New_York");
    assert_eq!(country_identity("JP").locale, "ja-JP");
    assert_eq!(country_identity("CN").timezone, "Asia/Shanghai");
    // 未收录国家回落 en-US/UTC。
    assert_eq!(country_identity("ZZ").locale, "en-US");
    assert_eq!(country_identity("ZZ").timezone, "UTC");
}

#[tokio::test]
async fn unreachable_probe_falls_back_without_blocking() {
    // 探测必败 → 负缓存 → 兜底;两次调用第二次免查。
    let resolver = EgressResolver::new(
        reqwest::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap())
            .timeout(Duration::from_millis(500))
            .build()
            .unwrap(),
        Region {
            locale: "zh-CN".into(),
            timezone: "Asia/Shanghai".into(),
        },
    );
    let first = resolver.resolve_for("proxy0", None).await;
    assert_eq!(first.locale, "zh-CN");
    let second = resolver.resolve_for("proxy0", None).await;
    assert_eq!(second.timezone, "Asia/Shanghai");
}

#[test]
fn machine_region_is_well_formed() {
    let region = machine_region();
    assert!(!region.locale.trim().is_empty());
    assert!(!region.locale.contains(['_', '.', '@']));
    assert!(!region.timezone.trim().is_empty());
}

#[test]
fn system_region_normalizes_locale_and_preserves_utc() {
    let region = region_from_system(Some("en_US.UTF-8".into()), Some("America/New_York".into()));
    assert_eq!(region, test_region_en());

    let region = region_from_system(Some("en".into()), Some("UTC".into()));
    assert_eq!(region.locale, "en");
    assert_eq!(region.timezone, "UTC");
}

#[test]
fn system_region_falls_back_per_field() {
    for raw in ["C", "C.UTF-8", "POSIX", " "] {
        let region = region_from_system(Some(raw.into()), Some("UTC".into()));
        assert_eq!(region.locale, "zh-CN", "locale input: {raw:?}");
        assert_eq!(region.timezone, "UTC");
    }
    let region = region_from_system(Some("de_DE@euro".into()), Some(" ".into()));
    assert_eq!(region.locale, "de-DE");
    assert_eq!(region.timezone, "Asia/Shanghai");
    assert_eq!(region_from_system(None, None), test_region());
}
