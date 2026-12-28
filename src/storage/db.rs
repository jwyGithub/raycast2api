//! 共享 SQLite 基础设施:连接管理,不含任何业务表知识。
//!
//! 各业务模块(如 `account`)的 store 持有一个 [`Db`],自己执行各自的
//! `CREATE TABLE IF NOT EXISTS`。新增使用方不需要改动本文件。

use super::constants::{SQLITE_BUSY_TIMEOUT_MS, SQLITE_WAL_AUTOCHECKPOINT_PAGES};

use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::sqlite::SqliteConnection;
use std::sync::{Arc, Mutex, MutexGuard};

/// 文件库的管理查询使用独立只读连接。写事务仍在同一连接串行执行。
#[derive(Clone)]
pub struct Db {
    writer: Arc<Mutex<SqliteConnection>>,
    reader: Arc<Mutex<SqliteConnection>>,
}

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
        // 大正文连续写入时，缩小单次自动检查点的工作量。
        conn.batch_execute(&format!(
            "PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = {SQLITE_BUSY_TIMEOUT_MS};
             PRAGMA wal_autocheckpoint = {SQLITE_WAL_AUTOCHECKPOINT_PAGES};"
        ))
        .map_err(|e| format!("failed to configure sqlite db '{path}': {e}"))?;
        let writer = Arc::new(Mutex::new(conn));
        let reader = if path.is_empty()
            || path == ":memory:"
            || path.starts_with("file::memory:")
            || path.contains("mode=memory")
        {
            writer.clone()
        } else {
            let mut reader = SqliteConnection::establish(path)
                .map_err(|e| format!("failed to open sqlite reader '{path}': {e}"))?;
            reader
                .batch_execute(&format!(
                    "PRAGMA query_only = ON; PRAGMA busy_timeout = {SQLITE_BUSY_TIMEOUT_MS};"
                ))
                .map_err(|e| format!("failed to configure sqlite reader '{path}': {e}"))?;
            Arc::new(Mutex::new(reader))
        };
        Ok(Self { writer, reader })
    }

    /// 锁住并访问底层连接。锁中毒(某处 panic)视为致命错误。
    pub fn lock(&self) -> MutexGuard<'_, SqliteConnection> {
        Self::acquire(&self.writer, "writer")
    }

    pub(crate) fn read(&self) -> MutexGuard<'_, SqliteConnection> {
        Self::acquire(&self.reader, "reader")
    }

    fn acquire<'a>(
        connection: &'a Mutex<SqliteConnection>,
        role: &str,
    ) -> MutexGuard<'a, SqliteConnection> {
        let started = std::time::Instant::now();
        let guard = connection.lock().expect("db connection lock poisoned");
        let wait = started.elapsed();
        if wait.as_millis() >= 1 {
            crate::trace_debug!("db", "connection={} wait_us={}", role, wait.as_micros());
        }
        guard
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
