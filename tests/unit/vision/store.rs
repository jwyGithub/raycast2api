use super::*;

fn store() -> VisionStore {
    let dir = std::env::temp_dir().join(format!(
        "r2a-vision-test-{}/{}",
        std::process::id(),
        crate::util::new_uuid()
    ));
    VisionStore::new(crate::storage::db::Db::open(":memory:").unwrap(), dir).unwrap()
}

#[test]
fn record_dedupes_file_and_lists_entries() {
    let s = store();
    let png = b"fake-png-bytes";
    s.record(NewVisionLog {
        request_id: "req-1",
        account_email: "a@x.com",
        requested_model: Some("gpt-4o"),
        upstream_model: Some("up-1"),
        kind: "vision",
        arguments: None,
        media_type: "image/png",
        data: png,
        cache_hit: true,
        upstream_url: None,
    });
    s.record(NewVisionLog {
        request_id: "req-2",
        account_email: "b@y.com",
        requested_model: Some("gpt-4o"),
        upstream_model: Some("up-1"),
        kind: "generation",
        arguments: Some(r#"{"prompt":"cat"}"#),
        media_type: "image/png",
        data: png,
        cache_hit: false,
        upstream_url: Some("https://ai-images.raycast.com/gpt-image-2.6-sunburst/x.png"),
    });

    let page = s.list((1, 10), None, None, None).unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.items[0].kind, "generation");
    assert_eq!(
        page.items[0].arguments.as_deref(),
        Some(r#"{"prompt":"cat"}"#)
    );
    assert!(!page.items[0].cache_hit && page.items[1].cache_hit);
    // upstream_url 往返:生图行带 URL,识图行为 NULL。
    assert_eq!(
        page.items[0].upstream_url.as_deref(),
        Some("https://ai-images.raycast.com/gpt-image-2.6-sunburst/x.png")
    );
    assert_eq!(page.items[1].upstream_url, None);
    // 同一图片只落一个文件。
    let hash = &page.items[0].content_hash;
    assert_eq!(&page.items[1].content_hash, hash);
    assert!(s.dir.join(format!("{hash}.png")).exists());

    let page = s.list((1, 10), Some("vision"), None, None).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].account_email, "a@x.com");
}

#[test]
fn detail_by_hash_roundtrip_and_missing_file() {
    let s = store();
    s.record(NewVisionLog {
        request_id: "req-1",
        account_email: "a@x.com",
        requested_model: None,
        upstream_model: None,
        kind: "vision",
        arguments: None,
        media_type: "image/png",
        data: b"hello",
        cache_hit: false,
        upstream_url: None,
    });
    let page = s.list((1, 10), None, None, None).unwrap();
    let hash = page.items[0].content_hash.clone();
    let (entry, data_url) = s.detail_by_hash(&hash).unwrap().unwrap();
    assert_eq!(entry.media_type, "image/png");
    assert!(data_url.unwrap().starts_with("data:image/png;base64,"));

    // 文件被外部删除:记录仍在,data_url 为 None。
    std::fs::remove_file(s.dir.join(format!("{hash}.png"))).unwrap();
    let (entry, data_url) = s.detail_by_hash(&hash).unwrap().unwrap();
    assert_eq!(entry.media_type, "image/png");
    assert!(data_url.is_none());
    assert!(s.detail_by_hash("../../etc/passwd").is_err());
    assert!(s.detail_by_hash("deadbeef").unwrap().is_none());
}

#[test]
fn delete_removes_row_then_file_when_last_reference_goes() {
    let s = store();
    for request_id in ["req-1", "req-2"] {
        s.record(NewVisionLog {
            request_id,
            account_email: "a@x.com",
            requested_model: None,
            upstream_model: None,
            kind: "vision",
            arguments: None,
            media_type: "image/png",
            data: b"same",
            cache_hit: false,
            upstream_url: None,
        });
    }
    let page = s.list((1, 10), None, None, None).unwrap();
    let (first, second) = (page.items[0].id, page.items[1].id);
    let hash = page.items[0].content_hash.clone();

    assert!(s.delete(first).unwrap());
    // 还有一行引用同一文件:文件保留。
    assert!(s.dir.join(format!("{hash}.png")).exists());
    assert!(!s.delete(first).unwrap());
    assert!(s.delete(second).unwrap());
    // 引用归零:文件删除。
    assert!(!s.dir.join(format!("{hash}.png")).exists());
}

#[test]
fn concurrent_last_delete_and_same_image_insert_preserve_the_live_file() {
    let s = store();
    let data = b"same image in both requests";
    let hash = content_identity(data);
    let insert = || {
        s.record(NewVisionLog {
            request_id: "concurrent",
            account_email: "test@example.com",
            requested_model: None,
            upstream_model: None,
            kind: "vision",
            arguments: None,
            media_type: "image/png",
            data,
            cache_hit: false,
            upstream_url: None,
        })
    };
    insert();
    let mut id = s.list((1, 1), None, None, None).unwrap().items[0].id;
    for _ in 0..24 {
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|threads| {
            threads.spawn(|| {
                start.wait();
                assert!(s.delete(id).unwrap());
            });
            start.wait();
            insert();
        });
        let (entry, image) = s.detail_by_hash(&hash).unwrap().unwrap();
        assert!(image.is_some());
        assert_ne!(entry.id, id);
        id = entry.id;
    }
    assert!(s.delete(id).unwrap());
    assert!(!s.dir.join(format!("{hash}.png")).exists());
    std::fs::remove_dir(s.dir).unwrap();
}

#[test]
fn references_for_request_returns_vision_rows_in_insertion_order() {
    let s = store();
    let h1 = s
        .record(NewVisionLog {
            request_id: "req-img2img",
            account_email: "a@x.com",
            requested_model: Some("draw"),
            upstream_model: Some("draw"),
            kind: "vision",
            arguments: None,
            media_type: "image/png",
            data: b"ref-1",
            cache_hit: false,
            upstream_url: None,
        })
        .unwrap();
    let h2 = s
        .record(NewVisionLog {
            request_id: "req-img2img",
            account_email: "a@x.com",
            requested_model: Some("draw"),
            upstream_model: Some("draw"),
            kind: "vision",
            arguments: None,
            media_type: "image/jpeg",
            data: b"ref-2",
            cache_hit: false,
            upstream_url: None,
        })
        .unwrap();
    s.record(NewVisionLog {
        request_id: "req-img2img",
        account_email: "a@x.com",
        requested_model: Some("draw"),
        upstream_model: Some("draw"),
        kind: "generation",
        arguments: Some("{}"),
        media_type: "image/png",
        data: b"generated",
        cache_hit: false,
        upstream_url: None,
    });
    s.record(NewVisionLog {
        request_id: "req-other",
        account_email: "a@x.com",
        requested_model: Some("draw"),
        upstream_model: Some("draw"),
        kind: "vision",
        arguments: None,
        media_type: "image/png",
        data: b"other",
        cache_hit: false,
        upstream_url: None,
    });

    let refs = s.references_for_request("req-img2img").unwrap();
    assert_eq!(refs.len(), 2);
    assert_eq!(refs[0].content_hash, h1);
    assert_eq!(refs[0].media_type, "image/png");
    assert_eq!(refs[1].content_hash, h2);
    assert_eq!(refs[1].media_type, "image/jpeg");
    assert!(s.references_for_request("-").unwrap().is_empty());
    assert!(s.references_for_request("").unwrap().is_empty());
}
