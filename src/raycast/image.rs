use super::constants::GENERATED_IMAGE_DOWNLOAD_TIMEOUT;

use crate::core::attachment::{MAX_IMAGE_BYTES, read_image_bytes};
use crate::core::image::ImageData;
use reqwest::Client;

use crate::error::GatewayError;

#[derive(Clone, Copy)]
pub(crate) enum ImageConsumer {
    Chat,
    Dashboard,
    OpenAiImages,
}

/// Fetch once on a successful channel. A body read error is terminal for both consumers.
pub(crate) async fn fetch_upstream_image(
    clients: &[Client],
    url: &str,
    consumer: ImageConsumer,
) -> Result<ImageData, GatewayError> {
    let limit = (!matches!(consumer, ImageConsumer::Dashboard)).then_some(MAX_IMAGE_BYTES);
    let mut last_error = GatewayError::Internal("no fetch channel configured".into());
    for client in clients {
        let response = match client
            .get(url)
            .timeout(GENERATED_IMAGE_DOWNLOAD_TIMEOUT)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                last_error = error.into();
                continue;
            }
        };
        let status = response.status();
        let failed = match consumer {
            ImageConsumer::Chat | ImageConsumer::OpenAiImages => !status.is_success(),
            ImageConsumer::Dashboard => status.is_client_error() || status.is_server_error(),
        };
        if failed {
            last_error = GatewayError::Upstream {
                status: match consumer {
                    ImageConsumer::Chat => status.as_u16(),
                    ImageConsumer::Dashboard | ImageConsumer::OpenAiImages => 502,
                },
                message: "image fetch failed".into(),
            };
            continue;
        }
        let mut media_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/png")
            .split(';')
            .next()
            .unwrap_or("image/png")
            .trim()
            .to_owned();
        if matches!(consumer, ImageConsumer::Chat) && !media_type.starts_with("image/") {
            return Err(GatewayError::Internal(format!(
                "generated image fetch returned non-image content type: {media_type}"
            )));
        }
        let bytes =
            read_image_bytes(response, limit)
                .await?
                .ok_or_else(|| GatewayError::Upstream {
                    status: 502,
                    message: format!(
                        "generated image exceeds the {MAX_IMAGE_BYTES}-byte inline cap"
                    ),
                })?;
        if matches!(consumer, ImageConsumer::OpenAiImages) {
            // GPT Image defaults to PNG. CDNs can serve it as application/octet-stream.
            if !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
                || !bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
            {
                return Err(GatewayError::Upstream {
                    status: 502,
                    message: "Image backend did not return a complete PNG.".into(),
                });
            }
            media_type = "image/png".into();
        }
        return Ok(ImageData { media_type, bytes });
    }
    Err(last_error)
}
