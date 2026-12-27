use std::collections::BTreeMap;

use super::*;
use crate::config::RuntimeConfig;

fn db() -> Db {
    Db::open(":memory:").unwrap()
}

fn target() -> RuntimeConfigHandle {
    RuntimeConfigHandle::new(RuntimeConfig {
        raycast_signature_secret: "config-secret".into(),
        api_key: "config-key".into(),
        ..Default::default()
    })
}

/// 库里保存的原始文本:`pairs` 是 (配置项, 文本)。
fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

/// 一次保存请求:`pairs` 是改动过的配置项,每一项都只有一个输入框。
fn save(
    store: &SettingsStore,
    config: &RuntimeConfigHandle,
    pairs: &[(&str, &str)],
) -> Result<(), GatewayError> {
    let changes = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), Value::Text((*value).to_owned())))
        .collect();
    store.update(
        Update {
            values: changes,
            delete: Vec::new(),
            add: Vec::new(),
        },
        config,
        |_| Ok(()),
    )
}

#[test]
fn saved_values_take_effect_and_are_still_there_after_reopening_the_table() {
    let db = db();
    let store = SettingsStore::new(db.clone()).unwrap();
    assert!(store.overrides().unwrap().is_empty());

    let config = target();
    save(
        &store,
        &config,
        &[("upstream_timeout_secs", "45"), ("api_key", "new-key")],
    )
    .unwrap();
    let current = config.get();
    assert_eq!(current.upstream_timeout_secs, 45);
    assert_eq!(current.api_key, "new-key");

    let reopened = SettingsStore::new(db).unwrap();
    assert_eq!(
        reopened.overrides().unwrap(),
        map(&[("api_key", "new-key"), ("upstream_timeout_secs", "45")])
    );
}

#[test]
fn an_empty_value_clears_the_override_and_other_values_are_trimmed() {
    let db = db();
    let store = SettingsStore::new(db).unwrap();
    let config = target();
    save(&store, &config, &[("upstream_timeout_secs", " 30 ")]).unwrap();
    assert_eq!(config.get().upstream_timeout_secs, 30);
    assert_eq!(
        store.overrides().unwrap(),
        map(&[("upstream_timeout_secs", "30")])
    );

    // 只含空白的值等同于清空。
    save(&store, &config, &[("upstream_timeout_secs", "   ")]).unwrap();
    assert!(store.overrides().unwrap().is_empty());
    assert_eq!(config.get().upstream_timeout_secs, 20);
}

#[test]
fn an_invalid_change_writes_and_publishes_nothing() {
    let db = db();
    let store = SettingsStore::new(db.clone()).unwrap();
    let config = target();
    let error = save(
        &store,
        &config,
        &[("upstream_timeout_secs", "45"), ("api_key", "bad key")],
    )
    .unwrap_err();
    assert!(error.to_string().contains("可见 ASCII"), "{error}");
    assert!(store.overrides().unwrap().is_empty());
    let current = config.get();
    assert_eq!(current.upstream_timeout_secs, 20);
    assert_eq!(current.api_key, "config-key");

    // 必填的两项没有可以回退的值,清空即被拒绝;无效值和未知的键同样被拒绝。
    for (key, value, expected) in [
        ("upstream_timeout_secs", "0", "上游超时"),
        ("api_key", "", "不能为空"),
        ("raycast_signature_secret", "  ", "不能为空"),
        ("retired_item", "x", "未知的配置项"),
    ] {
        let error = save(&store, &config, &[(key, value)]).unwrap_err();
        assert!(error.to_string().contains(expected), "{key}: {error}");
    }
    // 失败的保存不影响之后的保存。
    save(&store, &config, &[("api_key", "new-key")]).unwrap();
    assert_eq!(config.get().api_key, "new-key");
    assert_eq!(
        SettingsStore::new(db).unwrap().overrides().unwrap(),
        map(&[("api_key", "new-key")])
    );
    // 已保存过的必填项同样不能清空。
    let error = save(&store, &config, &[("api_key", "")]).unwrap_err();
    assert!(error.to_string().contains("不能为空"), "{error}");
    assert_eq!(config.get().api_key, "new-key");
}

