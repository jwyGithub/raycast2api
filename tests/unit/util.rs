use super::*;

// Only the private helpers are unit-tested here; the public id generators
// are covered by `tests/id_derivation.rs`.

#[test]
fn current_date_is_iso_and_uuids_are_well_formed() {
    let date = current_date();
    assert_eq!(date.len(), 10);
    assert_eq!((&date[4..5], &date[7..8]), ("-", "-"));
    for id in [new_uuid(), derive_uuid(b"seed")] {
        assert_eq!(id.len(), 36);
        assert_eq!(
            id.match_indices('-').map(|(i, _)| i).collect::<Vec<_>>(),
            [8, 13, 18, 23]
        );
    }
}

#[test]
fn mask_api_key_keeps_up_to_eight_chars_each_side() {
    // 生成的托管 Key（sk- + 64 位十六进制）：前后各 8 个字符。
    let generated = format!("sk-{}", "0123456789abcdef".repeat(4));
    assert_eq!(mask_api_key(&generated), "sk-01234****89abcdef");
    // 短 Key 每侧不超过四分之一，至少一半内容保持隐藏。
    assert_eq!(mask_api_key("abcdefghijklmnop"), "abcd****mnop");
    assert_eq!(mask_api_key("abcdefghi"), "ab****hi");
    // 8 个字符及以下不泄露任何内容；按字符而非字节切片，多字节字符不会 panic。
    assert_eq!(mask_api_key("abcdefgh"), "****");
    assert_eq!(mask_api_key(""), "****");
    assert_eq!(mask_api_key("密钥密钥密钥密钥密钥"), "密钥****密钥");
}
