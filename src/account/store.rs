//! src/account/store.rs
//! 账号存储:accounts 表的 CRUD、轮询选号与可用性管理。

use std::sync::atomic::{AtomicI64, Ordering};

use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::sql_types::Text;
use diesel::sqlite::Sqlite;

use super::AvailabilityDecision;
use crate::account::wire::{AccountInfo, AccountRecord};
use crate::core::page::Page;
use crate::error::GatewayError;
use crate::storage::db::Db;
use crate::storage::schema::accounts;
use crate::util::unix_secs;

/// 一次 upsert 的三态结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertOutcome {
    Inserted,
    Updated,
    Unchanged,
}

/// accounts 表的一行(含明文 token,仅在内部与 refresh 使用)。
#[derive(Debug, Clone)]
pub struct AccountRow {
    pub email: String,
    pub tag: Option<String>,
    /// 账号专属 device_id(注册时生成并落库);`None` 仅见于迁移前的旧行,
    /// 调度时会被摘除并提示重新导入,不再回落全局配置。
    ///
    /// 实验 2026-12-08:上游请求改用每次动态生成的 device_id,该落库值在
    /// 请求路径上暂时无读者,仅保留作导入校验与实验回滚时的原值。
    pub device_id: Option<String>,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub obtained_at: Option<String>,
    pub available: bool,
    pub use_status: String,
    pub proxy: String,
    pub proxy_fallback_direct: bool,
    pub unavailable_reason: Option<String>,
    pub has_pro_features: Option<bool>,
    pub tier: Option<String>,
    pub sub_status: Option<String>,
    pub trial_days_left: Option<i64>,
    pub current_period_end: Option<i64>,
    /// 试用账号每小时请求限额(仅非 Pro 号有)。
    pub trial_requests_per_hour: Option<f64>,
    pub remaining_credits: Option<f64>,
    pub total_credits: Option<f64>,
    pub remaining_usd: Option<f64>,
    pub next_credits_at: Option<String>,
    pub info_fetched_at: Option<String>,
    /// 限额冷却截止时间(unix 秒)。轮询跳过冷却中的账号,到点自动恢复;
    /// 与 401 的 `available=0` 摘除不同,冷却不摘号,只是暂时避开。
    pub cooldown_until: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Queryable, Selectable)]
#[diesel(table_name = accounts)]
#[diesel(check_for_backend(Sqlite))]
struct StoredAccount {
    id: i64,
    email: String,
    tag: Option<String>,
    device_id: Option<String>,
    access_token: String,
    refresh_token: Option<String>,
    obtained_at: Option<String>,
    available: i32,
    use_status: String,
    proxy: String,
    proxy_fallback_direct: i32,
    unavailable_reason: Option<String>,
    has_pro_features: Option<i32>,
    tier: Option<String>,
    sub_status: Option<String>,
    trial_days_left: Option<i64>,
    current_period_end: Option<i64>,
    trial_requests_per_hour: Option<f64>,
    remaining_credits: Option<f64>,
    total_credits: Option<f64>,
    remaining_usd: Option<f64>,
    next_credits_at: Option<String>,
    info_fetched_at: Option<String>,
    cooldown_until: Option<i64>,
    created_at: String,
    updated_at: String,
}