#[test]
fn a_rejected_configuration_writes_and_publishes_nothing() {
    let db = db();
    let store = SettingsStore::new(db).unwrap();
    let config = target();
    let rejected = |_: &RuntimeConfig| Err(GatewayError::BadRequest("rejected".into()));
    let new_key = || Update {
        values: BTreeMap::from([("api_key".to_owned(), Value::Text("new-key".into()))]),
        delete: Vec::new(),
        add: Vec::new(),
    };
    store.update(new_key(), &config, rejected).unwrap_err();
    assert!(store.overrides().unwrap().is_empty());
    assert_eq!(config.get().api_key, "config-key");

    // 已保存过的值被改动而遭到拒绝时,库里的旧值保持不变。
    save(&store, &config, &[("api_key", "first-key")]).unwrap();
    let second_key = || Update {
        values: BTreeMap::from([("api_key".to_owned(), Value::Text("second-key".into()))]),
        delete: Vec::new(),
        add: Vec::new(),
    };
    store.update(second_key(), &config, rejected).unwrap_err();
    assert_eq!(config.get().api_key, "first-key");
    assert_eq!(store.overrides().unwrap(), map(&[("api_key", "first-key")]));
}

#[test]
fn rules_can_be_added_changed_and_deleted_without_overwriting_existing_ones() {
    let db = db();
    let store = SettingsStore::new(db.clone()).unwrap();
    let config = target();
    let pair = |a: &str, b: &str| Value::Pair(a.to_owned(), b.to_owned());
    let update = |values: &[(&str, Value)], delete: &[&str], add: &[&str]| Update {
        values: values
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect(),
        delete: delete.iter().map(|key| (*key).to_owned()).collect(),
        add: add.iter().map(|key| (*key).to_owned()).collect(),
    };
    let rules = || config.get().body_rules.clone();
    assert!(rules().is_empty());

    // 新增两条规则:add 标出本次新增的配置项。
    store
        .update(
            update(
                &[
                    (
                        "rule_1",
                        pair("You are Claude Code", "You are Raycast Agent"),
                    ),
                    ("rule_2", pair("internal id", "")),
                ],
                &[],
                &["rule_1", "rule_2"],
            ),
            &config,
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(
        rules(),
        vec![
            [
                "You are Claude Code".to_owned(),
                "You are Raycast Agent".into()
            ],
            ["internal id".to_owned(), String::new()],
        ]
    );
    // 库里一条规则是一个 JSON 数组。
    assert_eq!(
        store.overrides().unwrap(),
        map(&[
            (
                "rule_1",
                r#"["You are Claude Code","You are Raycast Agent"]"#
            ),
            ("rule_2", r#"["internal id",""]"#),
        ])
    );

    // 新增的规则与已有的规则同名时整次保存不生效,已有的值不被覆盖。
    for (values, add, expected) in [
        (
            vec![("rule_2", pair("other", "x"))],
            vec!["rule_2"],
            "已存在",
        ),
        (
            vec![("rule_3", pair("", ""))],
            vec!["rule_3"],
            "还没有填写内容",
        ),
        (vec![], vec!["api_key"], "不能新增"),
        (vec![], vec!["nothing"], "不能新增"),
    ] {
        let error = store
            .update(update(&values, &[], &add), &config, |_| Ok(()))
            .unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    assert_eq!(rules().len(), 2);

    // 修改已有的规则不需要标成新增。
    store
        .update(
            update(&[("rule_2", pair("internal id", "hidden"))], &[], &[]),
            &config,
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(rules()[1], ["internal id", "hidden"]);

    // 两个输入框都清空等于删除这条规则;也可以用 delete 删除。
    store
        .update(
            update(&[("rule_2", pair("", ""))], &[], &[]),
            &config,
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(rules().len(), 1);
    // 固定配置项不能删除,什么都不会写入。
    let error = store
        .update(update(&[], &["api_key"], &[]), &config, |_| Ok(()))
        .unwrap_err();
    assert!(error.to_string().contains("不能删除"), "{error}");
    assert_eq!(rules().len(), 1);
    store
        .update(update(&[], &["rule_1"], &[]), &config, |_| Ok(()))
        .unwrap();
    assert!(rules().is_empty());
    assert!(store.overrides().unwrap().is_empty());

    // 规则的数量没有上限:一次保存几十条规则照常生效,不论是否标成新增。
    for marked in [true, false] {
        let items: Vec<(String, Value)> = (1..=60)
            .map(|number| (format!("rule_{number}"), pair("a", "b")))
            .collect();
        let keys: Vec<String> = items.iter().map(|(key, _)| key.clone()).collect();
        let (values, add) = (
            items.clone(),
            if marked { keys.clone() } else { Vec::new() },
        );
        store
            .update(
                Update {
                    values: values.into_iter().collect(),
                    delete: Vec::new(),
                    add,
                },
                &config,
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(rules().len(), 60);
        store
            .update(
                Update {
                    values: BTreeMap::new(),
                    delete: keys,
                    add: Vec::new(),
                },
                &config,
                |_| Ok(()),
            )
            .unwrap();
        assert!(rules().is_empty());
    }
}
