use super::*;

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
    assert!(region.locale.contains('-'));
    assert!(region.timezone.contains('/'));
}
