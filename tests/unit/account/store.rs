use super::*;
use crate::account::wire::AccountRecord;
use crate::storage::db::Db;

/// 测试用的合法 device_id(64 位小写 hex)。
const TEST_DEVICE_ID: &str = "1111111111111111111111111111111111111111111111111111111111111111";

fn rec(email: &str, token: &str) -> AccountRecord {
    serde_json::from_value(serde_json::json!({
        "tag": "t",
        "user": { "email": email },
        "device_id": TEST_DEVICE_ID,
        "access_token": token,
        "refresh_token": "r1"
    }))
    .unwrap()
}

fn upsert_enabled(
    store: &AccountStore,
    record: &AccountRecord,
) -> Result<UpsertOutcome, GatewayError> {
    let result = store.upsert(record)?;
    store.set_use_status(&record.email().unwrap(), "enable")?;
    Ok(result)
}

fn store() -> AccountStore {
    AccountStore::new(Db::open(":memory:").unwrap())
}

fn all(store: &AccountStore) -> Vec<AccountRow> {
    store.list_all().unwrap()
}

#[test]
fn single_export_skips_unrelated_invalid_user_json() {
    let store = store();
    store.upsert(&rec("broken@x", "first")).unwrap();
    store.upsert(&rec("ok@x", "second")).unwrap();
    diesel::update(accounts::table.filter(accounts::email.eq("broken@x")))
        .set(accounts::user_json.eq("{"))
        .execute(&mut *store.db.lock())
        .unwrap();

    assert!(store.export_records(None).is_err());
    assert!(store.export_records(Some("missing@x")).unwrap().is_empty());
    let records = store.export_records(Some("ok@x")).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].access_token, "second");
}

/// 粘性选号:可用时返回指定账号(不推进轮询游标),不可用返回 None。
#[test]
fn preferred_available_returns_usable_account_or_none() {
    let store = store();
    for email in ["a@test", "b@test"] {
        upsert_enabled(&store, &rec(email, "rca_test")).unwrap();
    }
    // 先耗一次轮询,游标落在 a。之后紧跟一次 next_available 会返回 b;
    // 若中间插入的粘性查询也推进了游标,轮询就会跳过 b。
    let first = store.next_available().unwrap().email;

    // 可用:原样返回,且轮询游标不动。
    let sticky = store.preferred_available("b@test").unwrap();
    assert_eq!(sticky.email, "b@test");
    let next = store.next_available().unwrap().email;
    assert_ne!(first, next, "轮询必须继续正常推进;粘性查询不改变池顺序");

    // 摘除后:None,回退轮询。
    store.mark_unavailable("b@test", "test removal").unwrap();
    assert!(store.preferred_available("b@test").is_none());
    // 冷却中:None。
    upsert_enabled(&store, &rec("b@test", "rca_test")).unwrap();
    store
        .mark_cooldown("b@test", crate::util::unix_secs() as i64 + 3600, "cooldown")
        .unwrap();
    assert!(store.preferred_available("b@test").is_none());
    // 不存在的账号:None。
    assert!(store.preferred_available("ghost@test").is_none());
}

#[test]
fn concurrent_selection_advances_cursor_inside_connection_lock() {
    let store = std::sync::Arc::new(AccountStore::new(Db::open(":memory:").unwrap()));
    for email in ["a@test", "b@test"] {
        let record = serde_json::from_value(
                serde_json::json!({"user":{"email":email},"device_id":"1111111111111111111111111111111111111111111111111111111111111111","access_token":"rca_test"}),
            )
            .unwrap();
        upsert_enabled(&store, &record).unwrap();
    }
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(9));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let store = store.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                store.next_available().unwrap().email
            })
        })
        .collect();
    barrier.wait();
    let emails: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    assert_eq!(emails.iter().filter(|email| *email == "a@test").count(), 4);
}

#[test]
fn upsert_three_states() {
    let s = store();
    // 插入
    assert_eq!(
        upsert_enabled(&s, &rec("a@x", "t1")).unwrap(),
        UpsertOutcome::Inserted
    );
    // token 相同 → 跳过
    assert_eq!(
        upsert_enabled(&s, &rec("a@x", "t1")).unwrap(),
        UpsertOutcome::Unchanged
    );
    // token 变化 → 更新
    assert_eq!(
        upsert_enabled(&s, &rec("a@x", "t2")).unwrap(),
        UpsertOutcome::Updated
    );
    assert_eq!(all(&s)[0].access_token, "t2");
}

#[test]
fn update_resets_availability() {
    let s = store();
    upsert_enabled(&s, &rec("a@x", "t1")).unwrap();
    s.mark_unavailable("a@x", "token 失效 (401)").unwrap();
    assert!(!all(&s)[0].available);
    // 带 token 更新 → 恢复
    upsert_enabled(&s, &rec("a@x", "t9")).unwrap();
    let row = all(&s)[0].clone();
    assert!(row.available);
    assert_eq!(row.unavailable_reason, None);
}

