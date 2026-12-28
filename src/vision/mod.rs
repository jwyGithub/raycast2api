//! Vision 日志:识图 / 生图图片的元数据记录与图片文件落盘。
//!
//! 捕获点:
//! - 识图:`dispatcher::upload_attachments` 上传(或缓存命中)时记录;
//! - 生图:stream 层下载生成图转 data URL 时记录(字节已就绪,不二次下载)。
//!
//! 图片字节落磁盘(`store/vision/{content_hash}.{ext}`),DB 只存元数据;
//! 按 content_hash 去重 —— 同一会话同一张识图只存一份文件,多行可引用同一
//! 路径。全量保留,不做自动清理。
mod constants;
pub(crate) use constants::ANSWER_PREVIEW_CHARS;
pub mod store;
pub mod wire;

pub use store::{NewVisionLog, VisionStore};

use std::sync::Arc;

/// 由 dispatcher 在选号成功后挂到 upstream response extensions 上,stream 层
/// 取出生图记录所需上下文(账号、模型在选号后才确定)。
#[derive(Clone)]
pub struct VisionCapture {
    pub store: Arc<VisionStore>,
    pub capture_answer: bool,
    pub account_email: String,
    pub requested_model: String,
    pub upstream_model: String,
}

impl VisionCapture {
    pub(crate) fn record_generation(
        &self,
        request_id: &str,
        url: &str,
        arguments: Option<&str>,
        image: &crate::core::image::ImageData,
    ) -> Option<String> {
        self.store.record(NewVisionLog {
            request_id,
            account_email: &self.account_email,
            requested_model: Some(&self.requested_model),
            upstream_model: Some(&self.upstream_model),
            kind: "generation",
            arguments,
            media_type: &image.media_type,
            data: &image.bytes,
            cache_hit: false,
            upstream_url: Some(url),
        })
    }
}
