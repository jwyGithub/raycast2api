//! 共享 SQLite 基础设施:连接管理,不含任何业务表知识。
//!
//! 各业务模块(如 `account`)的 store 持有一个 [`Db`],自己执行各自的
//! `CREATE TABLE IF NOT EXISTS`。新增使用方不需要改动本文件。

use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::sqlite::SqliteConnection;
use std::sync::{Arc, Mutex, MutexGuard};

/// 一个共享的 SQLite 连接(引用计数 + 互斥)。
///
/// Store operations run in a Tokio blocking section. The connection still serializes SQL;
/// use separate connections or a dedicated writer when measured lock contention warrants it.
#[derive(Clone)]
pub struct Db(Arc<Mutex<SqliteConnection>>);

impl Db {
    /// 打开(或创建)数据库文件;`:memory:` 用于测试。父目录不存在时
    /// 自动创建。WAL 与 busy timeout 让多线程/多进程读写更稳。
    pub fn open(path: &str) -> Result<Self, String> {
        if let Some(parent) = std::path::Path::new(path).parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create db dir '{}': {e}", parent.display()))?;
        }
        let mut conn = SqliteConnection::establish(path)
            .map_err(|e| format!("failed to open sqlite db '{path}': {e}"))?;
        conn.batch_execute("PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 5000;")
            .map_err(|e| format!("failed to configure sqlite db '{path}': {e}"))?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    /// 锁住并访问底层连接。锁中毒(某处 panic)视为致命错误。
    pub fn lock(&self) -> MutexGuard<'_, SqliteConnection> {
        self.0.lock().expect("db connection lock poisoned")
    }
}

/// Yield Tokio async-worker capacity while executing synchronous store operations.
pub(crate) fn blocking<T>(operation: impl FnOnce() -> T) -> T {
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(operation)
    } else {
        operation()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/storage/db.rs"]
mod tests;
