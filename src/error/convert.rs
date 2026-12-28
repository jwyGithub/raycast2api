//! 外部错误转换和错误原因链。

use super::GatewayError;

/// reqwest 的 Display 只给最外层("error sending request for url ..."),
/// 沿 `source()` 走到底,才能看到 dns / tcp connect / tls 等真实根因。
pub(crate) fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut message = e.to_string();
    let mut source = e.source();
    while let Some(cause) = source {
        message.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    message
}

impl From<reqwest::Error> for GatewayError {
    fn from(e: reqwest::Error) -> Self {
        let message = format!("upstream request error: {}", error_chain(&e));
        // 请求构造失败是网关自身的问题(500);连接/传输/解码失败都是上游问题,
        // 按 502 返回,与其他上游错误一致。
        if e.is_builder() {
            GatewayError::Internal(message)
        } else {
            GatewayError::Upstream {
                status: 502,
                message,
            }
        }
    }
}

impl From<serde_json::Error> for GatewayError {
    fn from(e: serde_json::Error) -> Self {
        GatewayError::Internal(format!("serialization error: {e}"))
    }
}