#[test]
fn get_single_account() {
    let s = store();
    // 不存在 → None
    assert!(s.get("a@x").unwrap().is_none());
    upsert_enabled(&s, &rec("a@x", "t1")).unwrap();
    let row = s.get("a@x").unwrap().expect("should exist");
    assert_eq!(row.access_token, "t1");
    assert_eq!(row.has_pro_features, None);
    // 带 has_pro 的完整信息写入后再读出
    s.update_info(
        "a@x",
        &crate::account::wire::AccountInfo {
            has_pro_features: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(s.get("a@x").unwrap().unwrap().has_pro_features, Some(true));
}

#[test]
fn upsert_without_email_is_bad_request() {
    let s = store();
    let bad: AccountRecord = serde_json::from_str(r#"{ "access_token": "t" }"#).unwrap();
    assert!(matches!(
        upsert_enabled(&s, &bad).unwrap_err(),
        GatewayError::BadRequest(_)
    ));
}

#[test]
fn rotation_cycles_and_skips_unavailable() {
    let s = store();
    upsert_enabled(&s, &rec("a@x", "ta")).unwrap();
    upsert_enabled(&s, &rec("b@x", "tb")).unwrap();
    upsert_enabled(&s, &rec("c@x", "tc")).unwrap();
    assert_eq!(s.next_available().unwrap().email, "a@x");
    assert_eq!(s.next_available().unwrap().email, "b@x");
    // 摘除 b 后,轮到 c,再循环 a、c
    s.mark_unavailable("b@x", "额度耗尽").unwrap();
    assert_eq!(s.next_available().unwrap().email, "c@x");
    assert_eq!(s.next_available().unwrap().email, "a@x");
    assert_eq!(s.next_available().unwrap().email, "c@x");
}

#[test]
fn cooldown_skips_account_until_expiry() {
    let s = store();
    upsert_enabled(&s, &rec("a@x", "ta")).unwrap();
    upsert_enabled(&s, &rec("b@x", "tb")).unwrap();

    // a 进入冷却:轮询只剩 b。
    s.mark_cooldown("a@x", unix_secs() as i64 + 600, "限额 25/h")
        .unwrap();
    assert_eq!(s.next_available().unwrap().email, "b@x");
    assert_eq!(s.next_available().unwrap().email, "b@x");
    let a = &all(&s)[0];
    assert!(a.available, "冷却不摘号");
    assert!(a.cooldown_until.is_some());

    // 冷却到期自动恢复。
    s.mark_cooldown("a@x", unix_secs() as i64 - 1, "已过期")
        .unwrap();
    assert_eq!(s.next_available().unwrap().email, "a@x");
}

#[test]
fn no_available_account_errors() {
    let s = store();
    assert!(matches!(
        s.next_available().unwrap_err(),
        GatewayError::NoAccount(_)
    ));
    upsert_enabled(&s, &rec("a@x", "ta")).unwrap();
    s.mark_unavailable("a@x", "x").unwrap();
    assert!(matches!(
        s.next_available().unwrap_err(),
        GatewayError::NoAccount(_)
    ));
}

#[test]
fn delete_reports_existence() {
    let s = store();
    upsert_enabled(&s, &rec("a@x", "ta")).unwrap();
    assert_eq!(s.delete(Some("a@x"), None).unwrap(), 1);
    assert_eq!(s.delete(Some("a@x"), None).unwrap(), 0);
    assert!(all(&s).is_empty());
}

#[test]
fn update_info_writes_quota_and_availability() {
    let s = store();
    upsert_enabled(&s, &rec("a@x", "ta")).unwrap();
    let info = AccountInfo {
        tier: Some("pro".into()),
        sub_status: Some("trialing".into()),
        remaining_credits: Some(5.5),
        total_credits: Some(10.0),
        remaining_usd: Some(0.55),
        ..AccountInfo::default()
    };
    s.update_info("a@x", &info).unwrap();
    let row = all(&s)[0].clone();
    assert_eq!(row.tier.as_deref(), Some("pro"));
    assert_eq!(row.remaining_credits, Some(5.5));
    assert!(row.info_fetched_at.is_some());

    // set_available 独立操作
    s.set_available("a@x", false, Some("额度耗尽")).unwrap();
    assert!(!all(&s)[0].available);
    s.set_available("a@x", true, None).unwrap();
    assert!(all(&s)[0].available);
}

#[test]
fn quota_and_availability_commit_together_and_report_write_failures() {
    let store = store();
    let email = "quota@test";
    upsert_enabled(&store, &rec(email, "test")).unwrap();
    let refresh = |remaining| {
        let info = AccountInfo {
            remaining_credits: remaining,
            ..Default::default()
        };
        store.update_info_with_availability(
            email,
            &info,
            crate::account::quota_refresh::decide(&info),
        )
    };
    refresh(Some(5.0)).unwrap();
    store
        .db
        .lock()
        .batch_execute(
            "CREATE TRIGGER reject_state BEFORE UPDATE OF available, cooldown_until ON accounts
         BEGIN SELECT RAISE(ABORT, 'state write failed'); END;",
        )
        .unwrap();
    assert!(matches!(refresh(Some(0.0)), Err(GatewayError::Internal(_))));
    let row = store.preferred_available(email).unwrap();
    assert_eq!(row.remaining_credits, Some(5.0));
    assert!(store.mark_unavailable(email, "test").is_err());
    assert!(store.mark_cooldown(email, i64::MAX, "test").is_err());

    store
        .db
        .lock()
        .batch_execute("DROP TRIGGER reject_state")
        .unwrap();
    refresh(Some(0.0)).unwrap();
    assert!(store.preferred_available(email).is_none());
    refresh(None).unwrap();
    let row = store.get(email).unwrap().unwrap();
    assert!(!row.available);
    assert_eq!(row.unavailable_reason.as_deref(), Some("额度耗尽"));
    refresh(Some(1.0)).unwrap();
    assert!(
        store
            .preferred_available(email)
            .unwrap()
            .unavailable_reason
            .is_none()
    );
    store.delete(Some(email), None).unwrap();
    assert!(matches!(refresh(Some(1.0)), Err(GatewayError::NotFound(_))));
}
