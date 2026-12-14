/// 编译期验证宏在 crate 内可用 + 消息格式正确。
#[test]
fn macros_compile_and_format() {
    // 后台作用域:不该 panic,只发日志。
    crate::trace_info!("trace-test", "hello {} = {}", 1 + 1, "world");
    crate::trace_warn!("trace-test", "warning {}", 42);
}
