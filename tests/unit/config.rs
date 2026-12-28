use super::*;

#[test]
fn minimal_config_uses_documented_listener_and_storage_defaults() {
    let settings = Settings::from_config_file(ConfigFile {
        api_key: Some("test-key".into()),
        raycast_signature_secret: Some("secret".into()),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(settings.bind_addr, "127.0.0.1:8787".parse().unwrap());
    assert_eq!(settings.accounts_db, "store/store.db");
}

#[test]
fn dashboard_sessions_require_a_secret_with_at_least_32_bytes() {
    for secret in [
        None,
        Some("".into()),
        Some("x".repeat(31)),
        Some("x".repeat(32)),
    ] {
        let valid = secret.as_ref().is_some_and(|s: &String| s.len() >= 32);
        let result = Settings::from_config_file(ConfigFile {
            raycast_signature_secret: Some("secret".into()),
            api_key: Some("test-key".into()),
            dashboard_password: Some("password".into()),
            dashboard_session_secret: secret,
            ..Default::default()
        });
        assert_eq!(result.is_ok(), valid);
    }
}

#[test]
fn dashboard_password_preserves_exact_value_and_disables_login_when_empty() {
    for (password, expected) in [
        (None, None),
        (Some(""), None),
        (Some(" 控制台 password "), Some(" 控制台 password ")),
    ] {
        let settings = Settings::from_config_file(ConfigFile {
            raycast_signature_secret: Some("secret".into()),
            api_key: Some("test-key".into()),
            dashboard_password: password.map(str::to_owned),
            dashboard_session_secret: Some("s".repeat(32)),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(settings.dashboard_password.as_deref(), expected);
    }
}

#[test]
fn upstream_timeout_defaults_and_accepts_positive_seconds_only() {
    for (json, expected) in [
        (
            r#"{"raycast_signature_secret":"s","api_key":"test-key"}"#,
            20,
        ),
        (
            r#"{"raycast_signature_secret":"s","api_key":"test-key","upstream_timeout_secs":45}"#,
            45,
        ),
    ] {
        let config = serde_json::from_str(json).unwrap();
        assert_eq!(
            Settings::from_config_file(config)
                .unwrap()
                .upstream_timeout()
                .as_secs(),
            expected
        );
    }
    for value in ["0", "-1", "1.5", "\"20\""] {
        assert!(
            serde_json::from_str::<ConfigFile>(&format!("{{\"upstream_timeout_secs\":{value}}}"))
                .is_err()
        );
    }
}

#[test]
fn leftover_model_overrides_key_is_ignored() {
    // 模型映射已改为控制台维护;旧 config.json 里没删的键不应让启动失败。
    let config = serde_json::from_str(
            r#"{"raycast_signature_secret":"s","api_key":"test-key","model_overrides":{"a":"b"},"modelOverrides":{"a":"b"}}"#,
        )
        .unwrap();
    assert!(Settings::from_config_file(config).is_ok());
}

#[test]
fn malformed_configuration_is_rejected() {
    let path = std::env::temp_dir().join(format!(
        "r2a-invalid-config-{}.json",
        crate::util::new_ulid()
    ));
    std::fs::write(&path, "{").unwrap();
    let error = Settings::from_path(&path).unwrap_err();
    std::fs::remove_file(path).unwrap();
    assert!(error.contains("invalid config.json"));
}

#[test]
fn missing_config_file_is_an_error() {
    let path = std::env::temp_dir().join(format!(
        "r2a-missing-config-{}.json",
        crate::util::new_ulid()
    ));
    let error = Settings::from_path(&path).unwrap_err();
    assert!(error.contains("config.json not found"));
}

#[test]
fn global_api_key_is_required_and_header_safe() {
    for api_key in [
        None,
        Some(""),
        Some(" "),
        Some("key with space"),
        Some("wrong\nkey"),
        Some("valid-key"),
    ] {
        let result = Settings::from_config_file(ConfigFile {
            api_key: api_key.map(str::to_owned),
            raycast_signature_secret: Some("secret".into()),
            ..Default::default()
        });
        if api_key == Some("valid-key") {
            assert_eq!(result.unwrap().api_key, "valid-key");
        } else {
            assert!(result.unwrap_err().contains("api_key"));
        }
    }
}

#[test]
fn signature_secret_is_required() {
    for (json, missing) in [
        (r#"{"api_key":"test-key"}"#, "raycast_signature_secret"),
        (
            r#"{"raycast_signature_secret":""}"#,
            "raycast_signature_secret",
        ),
    ] {
        let error = Settings::from_config_file(serde_json::from_str(json).unwrap()).unwrap_err();
        assert!(error.contains(missing), "{json} -> {error}");
    }
}

#[test]
fn legacy_proxy_configuration_is_ignored() {
    let config = serde_json::from_str(r#"{"raycast_signature_secret":"s","api_key":"test-key","proxies_mode":"proxy","proxies":["http://127.0.0.1:7897"]}"#).unwrap();
    assert!(Settings::from_config_file(config).is_ok());
}
