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

fn runtime(pairs: &[(&str, &str)]) -> Result<RuntimeConfig, String> {
    RuntimeConfig::from_env_with(&env(&vars(pairs)))
}

/// The console credentials of a configuration that passes validation.
const PASSWORD: (&str, &str) = ("DASHBOARD_PASSWORD", "password");
const SECRET: (&str, &str) = (
    "DASHBOARD_SESSION_SECRET",
    "ssssssssssssssssssssssssssssssss",
);

fn configured(api_key: &str, secret: &str, timeout: u64) -> RuntimeConfig {
    RuntimeConfig {
        api_key: api_key.to_owned(),
        raycast_signature_secret: secret.to_owned(),
        upstream_timeout_secs: timeout,
        ..RuntimeConfig::default()
    }
}

#[test]
fn dashboard_sessions_require_a_secret_with_at_least_32_bytes() {
    for secret in [None, Some(""), Some("x"), Some(&"s".repeat(32))] {
        let pairs = match secret {
            None => vec![PASSWORD],
            Some(secret) => vec![PASSWORD, (SECRET.0, secret)],
        };
        let valid = secret.is_some_and(|secret: &str| secret.len() >= 32);
        assert_eq!(runtime(&pairs).is_ok(), valid, "secret = {secret:?}");
    }
}

#[test]
fn dashboard_password_preserves_exact_value_and_disables_login_when_empty() {
    for (password, expected) in [
        (None, None),
        (Some(""), None),
        (Some(" 控制台 password "), Some(" 控制台 password ")),
    ] {
        let pairs = match password {
            None => vec![SECRET],
            Some(password) => vec![(PASSWORD.0, password), SECRET],
        };
        let config = runtime(&pairs).unwrap();
        assert_eq!(config.dashboard_password.as_deref(), expected);
    }
}

#[test]
fn the_console_managed_values_start_empty_or_at_their_default() {
    // 全局 API Key、签名密钥和上游超时不来自环境变量:前两项在控制台设置之前为空。
    let config = runtime(&[]).unwrap();
    assert_eq!(config.api_key, "");
    assert_eq!(config.raycast_signature_secret, "");
    assert_eq!(config.upstream_timeout_secs, DEFAULT_UPSTREAM_TIMEOUT_SECS);
    assert_eq!(
        config.upstream_timeout(),
        std::time::Duration::from_secs(20)
    );
    // 默认没有任何规则替换:规则只在控制台里添加。
    assert!(config.body_rules.is_empty());
    assert!(!config.has_signature_secret());
    // 没有设置控制台密码时,登录关闭,不需要会话密钥。
    assert_eq!(config.dashboard_password, None);
    assert_eq!(config.dashboard_session_secret, None);
}

#[test]
fn the_console_managed_values_are_not_read_from_the_environment() {
    let config = runtime(&[
        ("API_KEY", "ignored"),
        ("RAYCAST_SIGNATURE_SECRET", "ignored"),
        ("UPSTREAM_TIMEOUT_SECS", "45"),
    ])
    .unwrap();
    assert_eq!(config.api_key, "");
    assert_eq!(config.raycast_signature_secret, "");
    assert_eq!(config.upstream_timeout_secs, DEFAULT_UPSTREAM_TIMEOUT_SECS);
}

#[test]
fn an_unset_console_password_needs_no_session_secret() {
    // 没有密码时控制台登录是关闭的,会话密钥可有可无。
    assert!(runtime(&[]).is_ok());
    assert!(runtime(&[("DASHBOARD_SESSION_SECRET", "short")]).is_ok());
    // 设置了密码就必须有足够长的会话密钥。
    let error = runtime(&[PASSWORD, ("DASHBOARD_SESSION_SECRET", "short")]).unwrap_err();
    assert!(error.contains("DASHBOARD_SESSION_SECRET"), "{error}");
    let error = runtime(&[PASSWORD]).unwrap_err();
    assert!(error.contains("DASHBOARD_SESSION_SECRET"), "{error}");
}

#[test]
fn empty_console_credentials_fall_back_to_their_defaults() {
    // Compose 的 `${VAR:-}` 会产生空字符串,等同于未设置。
    let config = runtime(&[("DASHBOARD_PASSWORD", ""), ("DASHBOARD_SESSION_SECRET", "")]).unwrap();
    assert_eq!(config.dashboard_password, None);
    assert_eq!(config.dashboard_session_secret, None);
}

#[test]
fn an_unset_signing_secret_is_reported_the_same_way_everywhere() {
    let error = RuntimeConfig::default()
        .require_signature_secret()
        .unwrap_err();
    assert!(matches!(error, GatewayError::NotConfigured(_)));
    assert!(error.to_string().contains("签名密钥"), "{error}");
    // Once the secret is set the same check passes.
    assert!(
        configured("key", "secret", 20)
            .require_signature_secret()
            .is_ok()
    );
}

#[test]
fn runtime_config_handle_keeps_the_startup_value_as_the_default() {
    let handle = RuntimeConfigHandle::new(configured("config-key", "config-secret", 20));
    let snapshot = handle.get();
    handle.replace(configured("new-key", "new-secret", 45));
    assert_eq!(handle.get().api_key, "new-key");
    assert_eq!(handle.get().upstream_timeout_secs, 45);
    // 已经取走的快照不跟着变。
    assert_eq!(snapshot.upstream_timeout_secs, 20);
    assert_eq!(snapshot.raycast_signature_secret, "config-secret");
}

#[test]
fn runtime_config_handle_update_changes_only_the_given_fields() {
    let handle = RuntimeConfigHandle::new(configured("config-key", "config-secret", 20));
    handle.update(|config| config.upstream_timeout_secs = 1);
    assert_eq!(handle.get().upstream_timeout_secs, 1);
    assert_eq!(handle.get().api_key, "config-key");
}
