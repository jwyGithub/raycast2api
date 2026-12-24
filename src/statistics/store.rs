//! Independent, append-per-attempt statistics; request-log retention never deletes these rows.
use diesel::{
    connection::SimpleConnection,
    dsl::sql,
    prelude::*,
    sql_types::{Bool, Text},
};
use serde_json::Value;

use super::{
    CallContext,
    wire::{ListParams, Statistic},
};
use crate::{
    core::page::Page,
    geo::Region,
    key::{Accounting, ApiKeyStore},
    storage::{db::Db, schema::statistics as s},
    util::unix_secs,
};

pub(super) struct Terminal {
    pub(super) status: String,
    pub(super) error: Option<String>,
    pub(super) usage: Option<Value>,
    pub(super) http_status: Option<i32>,
    pub(super) amounts: Option<(i64, i64)>,
}

// A reservation has no start time until an upstream attempt is about to run.
const RESERVED_START: i64 = 0;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS statistics (
    id TEXT PRIMARY KEY NOT NULL, request_id TEXT NOT NULL,
    api_key TEXT, api_key_masked TEXT, requested_at INTEGER NOT NULL,
    started_at INTEGER NOT NULL, finished_at INTEGER, request_ip TEXT,
    account_email TEXT NOT NULL, requested_model TEXT NOT NULL,
    upstream_provider TEXT NOT NULL, upstream_model TEXT NOT NULL,
    requested_effort TEXT, requested_thinking_json TEXT, upstream_effort TEXT,
    call_type TEXT NOT NULL CHECK(call_type IN ('inference', 'compact', 'title')),
    status TEXT NOT NULL CHECK(status IN ('in_progress', 'completed', 'failed', 'cancelled', 'interrupted')),
    http_status INTEGER, error_message TEXT, usage_json TEXT,
    upstream_locale TEXT, upstream_timezone TEXT, client_session TEXT
);
CREATE INDEX IF NOT EXISTS idx_statistics_requested_at ON statistics(requested_at, id);
CREATE INDEX IF NOT EXISTS idx_statistics_started_at ON statistics(started_at, id);
CREATE INDEX IF NOT EXISTS idx_statistics_request_id ON statistics(request_id);
CREATE INDEX IF NOT EXISTS idx_statistics_account ON statistics(account_email, requested_at);
CREATE INDEX IF NOT EXISTS idx_statistics_model ON statistics(requested_model, requested_at);
CREATE INDEX IF NOT EXISTS idx_statistics_upstream_model ON statistics(upstream_model, requested_at);
CREATE INDEX IF NOT EXISTS idx_statistics_key ON statistics(api_key, requested_at);
CREATE INDEX IF NOT EXISTS idx_statistics_session ON statistics(client_session, requested_at);
";

pub struct StatisticsStore {
    db: Db,
}

