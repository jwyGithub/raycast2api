use diesel::{connection::SimpleConnection, prelude::*};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashSet},
    sync::RwLock,
};

use super::{Filters, Scope, Snapshot};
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
    match_mode TEXT NOT NULL,
    scopes TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    sort_order INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);";

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Scopes(pub BTreeSet<Scope>);

impl Default for Scopes {
    fn default() -> Self {
        Self(BTreeSet::from([Scope::Instructions]))
    }
}

impl TryFrom<String> for Scopes {
    type Error = serde_json::Error;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        serde_json::from_str(&value)
    }
}

#[derive(Clone, Debug, Queryable, Serialize)]
pub(crate) struct Rule {
    pub id: i64,
    pub(super) name: String,
    pub(super) match_text: String,
    pub(super) replace_text: String,
    pub(super) match_mode: String,
    #[diesel(deserialize_as = String)]
    pub(super) scopes: Scopes,
    pub(super) enabled: bool,
    sort_order: i64,
    created_at: i64,
    updated_at: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateRule {
    #[serde(default)]
    name: String,
    match_text: String,
    #[serde(default)]
    replace_text: String,
    match_mode: Option<String>,
    #[serde(default)]
    scopes: Scopes,
    enabled: Option<bool>,
}

impl From<Rule> for CreateRule {
    fn from(rule: Rule) -> Self {
        Self {
            name: rule.name,
            match_text: rule.match_text,
            replace_text: rule.replace_text,
            match_mode: Some(rule.match_mode),
            scopes: rule.scopes,
            enabled: Some(rule.enabled),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateRule {
    id: i64,
    name: Option<String>,
    match_text: Option<String>,
    replace_text: Option<String>,
    match_mode: Option<String>,
    scopes: Option<Scopes>,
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

struct ChangeError(GatewayError);

impl From<diesel::result::Error> for ChangeError {
    fn from(error: diesel::result::Error) -> Self {
        Self(sql_error(error))
    }
}

impl FilterStore {
    pub(crate) fn new(db: Db) -> Result<Self, String> {
        let rules = blocking(|| {
            db.lock().immediate_transaction(|conn| {
                conn.batch_execute(SCHEMA)?;
                let has_scopes = diesel::select(diesel::dsl::sql::<diesel::sql_types::Bool>(
                    "EXISTS (SELECT 1 FROM pragma_table_info('filter_rules') WHERE name = 'scopes')",
                )).get_result::<bool>(conn)?;
                if !has_scopes {
                    conn.batch_execute(
                        "ALTER TABLE filter_rules ADD COLUMN match_mode TEXT NOT NULL DEFAULT 'literal';
                         ALTER TABLE filter_rules ADD COLUMN scopes TEXT NOT NULL DEFAULT '[\"instructions\"]';",
                    )?;
                }
                rows(conn)
            })
        })
        .map_err(|e| e.to_string())?;
        Ok(Self {
            db,
            active: RwLock::new(Filters::snapshot(&rules)?),
        })
    }

    pub(crate) fn snapshot(&self) -> Snapshot {
        self.active.read().expect("filter cache poisoned").clone()
    }

    pub(crate) fn list(&self) -> Result<Vec<Rule>, GatewayError> {
        blocking(|| rows(&mut self.db.read())).map_err(sql_error)
    }

    fn change(
        &self,
        edit: impl FnOnce(&mut SqliteConnection) -> QueryResult<()>,
    ) -> Result<Vec<Rule>, GatewayError> {
        blocking(|| {
            // 持有数据库写锁直到发布新快照，避免并发写入导致缓存回退。
            let mut conn = self.db.lock();
            let (rules, snapshot) = conn
                .transaction::<_, ChangeError, _>(|conn| {
                    edit(conn)?;
                    let rules = rows(conn)?;
                    let snapshot = Filters::snapshot(&rules)
                        .map_err(|msg| ChangeError(GatewayError::BadRequest(msg)))?;
                    Ok((rules, snapshot))
                })
                .map_err(|e| e.0)?;
            *self.active.write().expect("filter cache poisoned") = snapshot;
            Ok(rules)
        })
    }

    pub(crate) fn create(&self, rule: CreateRule) -> Result<Vec<Rule>, GatewayError> {
        self.append(vec![rule])
    }

    pub(crate) fn append(&self, rules: Vec<CreateRule>) -> Result<Vec<Rule>, GatewayError> {
        if rules.is_empty() {
            return Err(GatewayError::BadRequest("导入的规则列表不能为空".into()));
        }
        if rules.iter().any(|rule| rule.match_text.is_empty()) {
            return Err(GatewayError::BadRequest("匹配内容不能为空".into()));
        }
        self.change(|conn| {
            let last: Option<i64> = t::table
                .select(diesel::dsl::max(t::sort_order))
                .first(conn)?;
            let now = unix_secs() as i64;
            for (index, rule) in rules.into_iter().enumerate() {
                diesel::insert_into(t::table)
                    .values((
                        t::name.eq(rule.name),
                        t::match_text.eq(rule.match_text),
                        t::replace_text.eq(rule.replace_text),
                        t::match_mode.eq(rule.match_mode.as_deref().unwrap_or("literal")),
                        t::scopes.eq(serde_json::to_string(&rule.scopes)
                            .expect("scope names are JSON strings")),
                        t::enabled.eq(rule.enabled.unwrap_or(true)),
                        t::sort_order.eq(last.unwrap_or(0) + index as i64 + 1),
                        t::created_at.eq(now),
                        t::updated_at.eq(now),
                    ))
                    .execute(conn)?;
            }
            Ok(())
        })
    }

    pub(crate) fn update(&self, rule: UpdateRule) -> Result<Vec<Rule>, GatewayError> {
        if rule.match_text.as_deref() == Some("") {
            return Err(GatewayError::BadRequest("匹配内容不能为空".into()));
        }
        if rule.name.is_none()
            && rule.match_text.is_none()
            && rule.replace_text.is_none()
            && rule.match_mode.is_none()
            && rule.scopes.is_none()
            && rule.enabled.is_none()
        {
            return Err(GatewayError::BadRequest("请指定需要修改的字段".into()));
        }
        let scopes = rule
            .scopes
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        self.change(|conn| {
            let count = diesel::update(t::table.find(rule.id))
                .set((
                    rule.name.map(|v| t::name.eq(v)),
                    rule.match_text.map(|v| t::match_text.eq(v)),
                    rule.replace_text.map(|v| t::replace_text.eq(v)),
                    rule.match_mode.map(|v| t::match_mode.eq(v)),
                    scopes.map(|v| t::scopes.eq(v)),
                    rule.enabled.map(|v| t::enabled.eq(v)),
                    t::updated_at.eq(unix_secs() as i64),
                ))
                .execute(conn)?;
            require_row(count)
        })
    }

    pub(crate) fn delete(&self, id: i64) -> Result<Vec<Rule>, GatewayError> {
        self.change(|conn| require_row(diesel::delete(t::table.find(id)).execute(conn)?))
    }

    pub(crate) fn reorder(&self, ids: &[i64]) -> Result<Vec<Rule>, GatewayError> {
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
