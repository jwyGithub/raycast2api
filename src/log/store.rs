//! 请求日志存储:request_logs 表的写入、查询与过期清理。
pub use super::constants::RETENTION_SECS;
use super::constants::{CLEANUP_BATCH_SIZE, INLINE_LIMIT};

use crate::{
    core::page::Page,
    filter::FilterHit,
    log::wire::{LogDetail, LogEntry},
    storage::{db::Db, schema::request_logs},
    util::unix_secs,
};
use axum::http::HeaderMap;
use diesel::{
    connection::SimpleConnection,
    dsl::sql,
    prelude::*,
    sql_types::{BigInt, Bool, Nullable, Text},
};

use super::{
    context::{body_to_value, headers_to_text},
    queue::WriteQueue,
};

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS request_logs (
    id INTEGER PRIMARY KEY AUTOINCREMENT, request_id TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL,
    method TEXT, path TEXT, model TEXT, upstream_model TEXT, effort TEXT,
    inbound_headers TEXT, inbound_json TEXT, upstream_headers TEXT, upstream_json TEXT,
    response_headers TEXT, response_text TEXT, filter_hits TEXT
); CREATE INDEX IF NOT EXISTS idx_request_logs_created ON request_logs(created_at);
CREATE TABLE IF NOT EXISTS request_log_bodies (
    request_id TEXT NOT NULL, part TEXT NOT NULL, bytes INTEGER NOT NULL, body TEXT NOT NULL,
    PRIMARY KEY (request_id, part)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS request_logs_delete_bodies AFTER DELETE ON request_logs
BEGIN
    DELETE FROM request_log_bodies WHERE request_id = OLD.request_id;
END;
CREATE TRIGGER IF NOT EXISTS request_logs_replace_upstream AFTER UPDATE OF upstream_json ON request_logs
WHEN OLD.upstream_json IS NULL AND NEW.upstream_json IS NOT NULL
BEGIN
    DELETE FROM request_log_bodies WHERE request_id = OLD.request_id AND part = 'upstream';
END;";

/// 大正文单独写入，后续响应头和响应内容更新只重写主行。
fn write_body(
    conn: &mut SqliteConnection,
    id: &str,
    part: &str,
    body: Option<&str>,
    write_row: impl FnOnce(&mut SqliteConnection, Option<&str>) -> QueryResult<usize>,
) -> QueryResult<usize> {
    let Some(large) = body.filter(|text| text.len() > INLINE_LIMIT) else {
        return write_row(conn, body);
    };
    conn.immediate_transaction(|conn| {
        let written = write_row(conn, None)?;
        if written != 0 {
            diesel::sql_query("INSERT OR REPLACE INTO request_log_bodies (request_id, part, bytes, body) VALUES (?, ?, ?, ?)")
                .bind::<Text,_>(id).bind::<Text,_>(part)
                .bind::<BigInt,_>(large.len() as i64).bind::<Text,_>(large)
                .execute(conn)?;
        }
        Ok(written)
    })
}

/// 生图工作台使用顶层 `effort`，其余推理接口使用各自的请求字段。
fn request_effort<'a>(path: &str, body: &'a serde_json::Value) -> Option<&'a str> {
    if path == "/v1/images/workbench/generations" {
        return body.get("effort").and_then(|e| e.as_str());
    }
    body.get("reasoning_effort")
        .or_else(|| body.pointer("/output_config/effort"))
        .or_else(|| body.pointer("/reasoning/effort"))
        .and_then(|e| e.as_str())
}

// 标题日志按需关联主请求，避免重复保存入站凭证和大正文，也能读取已有标题行。
const TITLE_CLIENT: &str = "client.request_id = CASE
    WHEN substr(request_logs.request_id, -6) = '-title'
    THEN substr(request_logs.request_id, 1, length(request_logs.request_id) - 6) END";
const INBOUND_BYTES: &str = "coalesce(
    length(CAST(coalesce(request_logs.inbound_json, client.inbound_json) AS BLOB)),
    (SELECT bytes FROM request_log_bodies
     WHERE request_id = coalesce(client.request_id, request_logs.request_id) AND part = 'inbound'))";
const INBOUND_JSON: &str = "coalesce(request_logs.inbound_json, client.inbound_json,
    (SELECT body FROM request_log_bodies
     WHERE request_id = coalesce(client.request_id, request_logs.request_id) AND part = 'inbound'))";
// 主请求的 effort 可能已拼上其上游强度，标题请求未发送该参数。
const LOG_EFFORT: &str = "coalesce(request_logs.effort,
    nullif(substr(client.effort, 1, instr(client.effort || '(', '(') - 1), '-') || '(-)')";

