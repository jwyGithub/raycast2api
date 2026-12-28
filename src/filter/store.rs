use diesel::{connection::SimpleConnection, prelude::*};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, sync::RwLock};

use super::{Filters, Snapshot};
use crate::error::GatewayError;
use crate::storage::{
    db::{Db, blocking},
    schema::filter_rules as t,
};
use crate::util::unix_secs;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS filter_rules (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    match_text TEXT NOT NULL CHECK(match_text <> ''),
    replace_text TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    sort_order INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);";

#[derive(Queryable, Serialize)]
pub(crate) struct Rule {
    id: i64,
    name: String,
    pub(super) match_text: String,
    pub(super) replace_text: String,
    pub(super) enabled: bool,
    sort_order: i64,
    created_at: i64,
    updated_at: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateRule {
    #[serde(default)]
    name: String,
    match_text: String,
    #[serde(default)]
    replace_text: String,
    enabled: Option<bool>,
}

#[derive(Deserialize, AsChangeset)]
#[diesel(table_name = t)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateRule {
    id: i64,
    name: Option<String>,
    match_text: Option<String>,
    replace_text: Option<String>,
    enabled: Option<bool>,
}

pub(crate) struct FilterStore {
    db: Db,
    active: RwLock<Snapshot>,
}

fn rows(conn: &mut SqliteConnection) -> QueryResult<Vec<Rule>> {
    t::table.order((t::sort_order, t::id)).load(conn)
}

fn sql_error(error: diesel::result::Error) -> GatewayError {
    match error {
        diesel::result::Error::NotFound => {
            GatewayError::NotFound("规则不存在或列表已变化，请刷新后重试".into())
        }
        _ => GatewayError::Internal(format!("内容过滤规则读写失败: {error}")),
    }
}

fn require_row(count: usize) -> QueryResult<()> {
    if count == 0 {
        Err(diesel::result::Error::NotFound)
    } else {
        Ok(())
    }
}

impl FilterStore {
    pub fn new(db: Db) -> Result<Self, String> {
        let rules = blocking(|| {
            let mut conn = db.lock();
            conn.batch_execute(SCHEMA)?;
            rows(&mut conn)
        })
        .map_err(|e| e.to_string())?;
        Ok(Self {
            db,
            active: RwLock::new(Filters::snapshot(&rules)),
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        self.active.read().expect("filter cache poisoned").clone()
    }

    pub fn list(&self) -> Result<Vec<Rule>, GatewayError> {
        blocking(|| rows(&mut self.db.read())).map_err(sql_error)
    }

    fn change(
        &self,
        edit: impl FnOnce(&mut SqliteConnection) -> QueryResult<()>,
    ) -> Result<Vec<Rule>, GatewayError> {
        blocking(|| {
            // 持有数据库写锁直到发布新快照，避免并发写入导致缓存回退。
            let mut conn = self.db.lock();
            let rules = conn
                .transaction(|conn| {
                    edit(conn)?;
                    rows(conn)
                })
                .map_err(sql_error)?;
            *self.active.write().expect("filter cache poisoned") = Filters::snapshot(&rules);
            Ok(rules)
        })
    }

    pub fn create(&self, rule: CreateRule) -> Result<Vec<Rule>, GatewayError> {
        if rule.match_text.is_empty() {
            return Err(GatewayError::BadRequest("匹配内容不能为空".into()));
        }
        self.change(|conn| {
            let last: Option<i64> = t::table
                .select(diesel::dsl::max(t::sort_order))
                .first(conn)?;
            let now = unix_secs() as i64;
            diesel::insert_into(t::table)
                .values((
                    t::name.eq(rule.name),
                    t::match_text.eq(rule.match_text),
                    t::replace_text.eq(rule.replace_text),
                    t::enabled.eq(rule.enabled.unwrap_or(true)),
                    t::sort_order.eq(last.unwrap_or(0) + 1),
                    t::created_at.eq(now),
                    t::updated_at.eq(now),
                ))
                .execute(conn)?;
            Ok(())
        })
    }

    pub fn update(&self, rule: UpdateRule) -> Result<Vec<Rule>, GatewayError> {
        if rule.match_text.as_deref() == Some("") {
            return Err(GatewayError::BadRequest("匹配内容不能为空".into()));
        }
        if rule.name.is_none()
            && rule.match_text.is_none()
            && rule.replace_text.is_none()
            && rule.enabled.is_none()
        {
            return Err(GatewayError::BadRequest("请指定需要修改的字段".into()));
        }
        self.change(|conn| {
            let count = diesel::update(t::table.find(rule.id))
                .set((rule, t::updated_at.eq(unix_secs() as i64)))
                .execute(conn)?;
            require_row(count)
        })
    }

    pub fn delete(&self, id: i64) -> Result<Vec<Rule>, GatewayError> {
        self.change(|conn| require_row(diesel::delete(t::table.find(id)).execute(conn)?))
    }

    pub fn reorder(&self, ids: &[i64]) -> Result<Vec<Rule>, GatewayError> {
        if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
            return Err(GatewayError::BadRequest("规则顺序中存在重复 ID".into()));
        }
        self.change(|conn| {
            if t::table.count().get_result::<i64>(conn)? != ids.len() as i64 {
                return Err(diesel::result::Error::NotFound);
            }
            let now = unix_secs() as i64;
            for (index, id) in ids.iter().enumerate() {
                let count = diesel::update(t::table.find(id))
                    .set((t::sort_order.eq(index as i64 + 1), t::updated_at.eq(now)))
                    .execute(conn)?;
                require_row(count)?;
            }
            Ok(())
        })
    }
}
