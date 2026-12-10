//! `/v1/vision` — Vision 日志查询(列表 / 详情含图片 / 删除)。
use axum::Json;
use axum::extract::State;
use axum::response::IntoResponse;
use serde::Deserialize;

use crate::core::page::page_params;
use crate::error::GatewayError;
use crate::server::state::SharedState;
use crate::vision::wire::VisionDetail;

/// `POST /v1/vision/list` 请求体。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListParams {
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    /// `vision`(识图)/ `generation`(生图),空或不传 = 全部。
    pub kind: Option<String>,
    pub account_email: Option<String>,
    pub request_id: Option<String>,
}

impl ListParams {
    /// kind 是两个值的封闭集合,拼错直接 400 而不是静默空列表。
    fn validated_kind(&self) -> Result<Option<&str>, GatewayError> {
        match self.kind.as_deref().unwrap_or("") {
            "" => Ok(None),
            k @ ("vision" | "generation") => Ok(Some(k)),
            other => Err(GatewayError::BadRequest(format!(
                "invalid kind '{other}': must be 'vision' or 'generation'"
            ))),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetailParams {
    pub content_hash: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteParams {
    pub id: i64,
}

/// `POST /v1/vision/list` — 分页查询(按 id 倒序)。
pub async fn list(
    State(state): State<SharedState>,
    Json(params): Json<ListParams>,
) -> Result<axum::response::Response, GatewayError> {
    let result = state
        .vision
        .list(
            page_params(params.page, params.page_size)?,
            params.validated_kind()?,
            params.account_email.as_deref(),
            params.request_id.as_deref(),
        )
        .map_err(GatewayError::Internal)?;
    Ok(Json(result).into_response())
}

/// `POST /v1/vision/detail` — 元数据 + 图片 data URL;不存在 404,文件丢失
/// 时 `image_data_url` 为 null。`ref_count` 为共享同一图片的记录总数(>1
/// 时详情展示的是最近一行)。
pub async fn detail(
    State(state): State<SharedState>,
    Json(params): Json<DetailParams>,
) -> Result<Json<VisionDetail>, GatewayError> {
    let Some((entry, data_url, ref_count)) = state
        .vision
        .detail_by_hash(&params.content_hash)
        .map_err(GatewayError::Internal)?
    else {
        return Err(GatewayError::NotFound(format!(
            "no vision image {}",
            params.content_hash
        )));
    };
    Ok(Json(VisionDetail {
        entry,
        image_data_url: data_url,
        ref_count,
    }))
}

/// `POST /v1/vision/delete` — 删除一条记录;最后一行引用被删时连文件删除。
pub async fn delete(
    State(state): State<SharedState>,
    Json(params): Json<DeleteParams>,
) -> Result<axum::response::Response, GatewayError> {
    let deleted = state
        .vision
        .delete(params.id)
        .map_err(GatewayError::Internal)?;
    if !deleted {
        return Err(GatewayError::NotFound(format!(
            "no vision log {}",
            params.id
        )));
    }
    Ok(Json(serde_json::json!({"deleted": true})).into_response())
}
