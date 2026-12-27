use super::*;

fn env<'a>(pairs: &'a [(&'a str, String)]) -> impl Fn(&str) -> Result<Option<String>, String> + 'a {
    move |name| {
        let value = pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone());
        Ok(non_empty(value))
    }
}

fn vars<'a>(pairs: &[(&'a str, &str)]) -> Vec<(&'a str, String)> {
    pairs
        .iter()
        .map(|(name, value)| (*name, (*value).to_owned()))
        .collect()
}

fn startup(pairs: &[(&str, &str)]) -> Result<StartupConfig, String> {
    StartupConfig::from_env_with(&env(&vars(pairs)))
}

#[test]
fn startup_without_variables_uses_the_defaults() {
    let config = startup(&[]).unwrap();
    assert_eq!(config.bind_addr, "0.0.0.0:8787".parse().unwrap());
    assert_eq!(config.accounts_db, "store/store.db");
}

#[test]
fn listening_on_the_ipv4_wildcard_also_listens_on_ipv6() {
    let config = startup(&[]).unwrap();
    assert_eq!(config.bind_addr_dual, Some("[::]:8787".parse().unwrap()));
}

#[test]
fn every_startup_variable_can_be_set() {
    let config = startup(&[
        ("HOST", "127.0.0.1"),
        ("PORT", "9000"),
        ("ACCOUNTS_DB", "data/db.sqlite"),
    ])
    .unwrap();
    assert_eq!(config.bind_addr, "127.0.0.1:9000".parse().unwrap());
    // A specific address is single-stack: there is no second listener.
    assert_eq!(config.bind_addr_dual, None);
    assert_eq!(config.accounts_db, "data/db.sqlite");
}

#[test]
fn an_ipv6_listen_address_needs_no_second_listener() {
    let config = startup(&[("HOST", "::1")]).unwrap();
    assert_eq!(config.bind_addr, "[::1]:8787".parse().unwrap());
    assert_eq!(config.bind_addr_dual, None);
}

#[test]
fn missing_or_invalid_listen_settings_are_rejected_and_named() {
    // 0 不在允许的范围内:系统会随机分配端口,而日志只打印配置里的地址。
    for (name, value) in [
        ("PORT", "0"),
        ("PORT", "70000"),
        ("PORT", "http"),
        ("HOST", "localhost"),
    ] {
        let error = startup(&[(name, value)]).unwrap_err();
        assert!(error.contains(name), "{name}={value:?}: {error}");
    }
}

#[test]
fn empty_variables_fall_back_to_their_defaults() {
    // Compose 的 `${VAR:-}` 会产生空字符串,等同于未设置。
    let config = startup(&[("PORT", ""), ("ACCOUNTS_DB", "")]).unwrap();
    assert_eq!(config.bind_addr.port(), 8787);
    assert_eq!(config.accounts_db, "store/store.db");
}
