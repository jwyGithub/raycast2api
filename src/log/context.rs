//! Request-correlation support for the request-log store.
//!
//! 推理中间件将 [`REQUEST_ID`] 绑定到请求，并在读取延迟响应时恢复它。
//! 日志采集、上游客户端和 SSE 解码器共享该标识。

use axum::http::HeaderMap;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

tokio::task_local! {
    /// 当前请求的关联 ID。计数和代理测试仅在记录完成日志时单独建立作用域。
    pub static REQUEST_ID: String;
}

/// The current request's correlation id, or `"-"` when called outside a
/// captured request (e.g. the background models fetch).
pub fn current_request_id() -> String {
    REQUEST_ID
        .try_with(|id| id.clone())
        .unwrap_or_else(|_| "-".to_string())
}

/// Parse bytes as JSON for pretty display, falling back to a lossy UTF-8 string
/// value when the body isn't valid JSON. Shared by both capture sites.
pub fn body_to_value(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into_owned()))
}

pub(super) fn headers_to_text(headers: &HeaderMap) -> String {
    use std::fmt::Write;

    let mut fields: Vec<_> = headers.iter().collect();
    fields.sort_by(|(left, _), (right, _)| left.as_str().cmp(right.as_str()));
    let mut text = String::new();
    for (name, value) in fields {
        if !text.is_empty() {
            text.push('\n');
        }
        let value = String::from_utf8_lossy(value.as_bytes());
        let _ = write!(text, "{name}: {value}");
    }
    text
}

/// 上游出口登记：request_id → 最终成功送达上游的出口（"direct" 或账号指定的代理 ID）。
/// 账号请求或代理测试收到上游响应后写入，中间件的完成日志读取后打印，便于查看
/// 请求按账号设置走直连、指定代理还是失败后回退直连；直连也会上报。
///
/// 响应头发出时读取已知出口，延迟生成的出口在流结束或响应体丢弃时清理。
fn channel_registry() -> &'static Mutex<HashMap<String, String>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 登记某请求实际使用的上游出口。channel 为 "direct" 或账号指定的代理 ID。
pub fn record_channel(request_id: &str, channel: &str) {
    if let Ok(mut map) = channel_registry().lock() {
        map.insert(request_id.to_string(), channel.to_string());
    }
}

/// 取走某请求的通道登记(取后即删);未登记(如请求未走上游)返回 `None`。
pub fn take_channel(request_id: &str) -> Option<String> {
    channel_registry()
        .lock()
        .ok()
        .and_then(|mut map| map.remove(request_id))
}
