//! 持久的上传附件 fileId 缓存:(账号 email, thread_id, 内容 sha256) → 上游 fileId。
//!
//! 逆向依据(2.15.1 bundle,2026-12-08):真实客户端在用户附加图片时**立即**
//! 上传一次拿到 fileId,存进本地聊天历史;此后每一轮请求只回放
//! `{id, type:"image"}` 引用,从不重传字节(`h6t` 消息序列化 + `jti` 上传函数)。
//! 网关无状态,客户端每轮重发内联图片;不缓存的话同一张图每轮重复上传
//! (`ai/files` POST + presigned PUT,历史里每张图 2 个请求),且 fileId 每轮
//! 变化 —— 与真实客户端"同会话同图恒同 id、零新增上传"的行为可区分,是指纹。
//!
//! 键的三个维度都与客户端语义对齐:
//! - 账号:附件 ACL 绑定上传账号,换号引用别人的 fileId 无效;
//! - thread_id:客户端上传 body 带 `chat_id`,文件按 chat 作用域注册;
//!   网关 thread_id 由首条 user 消息派生,同一会话稳定,等价 chat_id。
//! - 内容 sha256:同一会话里同一张图复用同一次上传(客户端按 fileId 去重,
//!   见 `rjt` 的 `r.has(e.id)` 逻辑;网关没有 id,内容哈希是最接近的替身)。
//!
//! 落盘而非进程内:网关重启不应丢缓存(客户端历史持久,重启后第二轮同样
//! 应命中)。上限防膨胀:按行数 LRU 裁剪(节流:每 256 次 put 触发一次裁剪)。
//!
//! 已知风险(接受,暂不处理):上游侧删除文件 / 账号 ACL 变更会让缓存条目
//! 指向失效 fileId,后续轮次会一直引用死 id 直到 LRU 淘汰。上游目前没有
//! "附件不存在"类结构化错误可供精确驱逐;若线上观察到该形态,在此加
//! "引用失败 → 删条目" 的失效路径。账号摘除时 [`Self::purge_account`]
//! 兜底清理整账号。

use diesel::connection::SimpleConnection;
use diesel::prelude::*;

use crate::storage::db::{Db, blocking};

/// 缓存条目上限(行数)。每行约 150 字节,10 万行 ~15 MB,足够。
const MAX_ENTRIES: usize = 100_000;

/// 每 N 次 put 触发一次 LRU 裁剪(裁剪带全表扫描,不能每次都跑)。
const TRIM_EVERY: usize = 256;

/// (账号, 会话, 内容 sha256) → fileId 的持久 LRU。
pub struct FileIdCache {
    db: Db,
    /// put 计数,用于节流 LRU 裁剪。原子计数,无需持锁跨操作。
    puts: std::sync::atomic::AtomicUsize,
}

