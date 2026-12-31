//! `/v1/accounts` — 账号池的查看、新增/更新、删除与手动额度刷新。

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use crate::account::store::{AccountRow, AccountStore, UpsertOutcome};
use crate::account::wire::{AccountRecord, AccountView, mask_token};
use crate::core::page::{Page, page_params};
use crate::error::GatewayError;
use crate::server::state::SharedState;

/// `POST /v1/accounts/create` 的请求体,支持单账号或账号数组。
#[derive(Deserialize)]
#[serde(untagged)]
pub enum UpsertRequest {
    One(AccountRecord),
    Many(Vec<AccountRecord>),
}

#[derive(Serialize)]
#[serde(untagged)]
pub enum UpsertResponse {
    One { result: &'static str },
    Many { results: Vec<&'static str> },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountListParams {
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmailRequest {
    pub email: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteParams {
    pub email: Option<String>,
    pub status: Option<String>,
}

/// `POST /v1/accounts/list` — 默认返回第一页,每页 10 个账号。
pub async fn list(
    State(state): State<SharedState>,
    Json(params): Json<AccountListParams>,
) -> Result<Json<Page<AccountView>>, GatewayError> {
    let (page, page_size) = page_params(params.page, params.page_size)?;
    let page = state
        .accounts
        .list_page(page, page_size, params.status.as_deref())?;
    let proxy_labels = state.proxies.connection_labels()?;
    Ok(Json(Page::new(
        page.items
            .into_iter()
            .map(|row| account_view(row, &proxy_labels))
            .collect(),
        page.total,
        page.page,
        page.page_size,
    )))
}

fn account_view(row: AccountRow, proxy_labels: &HashMap<String, String>) -> AccountView {
    let proxy_config = if row.proxy == "direct" {
        "direct".into()
    } else {
        proxy_labels
            .get(&row.proxy)
            .cloned()
            .unwrap_or_else(|| "代理不可用".into())
    };
    AccountView {
        email: row.email,
        tag: row.tag,
        // 只露前 8 位:够核对注册/网关是否一致,不泄露全值。
        device_id: row
            .device_id
            .as_deref()
            .map(|id| id.chars().take(8).collect::<String>() + "…"),
        access_token: mask_token(&row.access_token),
        available: row.available,
        use_status: row.use_status,
        proxy: row.proxy,
        proxy_config,
        proxy_fallback_direct: row.proxy_fallback_direct,
        unavailable_reason: row.unavailable_reason,
        obtained_at: row.obtained_at,
        has_pro_features: row.has_pro_features,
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

#[derive(serde::Deserialize)]
pub struct ExportParams {
    email: Option<String>,
}

/// GET /v1/accounts/export — 导出可直接导入的账号凭据;带 `?email=` 时只导出该账号。
pub async fn export(
    State(state): State<SharedState>,
    Query(params): Query<ExportParams>,
) -> Result<Json<Vec<AccountRecord>>, GatewayError> {
    Ok(Json(
        state.accounts.export_records(params.email.as_deref())?,
    ))
}

/// `POST /v1/accounts/detail` — 查询单个账号详情。
pub async fn detail(
    State(state): State<SharedState>,
    Json(request): Json<EmailRequest>,
) -> Result<Json<AccountView>, GatewayError> {
    let row = state.accounts.get(&request.email)?.ok_or_else(|| {
        GatewayError::NotFound(format!("no account with email {}", request.email))
    })?;
    Ok(Json(account_view(row, &state.proxies.connection_labels()?)))
}

/// `POST /v1/accounts/create` — 新增或更新账号(按 email upsert)。
pub async fn create(
    State(state): State<SharedState>,
    Json(request): Json<UpsertRequest>,
) -> Result<Json<UpsertResponse>, GatewayError> {
    match request {
        UpsertRequest::One(record) => {
            record.validate_device_id()?;
            Ok(Json(UpsertResponse::One {
                result: upsert_result(&state.accounts, &record)?,
            }))
        }
        UpsertRequest::Many(records) => {
            if records.iter().any(|record| record.email().is_none()) {
                return Err(GatewayError::BadRequest(
                    "every account entry must contain user.email".into(),
                ));
            }
            for record in &records {
                record.validate_device_id()?;
            }
            let results = records
                .iter()
                .map(|record| upsert_result(&state.accounts, record))
                .collect::<Result<_, _>>()?;
            Ok(Json(UpsertResponse::Many { results }))
        }
    }
}

fn upsert_result(
    accounts: &AccountStore,
    record: &AccountRecord,
) -> Result<&'static str, GatewayError> {
    Ok(match accounts.upsert(record)? {
        UpsertOutcome::Inserted => "inserted",
        UpsertOutcome::Updated => "updated",
        UpsertOutcome::Unchanged => "unchanged",
    })
}

/// `POST /v1/accounts/delete` — 按邮箱或状态删除;邮箱与状态同时传入时须同时匹配。
pub async fn delete(
    State(state): State<SharedState>,
    Json(request): Json<DeleteParams>,
) -> Result<StatusCode, GatewayError> {
    let deleted = state
        .accounts
        .delete(request.email.as_deref(), request.status.as_deref())?;
    if request.email.is_none() || deleted > 0 {
        Ok(StatusCode::OK)
    } else {
        let message = match request.status {
            Some(status) => format!(
                "no account with email {} and status {status}",
                request.email.as_deref().unwrap_or_default()
            ),
            None => format!(
                "no account with email {}",
                request.email.as_deref().unwrap_or_default()
            ),
        };
        Err(GatewayError::NotFound(message))
    }
}

/// `POST /v1/accounts/restore` — 手动恢复账号:清冷却 + 置可用,
/// 并实时查一次上游验证。适用于已处理完封禁原因(如确认邮箱)的账号,
/// 不用等冷却自然到期。
///
/// 返回恢复后的账号视图;上游查询失败不阻塞恢复(冷却已清,下一个刷新
/// 周期会更新状态),只把错误附在响应里。
pub async fn restore(
    State(state): State<SharedState>,
    Json(request): Json<EmailRequest>,
) -> Result<Response, GatewayError> {
    let (row, upstream_note) =
        crate::account::service::restore(&state.accounts, &state.dispatcher.client, &request.email)
            .await?;
    let mut view = account_view(row, &state.proxies.connection_labels()?);
    view.unavailable_reason = upstream_note.clone();
    // note 不该污染 available 语义:查询成功时 reason 已是 None。
    Ok(Json(view).into_response())
}

/// `POST /v1/accounts/refresh` — 刷新指定账号额度。
pub async fn refresh(
    State(state): State<SharedState>,
    Json(request): Json<EmailRequest>,
) -> Result<Json<AccountView>, GatewayError> {
    crate::account::quota_refresh::refresh_one(
        &state.accounts,
        &state.dispatcher.client,
        &request.email,
    )
    .await?;
    let row = state.accounts.get(&request.email)?.ok_or_else(|| {
        GatewayError::NotFound(format!("no account with email {}", request.email))
    })?;
    Ok(Json(account_view(row, &state.proxies.connection_labels()?)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsRequest {
    pub email: String,
    pub use_status: Option<String>,
    pub proxy: Option<String>,
    pub proxy_fallback_direct: Option<bool>,
}

pub async fn settings(
    State(state): State<SharedState>,
    Json(request): Json<SettingsRequest>,
) -> Result<Json<AccountView>, GatewayError> {
    // Validate before either mutation; each UI action updates one setting.
    if request.use_status.is_some() == request.proxy.is_some()
        || (request.proxy_fallback_direct.is_some() && request.proxy.is_none())
    {
        return Err(GatewayError::BadRequest(
            "provide either use_status or proxy".into(),
        ));
    }
    if let Some(status) = request.use_status {
        state.accounts.set_use_status(&request.email, &status)?;
    }
    if let Some(proxy) = request.proxy {
        state.proxies.set_account_proxy_options(
            &request.email,
            &proxy,
            request.proxy_fallback_direct,
        )?;
    }
    let row = state
        .accounts
        .get(&request.email)?
        .ok_or_else(|| GatewayError::NotFound("account not found".into()))?;
    Ok(Json(account_view(row, &state.proxies.connection_labels()?)))
}
