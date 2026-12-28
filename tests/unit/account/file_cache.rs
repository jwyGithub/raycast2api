use super::*;

fn cache() -> FileIdCache {
    FileIdCache::new(Db::open(":memory:").unwrap()).unwrap()
}

#[test]
fn put_get_round_trip_and_overwrite() {
    let cache = cache();
    assert_eq!(cache.get("a@x.com", "thread", "hash1"), None);
    cache.put("a@x.com", "thread", "hash1", "file-1");
    assert_eq!(
        cache.get("a@x.com", "thread", "hash1"),
        Some("file-1".into())
    );
    // 同键覆盖。
    cache.put("a@x.com", "thread", "hash1", "file-2");
    assert_eq!(
        cache.get("a@x.com", "thread", "hash1"),
        Some("file-2".into())
    );
    // 账号 / 会话隔离:同 hash 换账号或换会话都查不到。
    assert_eq!(cache.get("b@x.com", "thread", "hash1"), None);
    assert_eq!(cache.get("a@x.com", "other", "hash1"), None);
}

#[test]
fn purge_account_removes_only_that_account() {
    let cache = cache();
    cache.put("a@x.com", "t", "h", "f1");
    cache.put("b@x.com", "t", "h", "f2");
    cache.purge_account("a@x.com");
    assert_eq!(cache.get("a@x.com", "t", "h"), None);
    assert_eq!(cache.get("b@x.com", "t", "h"), Some("f2".into()));
}

/// 会话粘性查询:返回该会话最近上传图片的账号(按 used_at 最新)。
#[test]
fn last_upload_account_returns_most_recent_for_thread() {
    let cache = cache();
    assert_eq!(cache.last_upload_account("t"), None, "empty cache");
    cache.put("a@x.com", "t", "h1", "f1");
    assert_eq!(cache.last_upload_account("t"), Some("a@x.com".into()));
    // 同会话另一账号后上传:粘到最新的。同秒 put 分不出先后,直接用
    // 递增 used_at 写,模拟真实的时间推进。
    {
        let mut conn = cache.db.lock();
        diesel::sql_query(
            "INSERT INTO file_id_cache VALUES ('b@x.com', 't', 'h2', 'f2', 9999999999)",
        )
        .execute(&mut *conn)
        .unwrap();
    }
    assert_eq!(cache.last_upload_account("t"), Some("b@x.com".into()));
    // 其他会话不受影响。
    assert_eq!(cache.last_upload_account("other"), None);
}

/// 裁剪逻辑本体:手工塞满后下一次触发(过 FILE_CACHE_TRIM_INTERVAL 门槛的 put)删掉
/// 最老的溢出条目。不真灌 10 万行 —— 那只测了 SQLite,不测我们的 SQL。
#[test]
fn lru_trim_drops_oldest_rows() {
    let cache = cache();
    let mut conn = cache.db.lock();
    // 直接灌 FILE_CACHE_MAX_ENTRIES + 5 行,used_at 递增保证"最老"确定。
    let mut batch = String::from("BEGIN;");
    for i in 0..super::FILE_CACHE_MAX_ENTRIES + 5 {
        batch.push_str(&format!(
            "INSERT INTO file_id_cache VALUES ('a@x.com', 't', 'h{i}', 'f{i}', {i});"
        ));
    }
    batch.push_str("COMMIT;");
    conn.batch_execute(&batch).unwrap();
    drop(conn);

    // 触发一次节流窗口内的 put(计数器到 FILE_CACHE_TRIM_INTERVAL 门槛才裁剪)。
    for _ in 0..super::FILE_CACHE_TRIM_INTERVAL {
        cache.put("a@x.com", "t", "trigger", "trigger-file");
    }
    let mut conn = cache.db.lock();
    #[derive(QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        count: i64,
    }
    let count = diesel::sql_query("SELECT COUNT(*) AS count FROM file_id_cache")
        .get_result::<Count>(&mut *conn)
        .unwrap()
        .count;
    assert_eq!(count, super::FILE_CACHE_MAX_ENTRIES as i64);
    // 裁掉 6 行:溢出的 5 条(h0..h4)+ 触发行自己(trigger,used_at 最新
    // 但总量超出 1)。h0..h4 与更早的都不在了,现存最老是 h5。
    #[derive(QueryableByName)]
    struct Hash {
        #[diesel(sql_type = diesel::sql_types::Text)]
        content_hash: String,
    }
    let oldest: Vec<Hash> =
        diesel::sql_query("SELECT content_hash FROM file_id_cache ORDER BY used_at ASC LIMIT 1")
            .load(&mut *conn)
            .unwrap();
    assert_eq!(oldest[0].content_hash, "h6", "oldest rows must be trimmed");
    // 触发行存留(它是最新的)。
    let trigger: Vec<Hash> =
        diesel::sql_query("SELECT content_hash FROM file_id_cache WHERE content_hash = 'trigger'")
            .load(&mut *conn)
            .unwrap();
    assert_eq!(trigger.len(), 1);
}

/// `new` 对坏库返回错误而非 panic(:memory: 正常建表;这里验证签名)。
#[test]
fn new_is_fallible() {
    let result = FileIdCache::new(Db::open(":memory:").unwrap());
    assert!(result.is_ok());
}
