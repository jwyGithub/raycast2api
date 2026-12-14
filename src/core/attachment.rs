//! Inbound image attachment extraction shared by all three protocol adapters.
//!
//! Clients send images as either inline `data:` URLs (OpenAI `image_url`,
//! Responses `input_image`) or base64/url sources (Anthropic `image.source`).
//! [`from_url_reference`] and [`from_base64`] produce canonical [`Attachment`]s.
//! The dispatcher downloads remote images after account selection and adds an
//! omission placeholder when an image cannot be attached.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::core::message::Attachment;
use crate::util::unix_secs;

/// Resolve one inbound image reference (OpenAI/Anthropic/Responses all funnel
/// here): a `data:` URL decodes inline; an `https://` URL becomes a
/// [`Attachment::Remote`] placeholder the account dispatcher fetches; anything else
/// is unsupported and returns `None` (caller drops it).
pub fn from_url_reference(url: &str) -> Option<Attachment> {
    if let Some(attachment) = resolve_data_url(url) {
        return Some(attachment);
    }
    let url = url.trim();
    if url.starts_with("https://") {
        return Some(Attachment::Remote {
            url: url.to_string(),
        });
    }
    None
}

/// Media types the Raycast upstream accepts on vision-capable models
/// (`abilities.vision.formats`, reverse-engineered from the client bundle).
pub const VISION_FORMATS: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// Hard cap for a single fetched remote image (16 MiB body limit already
/// bounds inline base64; remote fetches need their own bound).
pub(crate) const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// Decode an inline `data:<mime>;base64,<payload>` URL into an attachment.
/// Returns `None` for non-data URLs (callers handle those separately) and for
/// undecodable payloads.
pub fn resolve_data_url(url: &str) -> Option<Attachment> {
    let rest = url.strip_prefix("data:")?;
    let (media_type, payload) = rest.split_once(',')?;
    // The mimetype portion runs up to the ';' parameter separator; tolerate a
    // bare `data:image/png,` form too (non-base64 in-media payloads are
    // unsupported by every real client, so treat the rest as base64).
    let media_type = media_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    if !media_type.starts_with("image/") {
        return None;
    }
    let data = BASE64.decode(payload.trim()).ok()?;
    Some(Attachment::Inline { media_type, data })
}

/// Build an attachment from an Anthropic-style explicit base64 source.
pub fn from_base64(media_type: &str, data: &str) -> Option<Attachment> {
    if !media_type.starts_with("image/") {
        return None;
    }
    let data = BASE64.decode(data.trim()).ok()?;
    Some(Attachment::Inline {
        media_type: media_type.to_string(),
        data,
    })
}

/// 使用已选账号的客户端下载远程图片；仅账号允许回退时才包含直连客户端。
/// 下载失败返回 None，由调度器添加图片省略占位文本。
pub async fn fetch_url(clients: &[reqwest::Client], url: &str) -> Option<Attachment> {
    if !url.starts_with("https://") {
        return None;
    }
    let started = std::time::Instant::now();
    for client in clients {
        let result = async {
            let response = client
                .get(url)
                .timeout(std::time::Duration::from_secs(30))
                .send()
                .await?
                .error_for_status()?;
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            let bytes = read_image_bytes(response, Some(MAX_IMAGE_BYTES)).await?;
            Ok::<_, reqwest::Error>((content_type, bytes))
        }
        .await;
        match result {
            Ok((content_type, Some(bytes))) => {
                // Sniff the type when the server sends a generic/missing one; the
                // magic-byte check doubles as validation that it is actually an image.
                let media_type = sniff(&content_type, &bytes)?;
                crate::trace_info!(
                    "attachment",
                    "remote image fetched bytes={} elapsed={}ms",
                    bytes.len(),
                    started.elapsed().as_millis()
                );
                return Some(Attachment::Inline {
                    media_type,
                    data: bytes,
                });
            }
            Ok((_, None)) => {
                crate::trace_warn!(
                    "attachment",
                    "remote image exceeds the {} byte fetch limit",
                    MAX_IMAGE_BYTES
                );
                return None;
            }
            Err(error) => {
                crate::trace_warn!(
                    "attachment",
                    "remote image fetch failed: {}",
                    crate::error::error_chain(&error)
                );
            }
        }
    }
    None
}

/// Return None as soon as a decoded image body exceeds the consumer's byte limit.
pub(crate) async fn read_image_bytes(
    response: reqwest::Response,
    limit: Option<usize>,
) -> reqwest::Result<Option<Vec<u8>>> {
    use futures_util::StreamExt;
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if limit.is_some_and(|max| chunk.len() > max - bytes.len()) {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

/// Resolve the media type from a Content-Type header with byte-sniffing
/// fallback. `None` when the bytes are not a recognizable image.
fn sniff(declared: &str, bytes: &[u8]) -> Option<String> {
    if VISION_FORMATS.contains(&declared) {
        return Some(declared.to_string());
    }
    // PNG: 89 50 4E 47; JPEG: FF D8 FF; GIF: "GIF8"; WEBP: RIFF....WEBP.
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Some("image/png".into());
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg".into());
    }
    if bytes.starts_with(b"GIF8") {
        return Some("image/gif".into());
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp".into());
    }
    None
}

/// A synthetic filename for the `ai/files` upload body. The real client sends
/// the attachment's display name; the gateway has none, so it derives one from
/// the media type. Deterministic per content hash + time so retries with the
/// same image reuse the cache key cleanly.
pub fn upload_filename(media_type: &str, data: &[u8]) -> String {
    use md5::Digest;
    let mut hasher = md5::Md5::new();
    hasher.update(data);
    hasher.update(unix_secs().to_be_bytes());
    let ext = media_type.strip_prefix("image/").unwrap_or("bin");
    format!("image-{}.{ext}", hex::encode(&hasher.finalize()[..4]))
}

/// The checksum field of the `ai/files` upload body: md5 of the raw bytes,
/// base64-encoded (Rails ActiveStorage convention, confirmed in the bundle).
pub fn upload_checksum(data: &[u8]) -> String {
    use base64::engine::general_purpose::STANDARD as B64;
    use md5::Digest;
    let mut hasher = md5::Md5::new();
    hasher.update(data);
    B64.encode(hasher.finalize())
}

#[cfg(test)]
#[path = "../../tests/unit/core/attachment.rs"]
mod tests;
