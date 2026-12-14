use super::wire::{GeneratedImage, ImagesResponse};
use crate::core::image::ImageData;
use base64::{display::Base64Display, engine::general_purpose::STANDARD};
use serde::Serializer;

impl<'a> ImagesResponse<'a> {
    pub fn from_image(created: u64, image: &'a ImageData) -> Self {
        Self {
            created,
            data: [GeneratedImage {
                bytes: &image.bytes,
            }],
        }
    }
}

/// Encode into the JSON writer without allocating a second image-sized string.
pub(super) fn serialize_base64<S: Serializer>(
    bytes: &[u8],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&Base64Display::new(bytes, &STANDARD))
}
