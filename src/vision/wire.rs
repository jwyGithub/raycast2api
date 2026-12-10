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
}

/// 详情:列表行 + 图片 data URL(直接可放进 `<img src>`)。
/// `ref_count` 是共享该图片文件(hash)的记录总数 —— 详情展示的元数据
/// 只是最近一行,多行时面板会提示,删除需在列表按行操作。
#[derive(Debug, Serialize)]
pub struct VisionDetail {
    #[serde(flatten)]
    pub entry: VisionEntry,
    pub image_data_url: Option<String>,
    pub ref_count: i64,
}
