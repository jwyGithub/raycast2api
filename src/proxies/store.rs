//! 页面管理的代理配置、延迟及账号引用，存入共享 SQLite。
use super::constants::PROXY_VALIDATION_TIMEOUT;
use super::probe::{self, ProbeTarget};
use crate::geo::IP_API_JSON_URL;

use std::{collections::HashMap, sync::Mutex, time::Duration};

use crate::{
    error::GatewayError,
    storage::db::{Db, blocking},
    util::{new_ulid, unix_secs},
};
use diesel::{
    connection::SimpleConnection,
    prelude::*,
    sql_types::{BigInt, Integer, Nullable, Text},
};
use reqwest::Client;
use serde::Serialize;

pub use super::ProxyInput;
pub use super::probe::ProxyProbeResult;

#[derive(Clone, Serialize, QueryableByName)]
pub struct ProxyRow {
    #[diesel(sql_type = Text)]
    pub id: String,
    #[serde(rename = "type")]
    #[diesel(sql_type = Text)]
    pub kind: String,
    #[diesel(sql_type = Text)]
    pub host: String,
    #[diesel(sql_type = Integer)]
    pub port: i32,
    #[diesel(sql_type = Text)]
    pub user_name: String,
    #[diesel(sql_type = Text)]
    pub password: String,
    #[diesel(sql_type = Nullable<BigInt>)]
    pub latency_ms: Option<i64>,
    /// 最近一次测试完成时间（Unix 秒），包含失败的测试。
    #[diesel(sql_type = Nullable<BigInt>)]
    pub tested_at: Option<i64>,
    #[diesel(sql_type = Nullable<Text>)]
    pub exit_ip: Option<String>,
    #[diesel(sql_type = Nullable<Text>)]
    pub exit_location: Option<String>,
    /// 保存 IP-API 原始 JSON，接口按对象返回，避免丢失扩展字段。
    #[serde(serialize_with = "serialize_exit_details")]
    #[diesel(sql_type = Nullable<Text>)]
    pub exit_details: Option<String>,
    /// 创建时间（Unix 秒）；旧记录无法恢复时为空。
    #[diesel(sql_type = Nullable<BigInt>)]
    pub created_at: Option<i64>,
    #[serde(skip)]
    #[diesel(sql_type = Text)]
    pub revision: String,
}

/// 列表额外返回绑定账号数量，实时统计而非保存计数。
#[derive(Serialize)]
pub struct ProxyListItem {
    #[serde(flatten)]
    pub proxy: ProxyRow,
    pub account_count: i64,
}

#[derive(Serialize)]
pub struct ProxyTestResult {
    #[serde(flatten)]
    pub probe: ProxyProbeResult,
    pub tested_at: i64,
}

fn serialize_exit_details<S: serde::Serializer>(
    value: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value
        .as_deref()
        .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
        .serialize(serializer)
}

impl ProxyRow {
    fn input(&self) -> ProxyInput {
        ProxyInput {
            kind: self.kind.clone(),
            host: self.host.clone(),
            port: self.port as u16,
            user_name: self.user_name.clone(),
            password: self.password.clone(),
        }
    }
}

type Clients = (Client, Client);

/// 代理配置、客户端缓存及测试结果。上游默认测试入口由 `raycast/proxy.rs` 提供。
pub struct ProxyStore {
    db: Db,
    clients: Mutex<HashMap<(String, String, Duration), Clients>>,
}

fn sql_error(error: diesel::result::Error) -> GatewayError {
    GatewayError::Internal(format!("proxy store: {error}"))
}

/// 旧代理 ID 由 new_ulid 生成，前 10 位包含创建时的毫秒时间戳。
fn creation_time_from_id(id: &str) -> Option<i64> {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    if id.len() != 26 || !id.bytes().all(|byte| ALPHABET.contains(&byte)) {
        return None;
    }
    let millis = id.bytes().take(10).try_fold(0u64, |value, byte| {
        let digit = ALPHABET.iter().position(|candidate| *candidate == byte)?;
        Some((value << 5) | digit as u64)
    })?;
    (millis <= 0xFFFF_FFFF_FFFF).then_some((millis / 1000) as i64)
}

