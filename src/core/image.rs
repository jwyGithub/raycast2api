//! Single-image generation input and the downloaded result shared by the protocols.
use base64::{Engine, engine::general_purpose::STANDARD};

pub struct ImagePrompt {
    pub model: String,
    pub prompt: String,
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
