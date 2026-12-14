use super::*;

#[test]
fn extracts_data_lines_and_skips_others() {
    let mut d = SseDecoder::new();
    let out = d.push_bytes(b"id: 0\ndata: {\"text\":\"hi\"}\n\nevent: complete\n");
    assert_eq!(out, vec!["{\"text\":\"hi\"}".to_string()]);
}

#[test]
fn buffers_partial_lines_across_chunks() {
    let mut d = SseDecoder::new();
    assert!(d.push_bytes(b"data: {\"te").is_empty());
    let out = d.push_bytes(b"xt\":\"ok\"}\n");
    assert_eq!(out, vec!["{\"text\":\"ok\"}".to_string()]);
}

#[test]
fn does_not_split_multibyte_utf8_across_chunks() {
    let payload = r#"{"text":"你"}"#;
    let frame = format!("data: {payload}\n");
    let first_byte = frame.find('你').unwrap();
    for split in first_byte + 1..first_byte + '你'.len_utf8() {
        let mut decoder = SseDecoder::new();
        let bytes = frame.as_bytes();
        assert!(decoder.push_bytes(&bytes[..split]).is_empty());
        assert_eq!(decoder.push_bytes(&bytes[split..]), [payload]);
    }
}
