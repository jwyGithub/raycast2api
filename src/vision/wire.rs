//! Vision 日志的 wire 类型:列表行与详情(含 data URL 图片)。
use crate::storage::schema::vision_logs;
use diesel::{Queryable, Selectable};
use serde::Serialize;

/// 列表行:不含图片内容,只含元数据。
#[derive(Debug, Queryable, Selectable, Serialize)]
#[diesel(table_name = vision_logs)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
pub struct VisionEntry {
    pub id: i64,
    pub request_id: String,
    pub created_at: i64,
    pub account_email: String,
    pub requested_model: Option<String>,
    pub upstream_model: Option<String>,
    /// `vision`(识图)或 `generation`(生图)。
    pub kind: String,
    /// 生图:`gpt_image` 工具的 arguments(JSON 字符串);识图为 None。
    pub arguments: Option<String>,
    pub media_type: String,
    pub image_size: i64,
    /// 图片文件的 sha256 前 16 字节 hex;查看接口用它寻址。
    pub content_hash: String,
    /// 识图:本轮是否命中 fileId 缓存(未重新上传)。生图恒为 false。
    pub cache_hit: bool,
    /// 识图:该请求响应 text 的截断(500 字)。agentic 工具调用轮多为
    /// 过渡语;单轮识图即完整回答。仅诊断参考。
    pub answer_preview: Option<String>,
    /// 生图:上游返回的原始图片 URL(下载前)。文件删除后地址仍可溯源。
    pub upstream_url: Option<String>,
}

/// 生图详情里附带的参考图元数据(来自同一 `request_id` 的 `kind = "vision"` 行);
/// 图片字节不内联 JSON,前端通过 `/v1/vision/images/{content_hash}` 按需拉取。
#[derive(Debug, Clone, PartialEq, Eq, Queryable, Selectable, Serialize)]
#[diesel(table_name = vision_logs)]
#[diesel(check_for_backend(diesel::sqlite::Sqlite))]
pub struct VisionReference {
    pub content_hash: String,
    pub media_type: String,
    pub image_size: i64,
}

/// 详情:列表行 + 图片 data URL(直接可放进 `<img src>`),生图记录额外附带
/// 同一请求使用的参考图列表(纯文生图为空表)。
#[derive(Debug, Serialize)]
pub struct VisionDetail {
    #[serde(flatten)]
    pub entry: VisionEntry,
    pub image_data_url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reference_images: Vec<VisionReference>,
}
