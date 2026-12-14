use super::*;

#[tokio::test]
async fn configured_timeout_stops_waiting_for_first_payload() {
    let response = rebuild(
        reqwest::StatusCode::OK,
        futures_util::stream::pending::<reqwest::Result<ByteChunk>>(),
        None,
    );
    let (error, response) = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        peek_first_payload(response, std::time::Duration::from_millis(5)),
    )
    .await
    .unwrap();
    assert!(error.is_none());
    assert!(response.bytes().await.is_err());
}

#[tokio::test]
async fn recognizes_error_across_chunks_after_keepalive() {
    let chunks = [
        b": ping\n".as_slice(),
        b"data: {\"error\":{\"message\":\"limit\",",
        b"\"http_status\":429}}\nrest\n",
    ];
    let response = rebuild(
        reqwest::StatusCode::OK,
        futures_util::stream::iter(chunks.map(|s| Ok(ByteChunk::from(s)))),
        None,
    );
    let (error, response) = peek_first_payload(response, std::time::Duration::from_secs(20)).await;
    assert_eq!(error.unwrap().parsed.http_status, 429);
    assert_eq!(drained(response).await, b"rest\n");
}

/// 用给定的首 chunk 构造一个待偷看的 200 响应。
fn response_with(body: &'static [u8]) -> reqwest::Response {
    let stream = futures_util::stream::iter([Ok::<_, reqwest::Error>(ByteChunk::from(body))]);
    rebuild(reqwest::StatusCode::OK, stream, None)
}

/// 消费重建后的响应,拼回全部字节。
async fn drained(response: reqwest::Response) -> Vec<u8> {
    use futures_util::StreamExt;
    let mut out = Vec::new();
    let mut bytes = response.bytes_stream();
    while let Some(Ok(chunk)) = bytes.next().await {
        out.extend_from_slice(&chunk);
    }
    out
}

#[tokio::test]
async fn error_payload_is_peeked_and_rest_is_preserved() {
    let body = b"data: {\"error\":{\"message\":\"limit\",\"http_status\":429,\"retry_after\":447}}\ndata: {\"complete\":true}\n";
    let (peeked, rest) =
        peek_first_payload(response_with(body), std::time::Duration::from_secs(20)).await;
    let err = peeked.expect("error peeked");
    assert_eq!(err.parsed.http_status, 429);
    assert!(err.parsed.is_usage_limit());
    // 错误行被消费,剩余 payload 原样保留。
    assert_eq!(drained(rest).await, b"data: {\"complete\":true}\n");
}

/// 真实流形状:错误 payload 前有 event:/注释行(生产日志实测的失灵场景)。
#[tokio::test]
async fn error_after_event_lines_is_still_peeked() {
    let body = b": keep-alive\n\n: another comment\n\n: keep-alive\n\ndata: {\"error\":{\"message\":\"limit\",\"http_status\":429}}\ndata: {\"complete\":true}\n";
    let (peeked, rest) =
        peek_first_payload(response_with(body), std::time::Duration::from_secs(20)).await;
    let err = peeked.expect("error peeked through event lines");
    assert_eq!(err.parsed.http_status, 429);
    assert_eq!(drained(rest).await, b"data: {\"complete\":true}\n");
}

#[tokio::test]
async fn normal_payload_is_passed_through_byte_identical() {
    let body = b"data: {\"text\":\"hi\"}\ndata: [DONE]\n";
    let (peeked, rest) =
        peek_first_payload(response_with(body), std::time::Duration::from_secs(20)).await;
    assert!(peeked.is_none());
    assert_eq!(drained(rest).await, body);
}

/// 内容流带 event: 行开头也应原样通过。
#[tokio::test]
async fn content_stream_with_event_prefix_passes_through() {
    let body = b"event: message\ndata: {\"text\":\"hi\"}\ndata: [DONE]\n";
    let (peeked, rest) =
        peek_first_payload(response_with(body), std::time::Duration::from_secs(20)).await;
    assert!(peeked.is_none());
    assert_eq!(drained(rest).await, body);
}

#[tokio::test]
async fn chunk_without_complete_line_passes_through() {
    let body = b"data: {\"te";
    let (peeked, rest) =
        peek_first_payload(response_with(body), std::time::Duration::from_secs(20)).await;
    assert!(peeked.is_none());
    assert_eq!(drained(rest).await, body);
}

#[tokio::test]
async fn restore_splices_raw_payload_back() {
    let body = b"data: {\"complete\":true}\n";
    let (peeked, rest) =
        peek_first_payload(response_with(body), std::time::Duration::from_secs(20)).await;
    assert!(peeked.is_none());

    let raw = r#"{"error":{"message":"limit","http_status":429}}"#;
    let restored = restore_payload(rest, raw);
    let expected: Vec<u8> = [format!("data: {raw}\n").as_bytes(), body.as_slice()].concat();
    assert_eq!(drained(restored).await, expected);
}
