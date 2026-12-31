//! [`VisionStore`] 管理识图附件、生图参考图和生成结果。
//! 账号调度器记录附件与参考图，生图流程复用已下载的图片字节。
//! SQLite 保存元数据，图片按内容哈希去重。应用将图片目录设在账号数据库旁的 `vision/`。
//! 多条记录可以引用同一文件，图片记录保留到手动删除。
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
