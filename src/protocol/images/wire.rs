use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Keep the original field values so validation can name every unsupported or mistyped parameter.
#[derive(Deserialize)]
pub struct GenerateRequest {
    #[serde(default)]
    pub(super) model: Value,
    #[serde(default)]
    pub(super) prompt: Value,
    #[serde(flatten)]
    pub(super) options: Map<String, Value>,
}

#[derive(Serialize)]
pub struct ImagesResponse<'a> {
    pub created: u64,
    pub data: [GeneratedImage<'a>; 1],
}

#[derive(Serialize)]
pub struct GeneratedImage<'a> {
    #[serde(
        rename = "b64_json",
        serialize_with = "super::outbound::serialize_base64"
    )]
    pub(super) bytes: &'a [u8],
}
