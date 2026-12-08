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
//! 应命中)。上限防膨胀:按行数 LRU 裁剪。

use diesel::connection::SimpleConnection;
use diesel::prelude::*;

use crate::storage::db::{Db, blocking};

/// 缓存条目上限(行数)。每行约 150 字节,10 万行 ~15 MB,足够。
const MAX_ENTRIES: usize = 100_000;

/// (账号, 会话, 内容 sha256) → fileId 的持久 LRU。
pub struct FileIdCache {
    db: Db,
}

impl FileIdCache {
    pub fn new(db: Db) -> Self {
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
            .unwrap_or_else(|e| panic!("create file_id_cache: {e}"));
        }
        Self { db }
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

    /// 写缓存(覆盖同键旧值),并裁剪超出上限的最旧条目。写失败仅记日志,
    /// 不影响主链路(下一轮重传一次而已)。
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
            // LRU 裁剪:超出上限时删掉最旧的。
            let trim = format!(
                "DELETE FROM file_id_cache WHERE rowid IN (
                    SELECT rowid FROM file_id_cache ORDER BY used_at ASC
                    LIMIT MAX(0, (SELECT COUNT(*) FROM file_id_cache) - {MAX_ENTRIES})
                );"
            );
            if let Err(error) = diesel::sql_query(&trim).execute(&mut *conn) {
                crate::trace_warn!("file-cache", "trim failed: {error}");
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
}

fn unix_now() -> i64 {
    crate::util::unix_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_get_round_trip_and_overwrite() {
        let cache = FileIdCache::new(Db::open(":memory:").unwrap());
        assert_eq!(cache.get("a@x.com", "thread", "hash1"), None);
        cache.put("a@x.com", "thread", "hash1", "file-1");
        assert_eq!(cache.get("a@x.com", "thread", "hash1"), Some("file-1".into()));
        // 同键覆盖。
        cache.put("a@x.com", "thread", "hash1", "file-2");
        assert_eq!(cache.get("a@x.com", "thread", "hash1"), Some("file-2".into()));
        // 账号 / 会话隔离:同 hash 换账号或换会话都查不到。
        assert_eq!(cache.get("b@x.com", "thread", "hash1"), None);
        assert_eq!(cache.get("a@x.com", "other", "hash1"), None);
    }

    #[test]
    fn purge_account_removes_only_that_account() {
        let cache = FileIdCache::new(Db::open(":memory:").unwrap());
        cache.put("a@x.com", "t", "h", "f1");
        cache.put("b@x.com", "t", "h", "f2");
        cache.purge_account("a@x.com");
        assert_eq!(cache.get("a@x.com", "t", "h"), None);
        assert_eq!(cache.get("b@x.com", "t", "h"), Some("f2".into()));
    }

    #[test]
    fn lru_trims_oldest_beyond_capacity() {
        let cache = FileIdCache::new(Db::open(":memory:").unwrap());
        for i in 0..super::MAX_ENTRIES + 5 {
            cache.put("a@x.com", "t", &format!("h{i}"), &format!("f{i}"));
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
    }
}
