use std::collections::BTreeMap;

use super::*;
use crate::config::RuntimeConfig;

fn template() -> RuntimeConfig {
    RuntimeConfig {
        raycast_signature_secret: "config-secret".into(),
        api_key: "config-key".into(),
        dashboard_password: Some("password".into()),
        dashboard_session_secret: Some("s".repeat(32)),
        upstream_timeout_secs: 30,
        body_rules: Vec::new(),
    }
}

fn overrides(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn saved_values_decide_their_own_items_and_the_rest_is_kept_as_is() {
    let config = apply(
        &template(),
        &overrides(&[("api_key", "new-key"), ("upstream_timeout_secs", "45")]),
    )
    .unwrap();
    assert_eq!(config.api_key, "new-key");
    assert_eq!(config.upstream_timeout_secs, 45);
    // 没有保存过的配置项回到内置默认值,不沿用传入配置里的值。
    assert_eq!(config.raycast_signature_secret, "");
    // 其余字段原样保留。
    assert_eq!(config.dashboard_password.as_deref(), Some("password"));

    // 没有保存任何值时,可管理的各项回到内置默认值,其余字段保持不变。
    let defaults = apply(&template(), &BTreeMap::new()).unwrap();
    assert_eq!(defaults.upstream_timeout_secs, 20);
    assert_eq!(defaults.api_key, "");
    assert_eq!(defaults.raycast_signature_secret, "");
    assert_eq!(defaults.dashboard_password.as_deref(), Some("password"));
}

#[test]
fn values_the_gateway_could_not_start_with_are_rejected_and_name_the_item() {
    for (key, value, expected) in [
        ("upstream_timeout_secs", "0", "上游超时"),
        ("upstream_timeout_secs", "-5", "上游超时"),
        ("upstream_timeout_secs", "20.5", "上游超时"),
        ("upstream_timeout_secs", "abc", "上游超时"),
        ("upstream_timeout_secs", "18446744073709551616", "上游超时"),
        ("raycast_signature_secret", "", "签名密钥"),
        ("api_key", "", "API Key"),
        ("api_key", "has space", "可见 ASCII"),
        ("api_key", "键", "可见 ASCII"),
    ] {
        let error = apply(&template(), &overrides(&[(key, value)])).unwrap_err();
        assert!(
            error.to_string().contains(expected),
            "{key}={value:?}: {error}"
        );
    }
}

#[test]
fn unknown_keys_are_ignored_and_a_cleared_item_falls_back_to_its_default() {
    let config = apply(
        &template(),
        &overrides(&[("retired_item", "x"), ("upstream_timeout_secs", "")]),
    )
    .unwrap();
    assert_eq!(config.upstream_timeout_secs, 20);
    assert!(!is_known("retired_item"));
    assert!(is_known("api_key"));
}

#[test]
fn startup_skips_saved_values_that_no_longer_validate_and_keeps_the_rest() {
    // 上游超时的保存值不再合法(例如校验规则变严):这一项回到内置默认值,
    // 其余保存的值照常生效,服务可以启动。
    let config = apply_saved(
        &template(),
        &overrides(&[("upstream_timeout_secs", "0"), ("api_key", "new-key")]),
    );
    assert_eq!(config.upstream_timeout_secs, 20);
    assert_eq!(config.api_key, "new-key");
    // 必填项的保存值不再合法时同样跳过:它保持未设置,由控制台重新填写。
    let config = apply_saved(&template(), &overrides(&[("raycast_signature_secret", "")]));
    assert_eq!(config.raycast_signature_secret, "");
}

#[test]
fn groups_list_the_fixed_items_with_no_template() {
    let current = apply(
        &template(),
        &overrides(&[("upstream_timeout_secs", "45"), ("api_key", "new-key")]),
    )
    .unwrap();
    let groups = serde_json::to_value(groups(&current, &BTreeMap::new())).unwrap();
    assert_eq!(
        groups,
        serde_json::json!([{
            "group_title": "全局设置",
            "group_key": "global_setting",
            "group_items": [
                {
                    "item_title": "上游超时（秒）",
                    "item_key": "upstream_timeout_secs",
                    "item_desc": "连接、响应头、首个 payload、流空闲和 OAuth 共用的上游超时。",
                    "item_type": "INPUT",
                    "item_default": "20",
                    "item_value": "45",
                    "item_required": false,
                    "item_delete": false
                },
                {
                    "item_title": "Raycast 签名密钥",
                    "item_key": "raycast_signature_secret",
                    "item_desc": "计算 X-Raycast-Signature-v2 请求头所用的密钥；保存后立即生效。",
                    "item_type": "INPUT",
                    "item_default": "",
                    "item_value": "",
                    "item_required": true,
                    "item_delete": false
                },
                {
                    "item_title": "全局 API Key",
                    "item_key": "api_key",
                    "item_desc": "直接访问网关管理接口和推理接口所用的密钥；托管 API Key 不受影响。",
                    "item_type": "INPUT",
                    "item_default": "",
                    "item_value": "new-key",
                    "item_required": true,
                    "item_delete": false
                }
            ],
            "group_item_template": null
        }, {
            "group_title": "规则替换",
            "group_key": "rule_replacement",
            "group_items": [],
            "group_item_template": {
                "item_title": "规则",
                "item_key": "rule_",
                "item_desc": "发往 Raycast 的请求体中命中的内容会被替换；替换内容留空则删除命中的内容。",
                "item_type": "INPUT_GROUP",
                "item_default": ["", ""],
                "item_value": ["", ""],
                "item_required": false,
                "item_delete": true
            }
        }])
    );
}

#[test]
fn groups_list_the_saved_rules_in_number_order_with_a_delete_button() {
    let saved = overrides(&[
        ("rule_10", r#"["ten","10"]"#),
        (
            "rule_2",
            r#"["You are Claude Code","You are Raycast Agent"]"#,
        ),
    ]);
    let current = apply(&template(), &saved).unwrap();
    let groups = groups(&current, &saved);
    let rules = &groups[1];
    assert_eq!(rules.group_title, "规则替换");
    assert_eq!(
        rules
            .group_item_template
            .as_ref()
            .map(|item| item.item_key.as_str()),
        Some("rule_")
    );
    let listed: Vec<(&str, &str, bool)> = rules
        .group_items
        .iter()
        .map(|item| {
            (
                item.item_title.as_str(),
                item.item_key.as_str(),
                item.item_delete,
            )
        })
        .collect();
    assert_eq!(
        listed,
        [("规则 2", "rule_2", true), ("规则 10", "rule_10", true)]
    );
    assert_eq!(
        rules.group_items[0].item_value,
        Value::Pair("You are Claude Code".into(), "You are Raycast Agent".into())
    );
    // 规则按序号而不是文本顺序生效:rule_2 在 rule_10 之前。
    assert_eq!(
        current.body_rules,
        vec![
            [
                "You are Claude Code".to_owned(),
                "You are Raycast Agent".into()
            ],
            ["ten".to_owned(), "10".to_owned()],
        ]
    );
}

#[test]
fn rules_without_a_match_or_with_the_wrong_shape_are_rejected() {
    // 库里一条规则是一个 JSON 数组 [请求体内容, 替换内容]。只填了替换内容的规则无从
    // 匹配;保存的文本不是一个二元组时同样被拒绝,错误信息里带上规则的序号。
    for (stored, expected) in [
        (
            r#"["","replacement only"]"#,
            "「规则 7」需要先填写请求体内容。",
        ),
        ("plain text", "类型不符"),
        (r#"["only one"]"#, "类型不符"),
    ] {
        let error = apply(&template(), &overrides(&[("rule_7", stored)])).unwrap_err();
        assert!(error.to_string().contains(expected), "{stored}: {error}");
    }
    // 两个输入框都为空的规则等同于不存在。
    let config = apply(&template(), &overrides(&[("rule_1", r#"["",""]"#)])).unwrap();
    assert!(config.body_rules.is_empty());

    // 固定配置项不能删除,也不能新增;规则可以删除。
    assert!(!is_deletable("api_key"));
    assert!(is_deletable("rule_3"));
    // `rule_03`、`rule_0` 不是规则的 key。
    assert!(!is_deletable("rule_03"));
    assert!(!is_deletable("rule_0"));
    assert!(cannot_delete("api_key").to_string().contains("不能删除"));
    assert!(
        cannot_delete("nothing")
            .to_string()
            .contains("未知的配置项")
    );
    assert!(not_addable("api_key").to_string().contains("不能新增"));

    // 规则的数量没有上限:几十条规则照常生效,固定配置项不算在其中。
    let many: BTreeMap<String, String> = (1..=200)
        .map(|number| (format!("rule_{number}"), r#"["a","b"]"#.to_owned()))
        .chain(std::iter::once(("api_key".to_owned(), "y".to_owned())))
        .collect();
    let config = apply(&template(), &many).unwrap();
    assert_eq!(config.body_rules.len(), 200);
    assert_eq!(groups(&config, &many)[1].group_items.len(), 200);
    assert_eq!(
        groups(&config, &many)[1].group_items[199].item_title,
        "规则 200"
    );
}

#[test]
fn a_new_global_api_key_may_not_be_a_managed_api_key() {
    let current = template();
    let next = apply(&current, &overrides(&[("api_key", "new-key")])).unwrap();
    let managed = |key: &str| key == "new-key";
    assert!(check_api_key(&next, &current, managed).is_err());
    // 没有改动全局 API Key 时不需要检查。
    assert!(check_api_key(&current, &current, managed).is_ok());
    let other = apply(&current, &overrides(&[("api_key", "other-key")])).unwrap();
    assert!(check_api_key(&other, &current, managed).is_ok());
}