#[derive(Queryable, Selectable)]
#[diesel(table_name = request_logs)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
struct StoredLog {
    request_id: String,
    created_at: i64,
    method: Option<String>,
    path: Option<String>,
    model: Option<String>,
    upstream_model: Option<String>,
    #[diesel(select_expression_type = diesel::expression::SqlLiteral<Nullable<Text>>)]
    #[diesel(select_expression = sql::<Nullable<Text>>(LOG_EFFORT))]
    effort: Option<String>,
    #[diesel(select_expression_type = diesel::expression::SqlLiteral<Nullable<Text>>)]
    #[diesel(select_expression = sql::<Nullable<Text>>("coalesce(request_logs.inbound_headers, client.inbound_headers)"))]
    inbound_headers: Option<String>,
    #[diesel(select_expression_type = diesel::expression::SqlLiteral<Nullable<Text>>)]
    #[diesel(select_expression = sql::<Nullable<Text>>(INBOUND_JSON))]
    inbound_json: Option<String>,
    upstream_headers: Option<String>,
    #[diesel(select_expression_type = diesel::expression::SqlLiteral<Nullable<Text>>)]
    #[diesel(select_expression = sql::<Nullable<Text>>("coalesce(request_logs.upstream_json, (SELECT body FROM request_log_bodies WHERE request_id = request_logs.request_id AND part = 'upstream'))"))]
    upstream_json: Option<String>,
    filter_hits: Option<String>,
    response_headers: Option<String>,
    response_text: Option<String>,
}
#[derive(Insertable)]
#[diesel(table_name = request_logs)]
struct NewLog<'a> {
    request_id: &'a str,
    created_at: i64,
    method: Option<&'a str>,
    path: Option<&'a str>,
    model: Option<&'a str>,
    effort: Option<&'a str>,
    inbound_headers: Option<&'a str>,
    inbound_json: Option<&'a str>,
}
fn parse_hits(json: Option<String>) -> Vec<FilterHit> {
    json.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

impl StoredLog {
    fn detail(self) -> LogDetail {
        LogDetail {
            request_id: self.request_id,
            created_at: self.created_at,
            method: self.method,
            path: self.path,
            model: self.model,
            upstream_model: self.upstream_model,
            effort: self.effort,
            inbound_headers: self.inbound_headers,
            inbound_json: self.inbound_json,
            upstream_headers: self.upstream_headers,
            upstream_json: self.upstream_json,
            filter_hits: parse_hits(self.filter_hits),
            response_headers: self.response_headers,
            response_text: self.response_text,
        }
    }
}
pub struct RequestLogStore {
    db: Db,
    queue: WriteQueue,
}
impl RequestLogStore {
    pub fn new(db: Db) -> Self {
        crate::storage::db::blocking(|| {
            let migration = db.lock().immediate_transaction(|conn| {
                conn.batch_execute(SCHEMA)?;
                for column in [
                    "model",
                    "upstream_model",
                    "effort",
                    "inbound_headers",
                    "upstream_headers",
                    "filter_hits",
                    "response_headers",
                ] {
                    let exists = diesel::select(
                        sql::<Bool>(
                            "EXISTS (SELECT 1 FROM pragma_table_info('request_logs') WHERE name = ",
                        )
                        .bind::<Text, _>(column)
                        .sql(")"),
                    )
                    .get_result::<bool>(conn)?;
                    if !exists {
                        conn.batch_execute(&format!(
                            "ALTER TABLE request_logs ADD COLUMN {column} TEXT"
                        ))?;
                    }
                }
                // 旧版把标题请求的 source 写进了路径，只修复仍能关联到主请求的记录。
                conn.batch_execute(
                    "CREATE INDEX IF NOT EXISTS idx_request_logs_filter_hits ON request_logs(created_at)
                     WHERE filter_hits IS NOT NULL;
                     UPDATE request_logs AS title SET path = client.path, model = client.model
                     FROM request_logs AS client
                     WHERE title.path = 'ai_chat_title' AND title.model IS NULL
                       AND title.request_id = client.request_id || '-title'
                       AND client.path IS NOT NULL AND client.model IS NOT NULL",
                )?;
                Ok::<_, diesel::result::Error>(())
            });
            if let Err(e) = migration {
                crate::trace_error!("log-store", "request log schema: {}", e);
            }
            let store = Self {
                queue: WriteQueue::new(db.clone()),
                db,
            };
            store.cleanup_expired();
            store
        })
    }
    /// 等待已提交的写入，报告本次运行期间累计的写入失败数。
    pub fn flush(&self) -> Result<(), String> {
        match self.queue.flush() {
            0 => Ok(()),
            n => Err(format!("{n} request log writes failed since startup")),
        }
    }
    pub fn count(&self) -> Result<u64, String> {
        self.queue.flush();
        crate::storage::db::blocking(|| {
            let mut c = self.db.read();
            request_logs::table
                .count()
                .get_result::<i64>(&mut *c)
                .map(|n| n as u64)
                .map_err(|e| e.to_string())
        })
    }
    pub fn insert_request(&self, id: &str, method: &str, path: &str, body: &serde_json::Value) {
        self.insert_inbound(id, method, path, None, Some(body));
    }
    pub fn insert_request_without_body(&self, id: &str, method: &str, path: &str) {
        self.insert_inbound(id, method, path, None, None);
    }
    pub(crate) fn insert_title(&self, id: &str, client_id: &str, model: &str) {
        let created_at = unix_secs() as i64;
        let bytes = client_id.len() + model.len();
        let client_id = client_id.to_owned();
        let model = model.to_owned();
        // 入站行已先入队。只取客户端路径，不复制请求头和正文，也不阻塞后台任务等待读库。
        self.queue.submit(id, "title", bytes, move |conn, id| {
            diesel::sql_query(
                "INSERT INTO request_logs (request_id, created_at, method, path, model)
                 VALUES (?, ?, 'POST', (SELECT path FROM request_logs WHERE request_id = ?), ?)
                 ON CONFLICT(request_id) DO NOTHING",
            )
            .bind::<Text, _>(id)
            .bind::<BigInt, _>(created_at)
            .bind::<Text, _>(client_id)
            .bind::<Text, _>(model)
            .execute(conn)
        });
    }
    pub(crate) fn insert_inbound(
        &self,
        id: &str,
        method: &str,
        path: &str,
        headers: Option<&HeaderMap>,
        body: Option<&serde_json::Value>,
    ) {
        let created_at = unix_secs() as i64;
        let headers = headers.map(headers_to_text);
        let model = body
            .and_then(|body| body.get("model"))
            .and_then(|m| m.as_str())
            .map(str::to_owned);
        let effort = body
            .and_then(|body| request_effort(path, body))
            .map(str::to_owned);
        let json = body.and_then(|value| serde_json::to_string_pretty(value).ok());
        let bytes = method.len()
            + path.len()
            + [&headers, &model, &effort, &json]
                .into_iter()
                .flatten()
                .map(String::capacity)
                .sum::<usize>();
        let method = method.to_owned();
        let path = path.to_owned();
        self.queue.submit(id, "inbound", bytes, move |conn, id| {
            write_body(conn, id, "inbound", json.as_deref(), |conn, inline| {
                diesel::insert_into(request_logs::table)
                    .values(NewLog {
                        request_id: id,
                        created_at,
                        method: Some(&method),
                        path: Some(&path),
                        model: model.as_deref(),
                        effort: effort.as_deref(),
                        inbound_headers: headers.as_deref(),
                        inbound_json: inline,
                    })
                    .on_conflict(request_logs::request_id)
                    .do_nothing()
                    .execute(conn)
            })
        });
    }
    pub fn update_upstream(&self, id: &str, body: &serde_json::Value) {
        self.write_upstream(id, body, None, &[]);
    }

    /// 保存调用方提供的上游请求头和 JSON 正文。
    pub fn update_upstream_with_headers(
        &self,
        id: &str,
        body: &serde_json::Value,
        headers: &HeaderMap,
    ) {
        self.write_upstream(id, body, Some(headers), &[]);
    }
    pub(crate) fn record_upstream_request(
        &self,
        id: &str,
        request: &reqwest::Request,
        hits: &[FilterHit],
    ) {
        let body = request
            .body()
            .and_then(reqwest::Body::as_bytes)
            .unwrap_or_default();
        self.write_upstream(id, &body_to_value(body), Some(request.headers()), hits);
    }
    fn write_upstream(
        &self,
        id: &str,
        body: &serde_json::Value,
        headers: Option<&HeaderMap>,
        hits: &[FilterHit],
    ) {
        let filter_hits = (!hits.is_empty())
            .then(|| serde_json::to_string(hits).expect("filter metadata is JSON"));
        let headers = headers.map(headers_to_text);
        let upstream_model = body
            .get("model")
            .and_then(|model| model.as_str())
            .map(str::to_owned);
        let upstream_effort = body
            .get("reasoning_effort")
            .and_then(|e| e.as_str())
            .map(str::to_owned);
        let body = serde_json::to_string_pretty(body).unwrap_or_default();
        let bytes = body.capacity()
            + [&headers, &upstream_model, &upstream_effort, &filter_hits]
                .into_iter()
                .flatten()
                .map(String::capacity)
                .sum::<usize>();
        self.queue.submit(id, "upstream", bytes, move |conn, id| {
            // effort 列形如 "请求(上游)";重试会多次调用,所以只取 '(' 之前的请求侧再重拼。
            let (stored, sent): (Option<String>, bool) = request_logs::table
                .filter(request_logs::request_id.eq(id))
                .select((
                    request_logs::effort,
                    request_logs::upstream_headers.is_not_null(),
                ))
                .first(conn)
                .optional()?
                .unwrap_or_default();
            if headers.is_none() && sent {
                return Ok(0);
            }
            let requested = stored
                .as_deref()
                .and_then(|e| e.split('(').next())
                .filter(|e| !e.is_empty() && *e != "-");
            let effort = (requested.is_some() || upstream_effort.is_some()).then(|| {
                format!(
                    "{}({})",
                    requested.unwrap_or("-"),
                    upstream_effort.as_deref().unwrap_or("-")
                )
            });
            write_body(conn, id, "upstream", Some(&body), |conn, inline| {
                diesel::update(request_logs::table.filter(request_logs::request_id.eq(id)))
                    .set((
                        request_logs::upstream_json.eq(inline),
                        request_logs::filter_hits.eq(filter_hits),
                        request_logs::upstream_model.eq(upstream_model),
                        request_logs::effort.eq(effort),
                        // 新一轮尝试只覆盖请求侧;响应侧保留到新响应真正到达时才被
                        // 覆盖,这样重试失败时仍能看到上一轮的响应。
                        headers.map(|headers| request_logs::upstream_headers.eq(Some(headers))),
                    ))
                    .execute(conn)
            })
        });
    }
    pub(crate) fn record_response_headers(&self, id: &str, headers: &HeaderMap) {
        let headers = headers_to_text(headers);
        self.queue.submit(
            id,
            "response headers",
            headers.capacity(),
            move |conn, id| {
                diesel::update(request_logs::table.filter(request_logs::request_id.eq(id)))
                    .set(request_logs::response_headers.eq(Some(headers)))
                    .execute(conn)
            },
        );
    }
    pub fn update_response(&self, id: &str, body: &str) {
        let body = body.to_owned();
        self.queue
            .submit(id, "response", body.capacity(), move |conn, id| {
                diesel::update(request_logs::table.filter(request_logs::request_id.eq(id)))
                    .set(request_logs::response_text.eq(Some(body)))
                    .execute(conn)
            });
    }
    pub fn list(
        &self,
        (page, page_size): (u32, u32),
        created_at: Option<i64>,
        request_id: Option<&str>,
    ) -> Result<Page<LogEntry>, String> {
        crate::storage::db::blocking(|| {
            if page == 0 || page_size == 0 {
                return Err("page and page_size must be positive".into());
            }
            self.queue.flush();
            let client = diesel::alias!(crate::storage::schema::request_logs as client);
            let mut query = request_logs::table
                .left_join(client.on(sql::<Bool>(TITLE_CLIENT)))
                .into_boxed::<diesel::sqlite::Sqlite>();
            let mut count_query = request_logs::table.into_boxed::<diesel::sqlite::Sqlite>();
            if let Some(created_at) = created_at {
                query = query.filter(request_logs::created_at.eq(created_at));
                count_query = count_query.filter(request_logs::created_at.eq(created_at));
            }
            if let Some(request_id) = request_id.filter(|id| !id.trim().is_empty()) {
                query = query.filter(request_logs::request_id.eq(request_id));
                count_query = count_query.filter(request_logs::request_id.eq(request_id));
            }
            let (total, items) = self
                .db
                .read()
                .transaction::<_, diesel::result::Error, _>(|c| {
                    let total = count_query.count().get_result::<i64>(c)? as u64;
                    let items = query
                        .order(request_logs::id.desc())
                        .limit(i64::from(page_size))
                        .offset(i64::from(page - 1) * i64::from(page_size))
                        .select((
                            request_logs::id,
                            request_logs::request_id,
                            request_logs::created_at,
                            request_logs::method,
                            request_logs::path,
                            request_logs::model,
                            request_logs::upstream_model,
                            sql::<Nullable<Text>>(LOG_EFFORT),
                            request_logs::filter_hits,
                            sql::<Nullable<BigInt>>(INBOUND_BYTES),
                            sql::<Nullable<BigInt>>("coalesce(length(CAST(request_logs.upstream_json AS BLOB)), (SELECT bytes FROM request_log_bodies WHERE request_id = request_logs.request_id AND part = 'upstream'))"),
                            sql::<Nullable<BigInt>>("length(CAST(request_logs.response_text AS BLOB))"),
                        ))
                        .load::<(
                            i64,
                            String,
                            i64,
                            Option<String>,
                            Option<String>,
                            Option<String>,
                            Option<String>,
                            Option<String>,
                            Option<String>,
                            Option<i64>,
                            Option<i64>,
                            Option<i64>,
                        )>(c)?;
                    Ok((total, items))
                })
                .map_err(|e| e.to_string())?;
            let items = items
                .into_iter()
                .map(
                    |(
                        id,
                        request_id,
                        created_at,
                        method,
                        path,
                        model,
                        upstream_model,
                        effort,
                        filter_hits,
                        inbound_bytes,
                        upstream_bytes,
                        response_bytes,
                    )| LogEntry {
                        id,
                        request_id,
                        created_at,
                        method,
                        path,
                        model,
                        upstream_model,
                        effort,
                        filter_hits: parse_hits(filter_hits),
                        inbound_bytes,
                        upstream_bytes,
                        response_bytes,
                    },
                )
                .collect();
            Ok(Page::new(items, total, page, page_size))
        })
    }
    pub(crate) fn filter_counts(&self) -> QueryResult<std::collections::HashMap<i64, i64>> {
        #[derive(QueryableByName)]
        struct Total {
            #[diesel(sql_type = BigInt)]
            rule_id: i64,
            #[diesel(sql_type = BigInt)]
            hits: i64,
        }
        self.queue.flush();
        crate::storage::db::blocking(|| {
            diesel::sql_query(
                "SELECT json_extract(h.value, '$.id') AS rule_id, sum(json_extract(h.value, '$.count')) AS hits
                 FROM request_logs r, json_each(r.filter_hits) h
                 WHERE r.filter_hits IS NOT NULL AND r.created_at >= ? GROUP BY rule_id",
            )
            .bind::<BigInt, _>(unix_secs() as i64 - RETENTION_SECS)
            .load::<Total>(&mut *self.db.read())
            .map(|rows| rows.into_iter().map(|row| (row.rule_id, row.hits)).collect())
        })
    }

    /// 兼容只需要可选结果的调用方，管理接口用 try_detail 区分查询失败与记录缺失。
    pub fn detail(&self, id: &str) -> Option<LogDetail> {
        self.try_detail(id).unwrap_or_else(|error| {
            crate::trace_warn!("log-store", "request log detail: {}", error);
            None
        })
    }

    pub fn try_detail(&self, id: &str) -> Result<Option<LogDetail>, String> {
        self.queue.flush();
        crate::storage::db::blocking(|| {
            let mut c = self.db.read();
            let client = diesel::alias!(crate::storage::schema::request_logs as client);
            request_logs::table
                .left_join(client.on(sql::<Bool>(TITLE_CLIENT)))
                .filter(request_logs::request_id.eq(id))
                .select(StoredLog::as_select())
                .first::<StoredLog>(&mut *c)
                .optional()
                .map(|row| row.map(StoredLog::detail))
                .map_err(|error| error.to_string())
        })
    }

    pub fn cleanup_expired(&self) -> usize {
        crate::storage::db::blocking(|| {
            let before = unix_secs() as i64 - RETENTION_SECS;
            let mut deleted = 0;
            loop {
                let result = diesel::sql_query("DELETE FROM request_logs WHERE id IN (SELECT id FROM request_logs WHERE created_at < ? ORDER BY created_at LIMIT ?)")
                    .bind::<diesel::sql_types::BigInt,_>(before)
                    .bind::<diesel::sql_types::BigInt,_>(CLEANUP_BATCH_SIZE as i64)
                    .execute(&mut *self.db.lock());
                match result {
                    Ok(n) => {
                        deleted += n;
                        if n < CLEANUP_BATCH_SIZE {
                            break;
                        }
                    }
                    Err(e) => {
                        crate::trace_warn!("log-store", "request log cleanup: {}", e);
                        break;
                    }
                }
            }
            deleted
        })
    }
    /// 仅在维护窗口手动调用，避免在线重写整个数据库。
    pub fn vacuum(&self) {
        crate::storage::db::blocking(|| {
            if let Err(e) = self
                .db
                .lock()
                .batch_execute("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")
            {
                crate::trace_warn!("log-store", "request log vacuum: {}", e);
            }
        })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/log/store.rs"]
mod tests;