impl StatisticsStore {
    pub fn new(db: Db) -> Self {
        crate::storage::db::blocking(|| {
            db.lock().immediate_transaction(|conn| {
                // 旧库先补列、再重建约束,最后跑 SCHEMA(建缺失表 + 补回重建
                // 时随旧表一起消失的全部索引);新库两步全跳过,直接走 SCHEMA。
                let table_exists = diesel::select(sql::<Bool>(
                    "EXISTS (SELECT 1 FROM sqlite_master WHERE type='table' AND name='statistics')",
                ))
                .get_result::<bool>(conn)?;
                if table_exists {
                    for column in ["upstream_locale", "upstream_timezone", "client_session"] {
                        let exists = diesel::select(
                            sql::<Bool>(
                                "EXISTS (SELECT 1 FROM pragma_table_info('statistics') WHERE name = ",
                            )
                            .bind::<Text, _>(column)
                            .sql(")"),
                        )
                        .get_result::<bool>(conn)?;
                        if !exists {
                            conn.batch_execute(&format!(
                                "ALTER TABLE statistics ADD COLUMN {column} TEXT"
                            ))?;
                        }
                    }
                    // call_type 的 CHECK 约束随枚举扩展(2026-12-23 增加 'title'):
                    // SQLite 无法原地改约束,检测旧表 SQL 后做整表重建。列名显式
                    // 写两侧,防止未来加列时位置错位静默串列;检测串用
                    // "'title')" 匹配 CHECK 定义,避免被普通列名(如 title_text)
                    // 误命中。一次性,行数与统计保留策略一致(无过期),大库上
                    // 耗时与表大小成正比。
                    let schema_sql: String = diesel::select(sql::<Text>(
                        "(SELECT sql FROM sqlite_master WHERE type='table' AND name='statistics')",
                    ))
                    .first::<String>(conn)?;
                    if !schema_sql.contains("'title')") {
                        crate::trace_info!(
                            "statistics",
                            "rebuilding statistics table for call_type 'title' constraint (one-time migration)"
                        );
                        conn.batch_execute(
                            "DROP TABLE IF EXISTS statistics_migration;
                             CREATE TABLE statistics_migration (
                                id TEXT PRIMARY KEY NOT NULL, request_id TEXT NOT NULL,
                                api_key TEXT, api_key_masked TEXT, requested_at INTEGER NOT NULL,
                                started_at INTEGER NOT NULL, finished_at INTEGER, request_ip TEXT,
                                account_email TEXT NOT NULL, requested_model TEXT NOT NULL,
                                upstream_provider TEXT NOT NULL, upstream_model TEXT NOT NULL,
                                requested_effort TEXT, requested_thinking_json TEXT, upstream_effort TEXT,
                                call_type TEXT NOT NULL CHECK(call_type IN ('inference', 'compact', 'title')),
                                status TEXT NOT NULL CHECK(status IN ('in_progress', 'completed', 'failed', 'cancelled', 'interrupted')),
                                http_status INTEGER, error_message TEXT, usage_json TEXT,
                                upstream_locale TEXT, upstream_timezone TEXT, client_session TEXT
                             );
                             INSERT INTO statistics_migration
                                (id, request_id, api_key, api_key_masked, requested_at, started_at,
                                 finished_at, request_ip, account_email, requested_model,
                                 upstream_provider, upstream_model, requested_effort,
                                 requested_thinking_json, upstream_effort, call_type, status,
                                 http_status, error_message, usage_json, upstream_locale,
                                 upstream_timezone, client_session)
                             SELECT id, request_id, api_key, api_key_masked, requested_at, started_at,
                                 finished_at, request_ip, account_email, requested_model,
                                 upstream_provider, upstream_model, requested_effort,
                                 requested_thinking_json, upstream_effort, call_type, status,
                                 http_status, error_message, usage_json, upstream_locale,
                                 upstream_timezone, client_session
                             FROM statistics;
                             DROP TABLE statistics;
                             ALTER TABLE statistics_migration RENAME TO statistics;",
                        )?;
                    }
                }
                conn.batch_execute(SCHEMA)?;
                Ok::<(), diesel::result::Error>(())
            })
        })
        .expect("failed to initialize statistics schema");
        Self { db }
    }