impl FileIdCache {
    /// 建表(幂等)。表创建失败(磁盘损坏 / 权限)返回错误而非 panic,
    /// 与 `AppState::new` 的 `Result` 签名一致 —— 缓存失效只意味着每轮
    /// 重传,不该炸启动。
    pub fn new(db: Db) -> Result<Self, String> {
        {
            let mut conn = db.lock();
            conn.batch_execute(
                "CREATE TABLE IF NOT EXISTS file_id_cache (
                    account_email TEXT NOT NULL,
                    thread_id     TEXT NOT NULL,
                    content_hash  TEXT NOT NULL,
                    file_id       TEXT NOT NULL,
                    used_at       INTEGER NOT NULL,
                    PRIMARY KEY (account_email, thread_id, content_hash)
                );",
            )
            .map_err(|e| format!("create file_id_cache table: {e}"))?;
        }
        Ok(Self {
            db,
            puts: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// 查缓存。命中时顺带刷新 LRU 时间戳(写失败不影响读取)。
    pub fn get(&self, account_email: &str, thread_id: &str, content_hash: &str) -> Option<String> {
        blocking(|| {
            let mut conn = self.db.lock();
            #[derive(QueryableByName)]
            struct Row {
                #[diesel(sql_type = diesel::sql_types::Text)]
                file_id: String,
            }
            let row = diesel::sql_query(
                "SELECT file_id FROM file_id_cache
                 WHERE account_email = ? AND thread_id = ? AND content_hash = ?",
            )
            .bind::<diesel::sql_types::Text, _>(account_email)
            .bind::<diesel::sql_types::Text, _>(thread_id)
            .bind::<diesel::sql_types::Text, _>(content_hash)
            .get_result::<Row>(&mut *conn)
            .ok()?;
            let _ = diesel::sql_query(
                "UPDATE file_id_cache SET used_at = ?
                 WHERE account_email = ? AND thread_id = ? AND content_hash = ?",
            )
            .bind::<diesel::sql_types::BigInt, _>(unix_now())
            .bind::<diesel::sql_types::Text, _>(account_email)
            .bind::<diesel::sql_types::Text, _>(thread_id)
            .bind::<diesel::sql_types::Text, _>(content_hash)
            .execute(&mut *conn);
            Some(row.file_id)
        })
    }

    /// 写缓存(覆盖同键旧值)。写失败仅记日志,不影响主链路(下一轮重传
    /// 一次而已)。LRU 裁剪按 [`TRIM_EVERY`] 节流 —— 裁剪带全表扫描,常态
    /// 容量下每次 put 都跑是纯浪费。
    pub fn put(&self, account_email: &str, thread_id: &str, content_hash: &str, file_id: &str) {
        blocking(|| {
            let mut conn = self.db.lock();
            let result = diesel::sql_query(
                "INSERT INTO file_id_cache
                    (account_email, thread_id, content_hash, file_id, used_at)
                 VALUES (?, ?, ?, ?, ?)
                 ON CONFLICT(account_email, thread_id, content_hash)
                 DO UPDATE SET file_id = excluded.file_id, used_at = excluded.used_at",
            )
            .bind::<diesel::sql_types::Text, _>(account_email)
            .bind::<diesel::sql_types::Text, _>(thread_id)
            .bind::<diesel::sql_types::Text, _>(content_hash)
            .bind::<diesel::sql_types::Text, _>(file_id)
            .bind::<diesel::sql_types::BigInt, _>(unix_now())
            .execute(&mut *conn);
            if let Err(error) = result {
                crate::trace_warn!("file-cache", "insert failed: {error}");
                return;
            }
            // LRU 裁剪(节流):超出上限时删掉最旧的。
            #[allow(clippy::manual_is_multiple_of)]
            if self.puts.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % TRIM_EVERY == 0 {
                let trim = format!(
                    "DELETE FROM file_id_cache WHERE rowid IN (
                        SELECT rowid FROM file_id_cache ORDER BY used_at ASC
                        LIMIT MAX(0, (SELECT COUNT(*) FROM file_id_cache) - {MAX_ENTRIES})
                    );"
                );
                if let Err(error) = diesel::sql_query(&trim).execute(&mut *conn) {
                    crate::trace_warn!("file-cache", "trim failed: {error}");
                }
            }
        })
    }

    /// 删除某账号的全部缓存条目(账号摘除时调用,防泄漏)。
    pub fn purge_account(&self, account_email: &str) {
        blocking(|| {
            let mut conn = self.db.lock();
            let _ = diesel::sql_query("DELETE FROM file_id_cache WHERE account_email = ?")
                .bind::<diesel::sql_types::Text, _>(account_email)
                .execute(&mut *conn);
        })
    }

    /// 会话粘性查询:该会话最近一次上传图片用的账号。
    ///
    /// 识图请求的附件 ACL 绑定上传账号,换号后同图必然 miss 重传(fileId
    /// 每轮变化,与真客户端"同会话同图恒同 id"可区分,是指纹)。选号前
    /// 用本查询把识图会话粘回上次上传的账号;账号不可用时由选号层回退
    /// 轮询 —— 丢缓存换可用性,预期行为。
    pub fn last_upload_account(&self, thread_id: &str) -> Option<String> {
        blocking(|| {
            let mut conn = self.db.lock();
            #[derive(QueryableByName)]
            struct Row {
                #[diesel(sql_type = diesel::sql_types::Text)]
                account_email: String,
            }
            diesel::sql_query(
                "SELECT account_email FROM file_id_cache
                 WHERE thread_id = ?
                 ORDER BY used_at DESC
                 LIMIT 1",
            )
            .bind::<diesel::sql_types::Text, _>(thread_id)
            .get_result::<Row>(&mut *conn)
            .ok()
            .map(|row| row.account_email)
        })
    }
}

fn unix_now() -> i64 {
    crate::util::unix_secs() as i64
}

#[cfg(test)]
mod tests {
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

    /// 裁剪逻辑本体:手工塞满后下一次触发(过 TRIM_EVERY 门槛的 put)删掉
    /// 最老的溢出条目。不真灌 10 万行 —— 那只测了 SQLite,不测我们的 SQL。
    #[test]
    fn lru_trim_drops_oldest_rows() {
        let cache = cache();
        let mut conn = cache.db.lock();
        // 直接灌 MAX_ENTRIES + 5 行,used_at 递增保证"最老"确定。
        let mut batch = String::from("BEGIN;");
        for i in 0..super::MAX_ENTRIES + 5 {
            batch.push_str(&format!(
                "INSERT INTO file_id_cache VALUES ('a@x.com', 't', 'h{i}', 'f{i}', {i});"
            ));
        }
        batch.push_str("COMMIT;");
        conn.batch_execute(&batch).unwrap();
        drop(conn);

        // 触发一次节流窗口内的 put(计数器到 TRIM_EVERY 门槛才裁剪)。
        for _ in 0..super::TRIM_EVERY {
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
        assert_eq!(count, super::MAX_ENTRIES as i64);
        // 裁掉 6 行:溢出的 5 条(h0..h4)+ 触发行自己(trigger,used_at 最新
        // 但总量超出 1)。h0..h4 与更早的都不在了,现存最老是 h5。
        #[derive(QueryableByName)]
        struct Hash {
            #[diesel(sql_type = diesel::sql_types::Text)]
            content_hash: String,
        }
        let oldest: Vec<Hash> = diesel::sql_query(
            "SELECT content_hash FROM file_id_cache ORDER BY used_at ASC LIMIT 1",
        )
        .load(&mut *conn)
        .unwrap();
        assert_eq!(oldest[0].content_hash, "h6", "oldest rows must be trimmed");
        // 触发行存留(它是最新的)。
        let trigger: Vec<Hash> = diesel::sql_query(
            "SELECT content_hash FROM file_id_cache WHERE content_hash = 'trigger'",
        )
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
}
