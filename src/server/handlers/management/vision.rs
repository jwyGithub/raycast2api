//! `/v1/vision` — Vision 日志查询(列表 / 详情含图片 / 删除)。
use axum::Json;
use axum::extract::{Path, State};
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
/// 时 `image_data_url` 为 null。
pub async fn detail(
    State(state): State<SharedState>,
    Json(params): Json<DetailParams>,
) -> Result<Json<VisionDetail>, GatewayError> {
    let Some((entry, data_url)) = state
        .vision
        .detail_by_hash(&params.content_hash)
        .map_err(GatewayError::Internal)?
    else {
        return Err(GatewayError::NotFound(format!(
            "no vision image {}",
            params.content_hash
        )));
    };
    let reference_images = if entry.kind == "generation" {
        state
            .vision
            .references_for_request(&entry.request_id)
            .map_err(GatewayError::Internal)?
    } else {
        Vec::new()
    };
    Ok(Json(VisionDetail {
        entry,
        image_data_url: data_url,
        reference_images,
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

/// A workbench preview is read from Vision through the same dashboard authentication as its metadata.
pub async fn image(
    State(state): State<SharedState>,
    Path(hash): Path<String>,
) -> Result<axum::response::Response, GatewayError> {
    use axum::http::header::{
        CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
    };
    let image = state
        .vision
        .image_by_hash(&hash)
        .map_err(GatewayError::Internal)?
        .and_then(|(_, image)| image)
        .ok_or_else(|| GatewayError::NotFound("图片已删除或文件不存在".into()))?;
    let media_type = match image.media_type.as_str() {
        "image/png" | "image/webp" | "image/gif" | "image/jpeg" | "image/jpg" | "image/avif"
        | "image/svg+xml" => image.media_type.as_str(),
        _ => "application/octet-stream",
    };
    Ok((
        [
            (CONTENT_TYPE, media_type),
            (CACHE_CONTROL, "private, no-store"),
            (X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (CONTENT_SECURITY_POLICY, "default-src 'none'; sandbox"),
        ],
        image.bytes,
    )
        .into_response())
}