    pub(crate) fn start(
        &self,
        id: &str,
        call: &CallContext,
        email: Option<&str>,
    ) -> Result<(), String> {
        crate::storage::db::blocking(|| {
            let region = call.upstream_region.as_ref();
            diesel::insert_into(s::table)
                .values((
                    s::id.eq(id),
                    s::request_id.eq(&call.request.request_id),
                    s::api_key.eq(&call.request.api_key),
                    s::api_key_masked.eq(&call.request.api_key_masked),
                    s::requested_at.eq(call.request.requested_at),
                    s::started_at.eq(email.map_or(RESERVED_START, |_| unix_secs() as i64)),
                    s::request_ip.eq(&call.request.request_ip),
                    s::account_email.eq(email.unwrap_or_default()),
                    s::requested_model.eq(&call.requested_model),
                    s::upstream_provider.eq(&call.upstream_provider),
                    s::upstream_model.eq(&call.upstream_model),
                    s::requested_effort.eq(&call.requested_effort),
                    s::requested_thinking_json.eq(&call.requested_thinking_json),
                    s::upstream_effort.eq(&call.upstream_effort),
                    s::upstream_locale.eq(region.map(|region| region.locale.as_str())),
                    s::client_session.eq(&call.request.client_session),
                    s::upstream_timezone.eq(region.map(|region| region.timezone.as_str())),
                    s::call_type.eq(call.call_type.as_str()),
                    s::status.eq("in_progress"),
                ))
                .execute(&mut *self.db.lock())
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
    }

    pub(super) fn finish(
        &self,
        id: &str,
        terminal: &Terminal,
        settlement: Option<(&Accounting, (i64, i64))>,
    ) -> Result<usize, String> {
        crate::storage::db::blocking(|| {
            let usage = terminal.usage.as_ref().map(serde_json::Value::to_string);
            let mut conn = self.db.lock();
            let (updated, totals) = conn
                .transaction::<_, diesel::result::Error, _>(|conn| {
                    let updated =
                        diesel::update(s::table.find(id).filter(s::finished_at.is_null()))
                            .set((
                                s::status.eq(&terminal.status),
                                s::finished_at.eq(unix_secs() as i64),
                                s::http_status.eq(terminal.http_status),
                                s::error_message.eq(terminal.error.as_deref()),
                                s::usage_json.eq(usage),
                            ))
                            .execute(conn)?;
                    let totals = match settlement {
                        Some((key, (credits, cost))) if updated != 0 => {
                            ApiKeyStore::add_usage(conn, &key.id, credits, cost)?
                        }
                        _ => None,
                    };
                    Ok((updated, totals))
                })
                .map_err(|e| e.to_string())?;
            if let (Some((key, _)), Some(totals)) = (settlement, totals) {
                key.store.publish_usage(&key.id, totals);
            }
            Ok(updated)
        })
    }

    pub(super) fn bind_account(
        &self,
        id: &str,
        email: &str,
        region: Option<&Region>,
    ) -> QueryResult<()> {
        crate::storage::db::blocking(|| {
            let updated =
                diesel::update(s::table.find(id).filter(s::started_at.eq(RESERVED_START)))
                    .set((
                        s::account_email.eq(email),
                        s::started_at.eq(unix_secs() as i64),
                        s::upstream_locale.eq(region.map(|region| region.locale.as_str())),
                        s::upstream_timezone.eq(region.map(|region| region.timezone.as_str())),
                    ))
                    .execute(&mut *self.db.lock())?;
            if updated == 0 {
                return Err(diesel::result::Error::NotFound);
            }
            Ok(())
        })
    }

    pub(super) fn discard_reservation(&self, id: &str) -> QueryResult<usize> {
        crate::storage::db::blocking(|| {
            diesel::delete(s::table.find(id).filter(s::started_at.eq(RESERVED_START)))
                .execute(&mut *self.db.lock())
        })
    }

    /// Called once during startup, before serving traffic after an unclean shutdown.
    pub fn interrupt_unfinished(&self) -> Result<usize, String> {
        crate::storage::db::blocking(|| {
            let mut conn = self.db.lock();
            diesel::delete(
                s::table
                    .filter(s::started_at.eq(RESERVED_START))
                    .filter(s::finished_at.is_null()),
            )
            .execute(&mut *conn)
            .map_err(|e| e.to_string())?;
            diesel::update(s::table.filter(s::finished_at.is_null()))
                .set((
                    s::status.eq("interrupted"),
                    s::finished_at.eq(unix_secs() as i64),
                    s::error_message.eq("gateway restarted before this attempt finished"),
                ))
                .execute(&mut *conn)
                .map_err(|e| e.to_string())
        })
    }

    pub fn detail(&self, id: &str) -> Result<Option<Statistic>, String> {
        crate::storage::db::blocking(|| {
            s::table
                .find(id)
                .filter(s::started_at.ne(RESERVED_START))
                .select(Statistic::as_select())
                .first(&mut *self.db.read())
                .optional()
                .map_err(|e| e.to_string())
        })
    }

    pub fn list(&self, params: &ListParams) -> Result<Page<Statistic>, String> {
        let (page, size) = params.pagination()?;
        crate::storage::db::blocking(|| {
            let filtered = || {
                let mut query = s::table
                    .filter(s::started_at.ne(RESERVED_START))
                    .into_boxed::<diesel::sqlite::Sqlite>();
                if let Some(from) = params.requested_at_from {
                    query = query.filter(s::requested_at.ge(from));
                }
                if let Some(to) = params.requested_at_to {
                    query = query.filter(s::requested_at.le(to));
                }
                if let Some(v) = &params.request_id {
                    query = query.filter(s::request_id.eq(v));
                }
                if let Some(v) = &params.account_email {
                    query = query.filter(s::account_email.eq(v));
                }
                if let Some(v) = &params.requested_model {
                    query = query.filter(s::requested_model.eq(v));
                }
                if let Some(v) = &params.upstream_model {
                    query = query.filter(s::upstream_model.eq(v));
                }
                if let Some(v) = &params.api_key {
                    query = query.filter(s::api_key.eq(v));
                }
                if let Some(v) = &params.call_type {
                    query = query.filter(s::call_type.eq(v));
                }
                if let Some(v) = &params.status {
                    query = query.filter(s::status.eq(v));
                }
                if let Some(v) = &params.client_session {
                    query = query.filter(s::client_session.eq(v));
                }
                query
            };
            let mut conn = self.db.read();
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                let total = filtered().count().get_result::<i64>(conn)?;
                let items = filtered()
                    .order((s::started_at.desc(), s::id.desc()))
                    .limit(i64::from(size))
                    .offset(i64::from(page - 1) * i64::from(size))
                    .select(Statistic::as_select())
                    .load(conn)?;
                Ok(Page::new(items, total as u64, page, size))
            })
            .map_err(|e| e.to_string())
        })
    }
}
