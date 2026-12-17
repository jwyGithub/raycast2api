//! Single-image generation input and the downloaded result shared by the protocols.
use base64::{Engine, engine::general_purpose::STANDARD};

use crate::core::message::Attachment;

pub struct ImagePrompt {
    pub model: String,
    pub prompt: String,
    /// 参考图(图生图):内联字节或远程 URL。空表 = 纯文生图。
    /// 真客户端同一场景:图片先 `ai/files` 上传,消息以
    /// `content.attachments:[{id, type:"file"}]` 引用(抓包 2026-12-17)。
    pub reference_images: Vec<Attachment>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageData {
    pub media_type: String,
    pub bytes: Vec<u8>,
}

impl ImageData {
    pub fn data_url(&self) -> String {
        let mut url = format!("data:{};base64,", self.media_type);
        url.reserve(self.bytes.len().div_ceil(3) * 4);
        STANDARD.encode_string(&self.bytes, &mut url);
        url
    }
}
