use super::*;

// 1x1 PNG, base64 of the canonical 67-byte pixel.
const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

#[test]
fn data_url_decodes_media_type_and_bytes() {
    let url = format!("data:image/png;base64,{PNG_B64}");
    let attachment = resolve_data_url(&url).unwrap();
    let Attachment::Inline { media_type, data } = attachment else {
        panic!("expected inline attachment");
    };
    assert_eq!(media_type, "image/png");
    assert!(data.starts_with(&[0x89, b'P', b'N', b'G']));
}

#[test]
fn data_url_rejects_non_image_and_bad_base64() {
    assert!(resolve_data_url("data:text/plain;base64,aGk=").is_none());
    assert!(resolve_data_url("data:image/png;base64,%%%").is_none());
    assert!(resolve_data_url("https://example.com/x.png").is_none());
}

#[test]
fn url_reference_splits_inline_from_remote() {
    let inline = from_url_reference(&format!("data:image/png;base64,{PNG_B64}")).unwrap();
    assert!(matches!(inline, Attachment::Inline { .. }));
    let remote = from_url_reference("https://example.com/x.png").unwrap();
    assert!(matches!(remote, Attachment::Remote { .. }));
    // http:// (no TLS) is unsupported — the real client only ever
    // references https attachments.
    assert!(from_url_reference("http://example.com/x.png").is_none());
    assert!(from_url_reference("ftp://example.com/x.png").is_none());
}

#[test]
fn explicit_base64_source_validates_media_type() {
    let a = from_base64("image/jpeg", PNG_B64).unwrap();
    assert!(matches!(&a, Attachment::Inline { media_type, .. } if media_type == "image/jpeg"));
    assert!(from_base64("application/pdf", PNG_B64).is_none());
}

#[test]
fn sniff_recognizes_magic_bytes() {
    let png = BASE64.decode(PNG_B64).unwrap();
    assert_eq!(sniff("", &png).as_deref(), Some("image/png"));
    assert_eq!(
        sniff("application/octet-stream", &png).as_deref(),
        Some("image/png")
    );
    assert_eq!(
        sniff("binary", b"\xFF\xD8\xFFrest").as_deref(),
        Some("image/jpeg")
    );
    assert_eq!(sniff("", b"GIF89a..."), Some("image/gif".to_string()));
    assert_eq!(sniff("", b"RIFF1234WEBP"), Some("image/webp".to_string()));
    assert_eq!(sniff("", b"plain text"), None);
}

#[test]
fn upload_helpers_produce_stable_shapes() {
    let data = b"hello";
    // md5("hello") = 5d41402abc4b2a76b9719d911017c592 → base64
    assert_eq!(upload_checksum(data), "XUFAKrxLKna5cZ2REBfFkg==");
    let name = upload_filename("image/png", data);
    assert!(name.starts_with("image-") && name.ends_with(".png"));
}

#[tokio::test]
async fn image_byte_limit_is_checked_before_waiting_for_eof() {
    use axum::body::Bytes;
    use futures_util::{StreamExt, stream};
    use std::convert::Infallible;
    let chunks =
        stream::iter([Ok::<_, Infallible>(Bytes::from_static(b"12345"))]).chain(stream::pending());
    let response = reqwest::Response::from(axum::http::Response::new(reqwest::Body::wrap_stream(
        chunks,
    )));
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        read_image_bytes(response, Some(4)),
    )
    .await
    .expect("oversized chunk must stop the read")
    .unwrap();
    assert!(result.is_none());
    for limit in [Some(5), None] {
        let response =
            reqwest::Response::from(axum::http::Response::new(reqwest::Body::from("12345")));
        assert_eq!(
            read_image_bytes(response, limit).await.unwrap().unwrap(),
            b"12345"
        );
    }
}
