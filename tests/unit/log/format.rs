use super::*;

#[test]
fn delta_buffer_accumulates_same_kind_and_flushes_on_switch() {
    let mut buf = DeltaLogBuffer::default();
    buf.push("reasoning", "He", "r1");
    buf.push("reasoning", "llo", "r1");
    // 未切换/未超限时不出日志(无副作用可断言,靠下面 flush 的输出验证)。
    assert_eq!(buf.buf, "Hello");
    assert_eq!(buf.kind, Some("reasoning"));

    // 切换类型 → 先刷出 reasoning,再开始攒 text。
    buf.push("text", "wo", "r1");
    assert_eq!(buf.buf, "wo");
    assert_eq!(buf.kind, Some("text"));
}

#[test]
fn delta_buffer_flushes_at_char_limit() {
    let mut buf = DeltaLogBuffer::default();
    for _ in 0..600 {
        buf.push("text", "12345678", "r1"); // 4800 字符 > 4000 上限
    }
    // 超限后 flush,残留 800 字符继续攒下一段(类型不变,接着攒)。
    assert_eq!(buf.buf.chars().count(), 800);
    assert_eq!(buf.kind, Some("text"));

    // 显式 flush 后缓冲清空。
    buf.flush("r1");
    assert_eq!(buf.buf, "");
    assert_eq!(buf.kind, None);
}

#[test]
fn truncate_for_log_keeps_short_and_annotates_long() {
    assert_eq!(truncate_for_log("short"), "short");
    let long = "a".repeat(200);
    let t = truncate_for_log(&long);
    assert!(t.starts_with(&"a".repeat(64)));
    assert!(t.ends_with("... (200 chars)"));
}

#[test]
fn delta_buffer_flush_empty_is_noop() {
    let mut buf = DeltaLogBuffer::default();
    buf.flush("r1"); // 空缓冲刷出不应 panic 也不留 kind
    assert_eq!(buf.kind, None);
    buf.push("text", "x", "r1");
    buf.flush("r1");
    assert_eq!(buf.buf, "");
}