impl ProxyStore {
    pub fn new(db: Db) -> Result<Self, String> {
        blocking(|| -> QueryResult<()> {
            let mut conn = db.lock();
            conn.batch_execute(
                "CREATE TABLE IF NOT EXISTS proxies (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, host TEXT NOT NULL, port INTEGER NOT NULL,
                user_name TEXT NOT NULL, password TEXT NOT NULL, latency_ms INTEGER,
                created_at INTEGER, tested_at INTEGER, exit_ip TEXT, exit_location TEXT, exit_details TEXT,
                revision TEXT NOT NULL
            );",
            )?;
            #[derive(QueryableByName)]
            struct Column {
                #[diesel(sql_type = Text)]
                name: String,
            }
            let columns =
                diesel::sql_query("PRAGMA table_info(proxies)").load::<Column>(&mut *conn)?;
            if !columns.iter().any(|column| column.name == "tested_at") {
                conn.batch_execute("ALTER TABLE proxies ADD COLUMN tested_at INTEGER;")?;
            }
            if !columns.iter().any(|column| column.name == "exit_ip") {
                conn.batch_execute("ALTER TABLE proxies ADD COLUMN exit_ip TEXT;")?;
            }
            if !columns.iter().any(|column| column.name == "exit_location") {
                conn.batch_execute("ALTER TABLE proxies ADD COLUMN exit_location TEXT;")?;
            }
            if !columns.iter().any(|column| column.name == "exit_details") {
                conn.batch_execute("ALTER TABLE proxies ADD COLUMN exit_details TEXT;")?;
            }
            if !columns.iter().any(|column| column.name == "created_at") {
                conn.transaction::<_, diesel::result::Error, _>(|conn| {
                    conn.batch_execute("ALTER TABLE proxies ADD COLUMN created_at INTEGER;")?;
                    let rows = diesel::sql_query("SELECT * FROM proxies").load::<ProxyRow>(conn)?;
                    for row in rows {
                        if let Some(created_at) = creation_time_from_id(&row.id) {
                            diesel::sql_query("UPDATE proxies SET created_at=? WHERE id=?")
                                .bind::<BigInt, _>(created_at)
                                .bind::<Text, _>(&row.id)
                                .execute(conn)?;
                        }
                    }
                    Ok(())
                })?;
            }
            Ok(())
        })
        .map_err(|e| format!("create proxies: {e}"))?;
        Ok(Self {
            db,
            clients: Mutex::new(HashMap::new()),
        })
    }

    /// 账号卡片的代理地址，批量查询，不包含代理认证凭据。
    pub fn connection_labels(&self) -> Result<HashMap<String, String>, GatewayError> {
        #[derive(QueryableByName)]
        struct Label {
            #[diesel(sql_type = Text)]
            id: String,
            #[diesel(sql_type = Text)]
            kind: String,
            #[diesel(sql_type = Text)]
            host: String,
            #[diesel(sql_type = Integer)]
            port: i32,
        }
        blocking(|| {
            let rows = diesel::sql_query("SELECT id,kind,host,port FROM proxies")
                .load::<Label>(&mut *self.db.read())
                .map_err(sql_error)?;
            Ok(rows
                .into_iter()
                .map(|row| {
                    let host = if row.host.contains(':') && !row.host.starts_with('[') {
                        format!("[{}]", row.host)
                    } else {
                        row.host
                    };
                    (row.id, format!("{}://{}:{}", row.kind, host, row.port))
                })
                .collect())
        })
    }

    pub fn list(&self) -> Result<Vec<ProxyListItem>, GatewayError> {
        blocking(|| {
            self.db
                .read()
                .transaction::<_, diesel::result::Error, _>(|conn| {
                    let proxies = diesel::sql_query("SELECT * FROM proxies ORDER BY id")
                        .load::<ProxyRow>(conn)?;
                    #[derive(QueryableByName)]
                    struct AccountCount {
                        #[diesel(sql_type = Text)]
                        proxy: String,
                        #[diesel(sql_type = BigInt)]
                        count: i64,
                    }
                    let counts = diesel::sql_query(
                        "SELECT proxy, COUNT(*) AS count FROM accounts GROUP BY proxy",
                    )
                    .load::<AccountCount>(conn)?
                    .into_iter()
                    .map(|row| (row.proxy, row.count))
                    .collect::<HashMap<_, _>>();
                    Ok(proxies
                        .into_iter()
                        .map(|proxy| ProxyListItem {
                            account_count: counts.get(&proxy.id).copied().unwrap_or(0),
                            proxy,
                        })
                        .collect())
                })
                .map_err(sql_error)
        })
    }

    pub fn get(&self, id: &str) -> Result<ProxyRow, GatewayError> {
        blocking(|| {
            diesel::sql_query("SELECT * FROM proxies WHERE id = ?")
                .bind::<Text, _>(id)
                .get_result(&mut *self.db.lock())
                .optional()
                .map_err(sql_error)?
                .ok_or_else(|| GatewayError::NotFound("代理不存在".into()))
        })
    }

    pub fn save(&self, id: Option<&str>, input: ProxyInput) -> Result<ProxyRow, GatewayError> {
        let input = input.validated()?;
        // Validate construction before committing; credentials never enter error text.
        input.client(PROXY_VALIDATION_TIMEOUT, super::Transport::ChatFetch)?;
        let key = id.map(str::to_owned).unwrap_or_else(new_ulid);
        let revision = new_ulid();
        blocking(|| {
            let mut conn = self.db.lock();
            let sql = if id.is_some() {
                "UPDATE proxies SET kind=?,host=?,port=?,user_name=?,password=?,revision=?,latency_ms=NULL,tested_at=NULL,exit_ip=NULL,exit_location=NULL,exit_details=NULL WHERE id=?"
            } else {
                "INSERT INTO proxies (kind,host,port,user_name,password,revision,id,created_at) VALUES (?,?,?,?,?,?,?,?)"
            };
            let query = diesel::sql_query(sql)
                .bind::<Text, _>(&input.kind)
                .bind::<Text, _>(&input.host)
                .bind::<Integer, _>(i32::from(input.port))
                .bind::<Text, _>(&input.user_name)
                .bind::<Text, _>(&input.password)
                .bind::<Text, _>(&revision)
                .bind::<Text, _>(&key);
            let n = if id.is_some() {
                query.execute(&mut *conn)
            } else {
                query
                    .bind::<BigInt, _>(unix_secs() as i64)
                    .execute(&mut *conn)
            }
            .map_err(sql_error)?;
            if n == 0 {
                return Err(GatewayError::NotFound("代理不存在".into()));
            }
            Ok(())
        })?;
        self.clients
            .lock()
            .expect("proxy clients lock")
            .retain(|(id, _, _), _| id != &key);
        self.get(&key)
    }

    pub fn delete(&self, id: &str) -> Result<(), GatewayError> {
        blocking(|| {
            let mut conn = self.db.lock();
            #[derive(QueryableByName)]
            struct Count {
                #[diesel(sql_type = BigInt)]
                count: i64,
            }
            // Same connection lock as binding: checking and deleting cannot race.
            let count = diesel::sql_query("SELECT COUNT(*) AS count FROM accounts WHERE proxy = ?")
                .bind::<Text, _>(id)
                .get_result::<Count>(&mut *conn)
                .map_err(sql_error)?
                .count;
            if count > 0 {
                return Err(GatewayError::BadRequest(
                    "代理正在被账号使用，请先修改账号代理设置".into(),
                ));
            }
            if diesel::sql_query("DELETE FROM proxies WHERE id=?")
                .bind::<Text, _>(id)
                .execute(&mut *conn)
                .map_err(sql_error)?
                == 0
            {
                return Err(GatewayError::NotFound("代理不存在".into()));
            }
            Ok(())
        })?;
        self.clients
            .lock()
            .expect("proxy clients lock")
            .retain(|(key, _, _), _| key != id);
        Ok(())
    }

    pub fn set_account_proxy(&self, email: &str, proxy: &str) -> Result<(), GatewayError> {
        self.set_account_proxy_options(email, proxy, None)
    }

    pub fn set_account_proxy_options(
        &self,
        email: &str,
        proxy: &str,
        fallback_direct: Option<bool>,
    ) -> Result<(), GatewayError> {
        blocking(|| {
            let mut conn = self.db.lock();
            if proxy != "direct"
                && diesel::sql_query("SELECT * FROM proxies WHERE id=?")
                    .bind::<Text, _>(proxy)
                    .get_result::<ProxyRow>(&mut *conn)
                    .optional()
                    .map_err(sql_error)?
                    .is_none()
            {
                return Err(GatewayError::BadRequest("代理不存在".into()));
            }
            if diesel::sql_query("UPDATE accounts SET proxy=?, proxy_fallback_direct=CASE WHEN ?='direct' THEN 0 ELSE COALESCE(?, proxy_fallback_direct) END, updated_at=? WHERE email=?")
                .bind::<Text, _>(proxy)
                .bind::<Text, _>(proxy)
                .bind::<Nullable<Integer>, _>(fallback_direct.map(i32::from))
                .bind::<Text, _>(crate::util::unix_secs().to_string())
                .bind::<Text, _>(email)
                .execute(&mut *conn)
                .map_err(sql_error)?
                == 0
            {
                return Err(GatewayError::NotFound("账号不存在".into()));
            }
            Ok(())
        })
    }

    pub fn clients(&self, id: &str, timeout: Duration) -> Result<Clients, GatewayError> {
        self.clients_with_revision(id, timeout)
            .map(|(_, clients)| clients)
    }

    pub(crate) fn clients_with_revision(
        &self,
        id: &str,
        timeout: Duration,
    ) -> Result<(String, Clients), GatewayError> {
        let row = self.get(id)?;
        let key = (row.id.clone(), row.revision.clone(), timeout);
        let mut cache = self.clients.lock().expect("proxy clients lock");
        if let Some(clients) = cache.get(&key) {
            return Ok((row.revision, clients.clone()));
        }
        let input = row.input();
        let clients = (
            input.client(timeout, super::Transport::Got)?,
            input.client(timeout, super::Transport::ChatFetch)?,
        );
        cache.insert(key, clients.clone());
        Ok((row.revision, clients))
    }

    /// 探测期间不持有数据库锁，写回时核对代理版本。
    pub(crate) async fn test_url(
        &self,
        id: &str,
        timeout: Duration,
        target: ProbeTarget<'_>,
    ) -> Result<ProxyTestResult, GatewayError> {
        let row = self.get(id)?;
        let result = target.probe(&row.input(), id, timeout).await;
        let tested_at = unix_secs() as i64;
        let exit_details = result
            .as_ref()
            .ok()
            .and_then(|probe| probe.exit_details.as_ref())
            .map(serde_json::Value::to_string);
        // 连通性失败仅更新测试时间；成功时保存本次出口，查询失败时出口为空。
        let n = blocking(|| {
            let mut conn = self.db.lock();
            match &result {
                Ok(probe) => diesel::sql_query("UPDATE proxies SET latency_ms=?,exit_ip=?,exit_location=?,exit_details=?,tested_at=? WHERE id=? AND revision=?")
                    .bind::<BigInt, _>(probe.latency_ms)
                    .bind::<Nullable<Text>, _>(probe.exit_ip.as_deref())
                    .bind::<Nullable<Text>, _>(probe.exit_location.as_deref())
                    .bind::<Nullable<Text>, _>(exit_details.as_deref())
                    .bind::<BigInt, _>(tested_at)
                    .bind::<Text, _>(id)
                    .bind::<Text, _>(&row.revision)
                    .execute(&mut *conn),
                Err(_) => diesel::sql_query("UPDATE proxies SET tested_at=? WHERE id=? AND revision=?")
                    .bind::<BigInt, _>(tested_at)
                    .bind::<Text, _>(id)
                    .bind::<Text, _>(&row.revision)
                    .execute(&mut *conn),
            }.map_err(sql_error)
        }).inspect_err(|error| {
            crate::trace_warn!("proxy-test", "test result save failed proxy={} error={}", id, error);
        })?;
        if n == 0 {
            crate::trace_warn!(
                "proxy-test",
                "proxy modified or deleted during test, result not saved proxy={}",
                id
            );
            return Err(GatewayError::BadRequest(
                "测试期间代理已修改或删除，请重新测试".into(),
            ));
        }
        let probe = result?;
        crate::trace_info!(
            "proxy-test",
            "test completed, latency, exit and tested_at saved proxy={} latency={}ms tested_at={}",
            id,
            probe.latency_ms,
            tested_at
        );
        Ok(ProxyTestResult { probe, tested_at })
    }

    /// 优先返回测试快照；旧记录按已保存的 IP 补查详情，避免轮换出口导致 IP 不一致。
    pub async fn exit_details(
        &self,
        id: &str,
        timeout: Duration,
    ) -> Result<serde_json::Value, GatewayError> {
        let row = self.get(id)?;
        if let Some(details) = row
            .exit_details
            .as_deref()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
        {
            return Ok(details);
        }
        let ip = row
            .exit_ip
            .as_deref()
            .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
            .ok_or_else(|| GatewayError::BadRequest("暂无出口 IP，请先测试代理".into()))?
            .to_string();
        let client = row.input().client(timeout, super::Transport::ChatFetch)?;
        let exit =
            probe::query_exit(&client, id, timeout, &format!("{IP_API_JSON_URL}/{ip}")).await?;
        if exit.ip != ip {
            return Err(GatewayError::Upstream {
                status: 502,
                message: "出口详情返回的 IP 与查询 IP 不一致".into(),
            });
        }
        let n = blocking(|| {
            diesel::sql_query("UPDATE proxies SET exit_details=? WHERE id=? AND revision=? AND exit_ip=? AND exit_details IS ?")
                .bind::<Text, _>(exit.details.to_string())
                .bind::<Text, _>(id)
                .bind::<Text, _>(&row.revision)
                .bind::<Text, _>(row.exit_ip.as_deref().unwrap_or_default())
                .bind::<Nullable<Text>, _>(row.exit_details.as_deref())
                .execute(&mut *self.db.lock())
                .map_err(sql_error)
        })?;
        if n == 0 {
            return Err(GatewayError::BadRequest(
                "出口信息已更新，请重新打开详情".into(),
            ));
        }
        Ok(exit.details)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/proxies/store.rs"]
mod tests;
