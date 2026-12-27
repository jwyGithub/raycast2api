//! 控制台保存的设置值的存储:`settings` 表的读写。
//!
//! 一行是一项配置(配置项 key → 保存的文本)。没有行表示这一项使用
//! 内置的默认值。

use std::collections::BTreeMap;

use diesel::{connection::SimpleConnection, prelude::*};

use crate::config::RuntimeConfigHandle;
use crate::error::GatewayError;
use crate::storage::{
    db::{Db, blocking},
    schema::settings as t,
};
use crate::util::unix_secs;

use super::{Update, Value, apply, items};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL,
    updated_at INTEGER NOT NULL
)";

#[derive(Clone, Queryable, Selectable, Identifiable, Insertable)]
#[diesel(primary_key(key))]
#[diesel(table_name = t, check_for_backend(diesel::sqlite::Sqlite))]
struct Row {
    key: String,
    value: String,
    updated_at: i64,
}

pub struct SettingsStore {
    db: Db,
}

impl SettingsStore {
    /// Create the table if it does not exist yet.
    pub fn new(db: Db) -> Result<Self, String> {
        blocking(|| {
            let mut conn = db.lock();
            conn.batch_execute(SCHEMA)
        })
        .map_err(|error| format!("failed to initialize the settings table: {error}"))?;
        Ok(Self { db })
    }

    /// Every saved value.
    pub fn overrides(&self) -> Result<BTreeMap<String, String>, GatewayError> {
        blocking(|| {
            let mut conn = self.db.lock();
            load(&mut conn).map_err(db_error)
        })
    }

    /// Validate and save the changes, then publish the result.
    ///
    /// A value with nothing filled in clears the item (refused for required
    /// items). `delete` removes items that may be deleted, and `add` names
    /// the keys in `values` that are new; a save that would overwrite an
    /// existing "new" rule is refused. Nothing is written and nothing is
    /// published unless every change is valid and `check` accepts the
    /// resulting configuration. The database lock is held from the first read
    /// until after the publish, so two concurrent saves cannot interleave.
    pub fn update(
        &self,
        changes: Update,
        target: &RuntimeConfigHandle,
        check: impl FnOnce(&crate::config::RuntimeConfig) -> Result<(), GatewayError>,
    ) -> Result<(), GatewayError> {
        blocking(|| {
            let mut conn = self.db.lock();
            let mut next = load(&mut conn).map_err(db_error)?;
            let now = unix_secs() as i64;
            let mut writes = Vec::new();

            for key in &changes.delete {
                if !items::is_deletable(key) {
                    return Err(items::cannot_delete(key));
                }
                if next.remove(key).is_some() {
                    writes.push(Row {
                        key: key.clone(),
                        value: String::new(),
                        updated_at: now,
                    });
                }
            }
            // 新增的配置项只能属于可以追加的分组,并且不能与已有的配置项同名。
            for key in &changes.add {
                if !items::is_dynamic(key) {
                    return Err(items::not_addable(key));
                }
                if next.contains_key(key) {
                    return Err(bad(format!("{key} 已存在，请刷新页面后重试。")));
                }
            }

            for (key, value) in changes.values {
                // 文本首尾的空白对一个输入框的配置项没有意义,去掉后为空表示清除
                // 这一项;规则替换是请求体里的内容,原样保存。
                let value = match value {
                    Value::Text(text) => Value::Text(text.trim().to_owned()),
                    pair => pair,
                };
                // 值为空表示清除这一项;必填的配置项不能清除,不论它是否保存过。
                let stored = if value.is_empty() {
                    items::check_clear(&key)?;
                    if next.remove(&key).is_some() {
                        writes.push(Row {
                            key,
                            value: String::new(),
                            updated_at: now,
                        });
                    }
                    continue;
                } else {
                    let stored = items::encode(&key, &value)?;
                    next.insert(key.clone(), stored.clone());
                    stored
                };
                writes.push(Row {
                    key,
                    value: stored,
                    updated_at: now,
                });
            }
            // 新增的规则必须有内容,否则这次"新增"什么也不会保存。
            for key in &changes.add {
                if !next.contains_key(key) {
                    return Err(bad(format!("{key} 还没有填写内容。")));
                }
            }

            let config = apply(&target.get(), &next)?;
            check(&config)?;
            conn.immediate_transaction(|conn| {
                for row in &writes {
                    diesel::delete(t::table.find(&row.key)).execute(conn)?;
                    if !row.value.is_empty() {
                        diesel::insert_into(t::table).values(row).execute(conn)?;
                    }
                }
                Ok(())
            })
            .map_err(db_error)?;
            target.replace(config);
            Ok(())
        })
    }
}

fn load(conn: &mut SqliteConnection) -> QueryResult<BTreeMap<String, String>> {
    let rows = t::table.select(Row::as_select()).load(conn)?;
    Ok(rows.into_iter().map(|row| (row.key, row.value)).collect())
}

fn bad(message: impl Into<String>) -> GatewayError {
    GatewayError::BadRequest(message.into())
}

fn db_error(error: diesel::result::Error) -> GatewayError {
    crate::trace_error!("settings", "settings storage failed: {}", error);
    GatewayError::Internal("无法读写设置。".into())
}

#[cfg(test)]
#[path = "../../tests/unit/settings/store.rs"]
mod tests;