impl From<StoredAccount> for AccountRow {
    fn from(row: StoredAccount) -> Self {
        Self {
            email: row.email,
            tag: row.tag,
            device_id: row.device_id,
            access_token: row.access_token,
            refresh_token: row.refresh_token,
            obtained_at: row.obtained_at,
            available: row.available != 0,
            use_status: row.use_status,
            proxy: row.proxy,
            proxy_fallback_direct: row.proxy_fallback_direct != 0,
            unavailable_reason: row.unavailable_reason,
            has_pro_features: row.has_pro_features.map(|value| value != 0),
            tier: row.tier,
            sub_status: row.sub_status,
            trial_days_left: row.trial_days_left,
            current_period_end: row.current_period_end,
            trial_requests_per_hour: row.trial_requests_per_hour,
            remaining_credits: row.remaining_credits,
            total_credits: row.total_credits,
            remaining_usd: row.remaining_usd,
            next_credits_at: row.next_credits_at,
            info_fetched_at: row.info_fetched_at,
            cooldown_until: row.cooldown_until,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

#[derive(Insertable)]
#[diesel(table_name = accounts)]
struct NewAccount<'a> {
    email: &'a str,
    tag: Option<&'a str>,
    device_id: Option<&'a str>,
    access_token: &'a str,
    refresh_token: Option<&'a str>,
    obtained_at: Option<&'a str>,
    user_json: &'a str,
    use_status: &'a str,
    created_at: &'a str,
    updated_at: &'a str,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS accounts (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    email               TEXT NOT NULL UNIQUE,
    tag                 TEXT,
    device_id           TEXT,
    access_token        TEXT NOT NULL,
    refresh_token       TEXT,
    obtained_at         TEXT,
    user_json           TEXT,
    available           INTEGER NOT NULL DEFAULT 1,
    use_status          TEXT NOT NULL DEFAULT 'disable',
    proxy               TEXT NOT NULL DEFAULT 'direct',
    proxy_fallback_direct INTEGER NOT NULL DEFAULT 0,
    unavailable_reason  TEXT,
    has_pro_features    INTEGER,
    tier                TEXT,
    sub_status          TEXT,
    trial_days_left     INTEGER,
    current_period_end  INTEGER,
    trial_requests_per_hour REAL,
    remaining_credits   REAL,
    total_credits       REAL,
    remaining_usd       REAL,
    next_credits_at     TEXT,
    info_fetched_at     TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);
";

/// 既有库的增量迁移:旧 schema 没有 `cooldown_until` / `has_pro_features`
/// 列,`ALTER TABLE` 加列幂等不可行,用 `PRAGMA table_info` 判断。
fn migrate(conn: &mut diesel::sqlite::SqliteConnection) {
    for (column, ddl) in [
        (
            "proxy_fallback_direct",
            "ALTER TABLE accounts ADD COLUMN proxy_fallback_direct INTEGER NOT NULL DEFAULT 0;",
        ),
        (
            "use_status",
            "ALTER TABLE accounts ADD COLUMN use_status TEXT NOT NULL DEFAULT 'enable';",
        ),
        (
            "proxy",
            "ALTER TABLE accounts ADD COLUMN proxy TEXT NOT NULL DEFAULT 'direct';",
        ),
        (
            "cooldown_until",
            "ALTER TABLE accounts ADD COLUMN cooldown_until INTEGER;",
        ),
        (
            "has_pro_features",
            "ALTER TABLE accounts ADD COLUMN has_pro_features INTEGER;",
        ),
        (
            "trial_requests_per_hour",
            "ALTER TABLE accounts ADD COLUMN trial_requests_per_hour REAL;",
        ),
        (
            "device_id",
            "ALTER TABLE accounts ADD COLUMN device_id TEXT;",
        ),
    ] {
        #[derive(diesel::QueryableByName)]
        struct Count {
            #[diesel(sql_type = diesel::sql_types::BigInt)]
            count: i64,
        }
        let has = diesel::sql_query(
            "SELECT COUNT(*) AS count FROM pragma_table_info('accounts') WHERE name = ?",
        )
        .bind::<Text, _>(column)
        .get_result::<Count>(conn)
        .map(|row| row.count > 0)
        .unwrap_or(false);
        if !has {
            conn.batch_execute(ddl)
                .unwrap_or_else(|e| panic!("migrate accounts: add {column}: {e}"));
        }
    }
}

pub struct AccountStore {
    renewal_locks: std::sync::Mutex<
        std::collections::HashMap<String, std::sync::Weak<tokio::sync::Mutex<()>>>,
    >,
    db: Db,
    /// 轮询游标:最后选中的行 id。取 id 更大的下一个可用行(没有则回卷),
    /// 这样摘除某账号后轮询会自然落到它的后继,而不是跳回头部。
    last_id: AtomicI64,
}

impl AccountStore {
    /// 构造并建表(幂等),并做既有库的增量迁移。
    pub fn new(db: Db) -> Self {
        crate::storage::db::blocking(|| {
            {
                let mut conn = db.lock();
                conn.batch_execute(SCHEMA).expect("create accounts schema");
                migrate(&mut conn);
            }
            Self {
                db,
                last_id: AtomicI64::new(0),
                renewal_locks: Default::default(),
            }
        })
    }

    pub(crate) fn renewal_lock(&self, email: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.renewal_locks.lock().expect("renewal locks poisoned");
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(email).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        let lock = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(email.to_owned(), std::sync::Arc::downgrade(&lock));
        lock
    }

    /// 按 email upsert;三态语义见 [`UpsertOutcome`]。
    pub fn upsert(&self, record: &AccountRecord) -> Result<UpsertOutcome, GatewayError> {
        // 双保险:HTTP handler 已校验,store 内部调用(如导入/恢复)也过一遍。
        record.validate_device_id()?;
        crate::storage::db::blocking(|| {
            let email = record.email().ok_or_else(|| {
                GatewayError::BadRequest("account entry has no user.email".into())
            })?;
            let user_json = serde_json::to_string(&record.user).unwrap_or_default();
            let now = unix_secs().to_string();
            let mut conn = self.db.lock();
            let existing = accounts::table
                .filter(accounts::email.eq(&email))
                .select((accounts::access_token, accounts::refresh_token))
                .first::<(String, Option<String>)>(&mut *conn)
                .optional()
                .map_err(sql_err)?;

            match existing {
                None => {
                    diesel::insert_into(accounts::table)
                        .values(&NewAccount {
                            email: &email,
                            tag: record.tag.as_deref(),
                            device_id: record.device_id.as_deref(),
                            access_token: &record.access_token,
                            refresh_token: record.refresh_token.as_deref(),
                            obtained_at: record.obtained_at.as_deref(),
                            user_json: &user_json,
                            use_status: "disable",
                            created_at: &now,
                            updated_at: &now,
                        })
                        .execute(&mut *conn)
                        .map_err(sql_err)?;
                    Ok(UpsertOutcome::Inserted)
                }
                Some((access, refresh))
                    if access != record.access_token || refresh != record.refresh_token =>
                {
                    // token 变了:更新全部业务字段并恢复可用(新 token 可能已复活)。
                    diesel::update(accounts::table.filter(accounts::email.eq(&email)))
                        .set((
                            accounts::tag.eq(record.tag.as_deref()),
                            accounts::device_id.eq(record.device_id.as_deref()),
                            accounts::access_token.eq(&record.access_token),
                            accounts::refresh_token.eq(record.refresh_token.as_deref()),
                            accounts::obtained_at.eq(record.obtained_at.as_deref()),
                            accounts::user_json.eq(&user_json),
                            accounts::available.eq(1),
                            accounts::unavailable_reason.eq(None::<String>),
                            accounts::updated_at.eq(&now),
                        ))
                        .execute(&mut *conn)
                        .map_err(sql_err)?;
                    Ok(UpsertOutcome::Updated)
                }
                Some(_) => Ok(UpsertOutcome::Unchanged),
            }
        })
    }

    /// 全部账号(含不可用的;refresh 需要它们的 token)。
    pub fn list_all(&self) -> Result<Vec<AccountRow>, GatewayError> {
        crate::storage::db::blocking(|| {
            Ok(accounts::table
                .order(accounts::id.asc())
                .select(StoredAccount::as_select())
                .load::<StoredAccount>(&mut *self.db.read())
                .map_err(sql_err)?
                .into_iter()
                .map(AccountRow::from)
                .collect())
        })
    }

    /// 可用账号快照(未摘除、不在冷却),按轮询顺序。生图工作台用它列出
    /// 候选账号(账号各自的 proxy 字段决定其通道,与 chat 一致)—— 只读
    /// 快照,不推进轮询游标、不与 dispatcher 的选择互相干扰。
    pub fn usable_accounts(&self) -> Vec<AccountRow> {
        crate::storage::db::blocking(|| {
            let now = unix_secs() as i64;
            accounts::table
                .filter(
                    accounts::use_status
                        .eq("enable")
                        .and(accounts::available.eq(1))
                        .and(
                            accounts::cooldown_until
                                .is_null()
                                .or(accounts::cooldown_until.le(now)),
                        ),
                )
                .order(accounts::id.asc())
                .select(StoredAccount::as_select())
                .load::<StoredAccount>(&mut *self.db.read())
                .map_err(sql_err)
                .unwrap_or_default()
                .into_iter()
                .map(AccountRow::from)
                .collect()
        })
    }

    /// 分页查询,可按 `available` / `cooldown` / `unavailable` 过滤(`all` 或空串不过滤)。
    pub fn list_page(
        &self,
        page: u32,
        page_size: u32,
        status: Option<&str>,
    ) -> Result<Page<AccountRow>, GatewayError> {
        crate::storage::db::blocking(|| {
            let status = status.filter(|value| !value.is_empty() && *value != "all");
            if status
                .is_some_and(|value| !matches!(value, "available" | "cooldown" | "unavailable"))
            {
                return Err(GatewayError::BadRequest(
                    "status must be one of all, available, cooldown, unavailable".into(),
                ));
            }
            let now = unix_secs() as i64;
            let mut query = accounts::table.into_boxed::<Sqlite>();
            let mut count_query = accounts::table.into_boxed::<Sqlite>();
            match status {
                Some("available") => {
                    let filter = accounts::available.eq(1).and(
                        accounts::cooldown_until
                            .is_null()
                            .or(accounts::cooldown_until.le(now)),
                    );
                    query = query.filter(filter);
                    count_query = count_query.filter(filter);
                }
                Some("cooldown") => {
                    let filter = accounts::available
                        .eq(1)
                        .and(accounts::cooldown_until.gt(now));
                    query = query.filter(filter);
                    count_query = count_query.filter(filter);
                }
                Some("unavailable") => {
                    query = query.filter(accounts::available.eq(0));
                    count_query = count_query.filter(accounts::available.eq(0));
                }
                _ => {}
            }
            self.db
                .read()
                .transaction::<_, diesel::result::Error, _>(|conn| {
                    let total = count_query.count().get_result::<i64>(conn)? as u64;
                    let rows = query
                        .order(accounts::id.asc())
                        .limit(i64::from(page_size))
                        .offset(i64::from(page - 1) * i64::from(page_size))
                        .select(StoredAccount::as_select())
                        .load::<StoredAccount>(conn)?
                        .into_iter()
                        .map(AccountRow::from)
                        .collect();
                    Ok(Page::new(rows, total, page, page_size))
                })
                .map_err(sql_err)
        })
    }

    pub fn counts(&self) -> Result<(u64, u64, u64, u64), GatewayError> {
        crate::storage::db::blocking(|| {
            let now = unix_secs() as i64;
            self.db
                .read()
                .transaction::<_, diesel::result::Error, _>(|conn| {
                    let total = accounts::table.count().get_result::<i64>(conn)? as u64;
                    let available = accounts::table
                        .filter(
                            accounts::available.eq(1).and(
                                accounts::cooldown_until
                                    .is_null()
                                    .or(accounts::cooldown_until.le(now)),
                            ),
                        )
                        .count()
                        .get_result::<i64>(conn)? as u64;
                    let cooldown = accounts::table
                        .filter(
                            accounts::available
                                .eq(1)
                                .and(accounts::cooldown_until.gt(now)),
                        )
                        .count()
                        .get_result::<i64>(conn)? as u64;
                    let unavailable = accounts::table
                        .filter(accounts::available.eq(0))
                        .count()
                        .get_result::<i64>(conn)? as u64;
                    Ok((total, available, cooldown, unavailable))
                })
                .map_err(sql_err)
        })
    }

    /// 导出可直接提交给 POST /v1/accounts/create 的原始账号凭据。
    pub fn export_records(&self, email: Option<&str>) -> Result<Vec<AccountRecord>, GatewayError> {
        crate::storage::db::blocking(|| {
            let mut conn = self.db.read();
            let mut query = accounts::table.into_boxed::<Sqlite>();
            if let Some(email) = email {
                query = query.filter(accounts::email.eq(email));
            }
            query
                .select((
                    accounts::user_json,
                    accounts::tag,
                    accounts::device_id,
                    accounts::access_token,
                    accounts::refresh_token,
                    accounts::obtained_at,
                ))
                .order(accounts::id.asc())
                .load::<(
                    Option<String>,
                    Option<String>,
                    Option<String>,
                    String,
                    Option<String>,
                    Option<String>,
                )>(&mut *conn)
                .map_err(sql_err)?
                .into_iter()
                .map(
                    |(user_json, tag, device_id, access_token, refresh_token, obtained_at)| {
                        let user = serde_json::from_str(user_json.as_deref().unwrap_or("{}"))
                            .map_err(|e| {
                                GatewayError::Internal(format!(
                                    "account store: invalid user_json: {e}"
                                ))
                            })?;
                        Ok(AccountRecord {
                            tag,
                            user,
                            access_token,
                            refresh_token,
                            obtained_at,
                            device_id,
                        })
                    },
                )
                .collect()
        })
    }

    pub fn set_use_status(&self, email: &str, status: &str) -> Result<(), GatewayError> {
        if !matches!(status, "enable" | "disable") {
            return Err(GatewayError::BadRequest(
                "use_status must be enable or disable".into(),
            ));
        }
        crate::storage::db::blocking(|| {
            let n = diesel::update(accounts::table.filter(accounts::email.eq(email)))
                .set((
                    accounts::use_status.eq(status),
                    accounts::updated_at.eq(unix_secs().to_string()),
                ))
                .execute(&mut *self.db.lock())
                .map_err(sql_err)?;
            require_updated(n)
        })
    }

    /// 按 email 取单个账号;不存在返回 `None`。
    pub fn get(&self, email: &str) -> Result<Option<AccountRow>, GatewayError> {
        crate::storage::db::blocking(|| {
            let mut conn = self.db.lock();
            accounts::table
                .filter(accounts::email.eq(email))
                .select(StoredAccount::as_select())
                .first::<StoredAccount>(&mut *conn)
                .optional()
                .map(|row| row.map(AccountRow::from))
                .map_err(sql_err)
        })
    }

    /// 当前可选(未摘除、不在冷却)的账号数,作为 `AccountDispatcher::send_chat` 换号重试的上限。
    pub fn count_available(&self) -> usize {
        crate::storage::db::blocking(|| {
            let now = unix_secs() as i64;
            let mut conn = self.db.lock();
            accounts::table
                .filter(
                    accounts::use_status
                        .eq("enable")
                        .and(accounts::available.eq(1))
                        .and(
                            accounts::cooldown_until
                                .is_null()
                                .or(accounts::cooldown_until.le(now)),
                        ),
                )
                .count()
                .get_result::<i64>(&mut *conn)
                .map(|n| n as usize)
                .unwrap_or(0)
        })
    }

    /// 池全空时,最早已恢复可用的冷却账号还有多少秒可用(`None` = 没有在冷却的
    /// 账号,即全被摘除或池本身为空)。供 [`GatewayError::NoAccount`] 给客户端
    /// 一个可行动的恢复时间,而不是一句笼统的"没有可用账号"。
    ///
    /// [`GatewayError::NoAccount`]: crate::error::GatewayError::NoAccount
    pub fn earliest_cooldown_secs(&self) -> Option<i64> {
        crate::storage::db::blocking(|| {
            let now = unix_secs() as i64;
            let mut conn = self.db.lock();
            accounts::table
                .filter(
                    accounts::use_status
                        .eq("enable")
                        .and(accounts::available.eq(1)),
                )
                .filter(accounts::cooldown_until.gt(now))
                .select(diesel::dsl::min(accounts::cooldown_until))
                .first::<Option<i64>>(&mut *conn)
                .map(|earliest| earliest.map(|until| until - now))
                .map_err(sql_err)
                .unwrap_or(None)
        })
    }

    /// 按邮箱和/或状态删除;返回删除行数。
    pub fn delete(&self, email: Option<&str>, status: Option<&str>) -> Result<usize, GatewayError> {
        crate::storage::db::blocking(|| {
            if email.is_none() && status.is_none() {
                return Err(GatewayError::BadRequest(
                    "email or status is required".into(),
                ));
            }
            if status
                .is_some_and(|value| !matches!(value, "available" | "cooldown" | "unavailable"))
            {
                return Err(GatewayError::BadRequest(
                    "status must be one of available, cooldown, unavailable".into(),
                ));
            }

            let mut conn = self.db.lock();
            let now = unix_secs() as i64;
            let n = diesel::sql_query(
            "DELETE FROM accounts WHERE (? = 0 OR email = ?) AND (? = 0 OR CASE ? WHEN 'available' THEN available = 1 AND (cooldown_until IS NULL OR cooldown_until <= ?) WHEN 'cooldown' THEN available = 1 AND cooldown_until > ? WHEN 'unavailable' THEN available = 0 ELSE 0 END)",
        )
        .bind::<diesel::sql_types::Bool, _>(email.is_some())
        .bind::<Text, _>(email.unwrap_or_default())
        .bind::<diesel::sql_types::Bool, _>(status.is_some())
        .bind::<Text, _>(status.unwrap_or_default())
        .bind::<diesel::sql_types::BigInt, _>(now)
        .bind::<diesel::sql_types::BigInt, _>(now)
        .execute(&mut *conn)
        .map_err(sql_err)?;
            Ok(n)
        })
    }

    /// 轮询取下一个可用账号(未摘除且不在限额冷却期);全不可用报
    /// [`GatewayError::NoAccount`]。
    pub fn next_available(&self) -> Result<AccountRow, GatewayError> {
        crate::storage::db::blocking(|| {
            let now = unix_secs() as i64;
            let mut conn = self.db.lock();
            let last = self.last_id.load(Ordering::Relaxed);
            let mut selected = None;
            for after in [last, 0] {
                selected = accounts::table
                    .filter(
                        accounts::use_status
                            .eq("enable")
                            .and(accounts::available.eq(1))
                            .and(
                                accounts::cooldown_until
                                    .is_null()
                                    .or(accounts::cooldown_until.le(now)),
                            ),
                    )
                    .filter(accounts::id.gt(after))
                    .order(accounts::id.asc())
                    .select(StoredAccount::as_select())
                    .first::<StoredAccount>(&mut *conn)
                    .optional()
                    .map_err(sql_err)?;
                if selected.is_some() {
                    break;
                }
            }
            let row = selected
                .ok_or_else(|| GatewayError::NoAccount("no available Raycast account".into()))?;
            self.last_id.store(row.id, Ordering::Relaxed);
            Ok(AccountRow::from(row))
        })
    }

    /// 粘性选号:指定账号当前可用(未摘除、不在冷却)时原样返回,供识图
    /// 会话粘回上次上传图片的账号(fileId 缓存按账号隔离,换号必重传)。
    /// 不可用返回 `None`,调用方回退 [`Self::next_available`] 轮询。
    /// 不推进轮询游标 —— 粘住的是本请求,不是池的全局顺序。
    pub fn preferred_available(&self, email: &str) -> Option<AccountRow> {
        crate::storage::db::blocking(|| {
            let now = unix_secs() as i64;
            let mut conn = self.db.lock();
            accounts::table
                .filter(
                    accounts::email
                        .eq(email)
                        .and(accounts::use_status.eq("enable"))
                        .and(accounts::available.eq(1))
                        .and(
                            accounts::cooldown_until
                                .is_null()
                                .or(accounts::cooldown_until.le(now)),
                        ),
                )
                .select(StoredAccount::as_select())
                .first::<StoredAccount>(&mut *conn)
                .optional()
                .map_err(sql_err)
                .ok()
                .flatten()
                .map(AccountRow::from)
        })
    }

    /// 摘除(401 / 额度耗尽)。
    pub fn mark_unavailable(&self, email: &str, reason: &str) -> Result<(), GatewayError> {
        self.set_available(email, false, Some(reason))
    }

    pub fn update_tokens(
        &self,
        email: &str,
        access_token: &str,
        refresh_token: Option<&str>,
    ) -> Result<bool, GatewayError> {
        crate::storage::db::blocking(|| {
            let now = unix_secs().to_string();
            let mut conn = self.db.lock();
            let n = if let Some(refresh_token) = refresh_token {
                diesel::update(accounts::table.filter(accounts::email.eq(email)))
                    .set((
                        accounts::access_token.eq(access_token),
                        accounts::refresh_token.eq(refresh_token),
                        accounts::available.eq(1),
                        accounts::unavailable_reason.eq(None::<String>),
                        accounts::updated_at.eq(&now),
                    ))
                    .execute(&mut *conn)
            } else {
                diesel::update(accounts::table.filter(accounts::email.eq(email)))
                    .set((
                        accounts::access_token.eq(access_token),
                        accounts::available.eq(1),
                        accounts::unavailable_reason.eq(None::<String>),
                        accounts::updated_at.eq(&now),
                    ))
                    .execute(&mut *conn)
            }
            .map_err(sql_err)?;
            Ok(n > 0)
        })
    }

    pub fn reinstate(&self, email: &str) -> Result<bool, GatewayError> {
        crate::storage::db::blocking(|| {
            let now = unix_secs().to_string();
            let mut conn = self.db.lock();
            let n = diesel::update(accounts::table.filter(accounts::email.eq(email)))
                .set((
                    accounts::available.eq(1),
                    accounts::unavailable_reason.eq(None::<String>),
                    accounts::cooldown_until.eq(None::<i64>),
                    accounts::updated_at.eq(&now),
                ))
                .execute(&mut *conn)
                .map_err(sql_err)?;
            Ok(n > 0)
        })
    }

    pub fn mark_cooldown(
        &self,
        email: &str,
        until_unix_secs: i64,
        reason: &str,
    ) -> Result<(), GatewayError> {
        crate::storage::db::blocking(|| {
            let mut conn = self.db.lock();
            let n = diesel::update(accounts::table.filter(accounts::email.eq(email)))
                .set((
                    accounts::cooldown_until.eq(Some(until_unix_secs)),
                    accounts::unavailable_reason.eq(Some(reason)),
                    accounts::updated_at.eq(unix_secs().to_string()),
                ))
                .execute(&mut *conn)
                .map_err(sql_err)?;
            require_updated(n)
        })
    }

    pub fn set_available(
        &self,
        email: &str,
        available: bool,
        reason: Option<&str>,
    ) -> Result<(), GatewayError> {
        crate::storage::db::blocking(|| {
            let now = unix_secs().to_string();
            let mut conn = self.db.lock();
            let n = diesel::update(accounts::table.filter(accounts::email.eq(email)))
                .set((
                    accounts::available.eq(i32::from(available)),
                    accounts::unavailable_reason.eq(reason),
                    accounts::updated_at.eq(now),
                ))
                .execute(&mut *conn)
                .map_err(sql_err)?;
            require_updated(n)
        })
    }

    /// 手动恢复只更新资料，保留恢复操作设定的可用状态。
    pub fn update_info(&self, email: &str, info: &AccountInfo) -> Result<(), GatewayError> {
        self.update_info_with_availability(email, info, AvailabilityDecision::Keep)
    }

    pub(super) fn update_info_with_availability(
        &self,
        email: &str,
        info: &AccountInfo,
        decision: AvailabilityDecision,
    ) -> Result<(), GatewayError> {
        crate::storage::db::blocking(|| {
            // 同一条 UPDATE 提交额度与状态，Keep 时不覆盖并发写入的状态和原因。
            let availability = match decision {
                AvailabilityDecision::MarkUnavailable(reason) => Some((false, Some(reason))),
                AvailabilityDecision::MarkAvailable => Some((true, None)),
                AvailabilityDecision::Keep => None,
            };
            let now = unix_secs().to_string();
            let mut conn = self.db.lock();
            let n = diesel::update(accounts::table.filter(accounts::email.eq(email)))
                .set((
                    availability.map(|(available, reason)| {
                        (
                            accounts::available.eq(i32::from(available)),
                            accounts::unavailable_reason.eq(reason),
                        )
                    }),
                    accounts::has_pro_features.eq(info.has_pro_features.map(i32::from)),
                    accounts::tier.eq(info.tier.as_deref()),
                    accounts::sub_status.eq(info.sub_status.as_deref()),
                    accounts::trial_days_left.eq(info.trial_days_left),
                    accounts::current_period_end.eq(info.current_period_end),
                    accounts::trial_requests_per_hour.eq(info.trial_requests_per_hour),
                    accounts::remaining_credits.eq(info.remaining_credits),
                    accounts::total_credits.eq(info.total_credits),
                    accounts::remaining_usd.eq(info.remaining_usd),
                    accounts::next_credits_at.eq(info.next_credits_at.as_deref()),
                    accounts::info_fetched_at.eq(&now),
                    accounts::updated_at.eq(&now),
                ))
                .execute(&mut *conn)
                .map_err(sql_err)?;
            require_updated(n)
        })
    }
}

fn require_updated(rows: usize) -> Result<(), GatewayError> {
    if rows == 0 {
        return Err(GatewayError::NotFound("account not found".into()));
    }
    Ok(())
}

fn sql_err(e: diesel::result::Error) -> GatewayError {
    GatewayError::Internal(format!("account store: {e}"))
}

#[cfg(test)]
#[path = "../../tests/unit/account/store.rs"]
mod tests;
