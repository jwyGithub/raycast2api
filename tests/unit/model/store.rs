use super::*;

fn store() -> (Db, ModelAliasStore) {
    let db = Db::open(":memory:").unwrap();
    let store = ModelAliasStore::new(db.clone());
    (db, store)
}

#[test]
fn one_alias_maps_to_one_model_but_a_model_can_have_many_aliases() {
    let (_, s) = store();
    s.create("claude-sonnet-5-5", "anthropic-claude-fable-5-2")
        .unwrap();
    // 同一别名换目标、或重复添加,都不允许,且不改动已有映射。
    for target in ["anthropic-claude-fable-5-1", "anthropic-claude-fable-5-2"] {
        assert_eq!(
            s.create("claude-sonnet-5-5", target),
            Err(CreateError::Exists("anthropic-claude-fable-5-2".into()))
        );
    }
    assert_eq!(
        s.resolve("claude-sonnet-5-5").as_deref(),
        Some("anthropic-claude-fable-5-2")
    );
    // 不同别名可以指向同一个模型。
    s.create("a-second-alias", "anthropic-claude-fable-5-2")
        .unwrap();
    let names: Vec<_> = s.by_model()["anthropic-claude-fable-5-2"]
        .iter()
        .map(|entry| entry.alias.clone())
        .collect();
    assert_eq!(names, ["a-second-alias", "claude-sonnet-5-5"]);
}

#[test]
fn delete_frees_the_alias_for_a_new_target() {
    let (_, s) = store();
    s.create("x", "m1").unwrap();
    assert!(s.delete("x").unwrap());
    assert!(!s.delete("x").unwrap());
    assert_eq!(s.resolve("x"), None);
    s.create("x", "m2").unwrap();
    assert_eq!(s.resolve("x").as_deref(), Some("m2"));
}

#[test]
fn aliases_survive_reopen() {
    let (db, s) = store();
    s.create("keep", "m1").unwrap();
    s.create("gone", "m2").unwrap();
    s.delete("gone").unwrap();
    // 模拟重启:同一个库重新加载,缓存应与库一致。
    let reopened = ModelAliasStore::new(db);
    assert_eq!(reopened.resolve("keep").as_deref(), Some("m1"));
    assert_eq!(reopened.resolve("gone"), None);
    // 创建时间随库持久化,重启后不丢。
    assert_eq!(reopened.by_model()["m1"], s.by_model()["m1"]);
    assert!(reopened.by_model()["m1"][0].created_at > 0);
}
