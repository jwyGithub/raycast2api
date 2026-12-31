//! 鉴权后先建立推理请求上下文，再按路由采集日志。
//! 单独使用 [`fn@request_logging`] 也会建立作用域，内部路由分别挂载两层。

pub(super) mod auth;
mod request_context;
mod request_logging;
mod response_format;

pub use auth::auth;
pub use request_logging::request_logging;
pub use response_format::response_format;

pub(in crate::server) use request_context::{request_context, scoped_body};
pub(in crate::server) use request_logging::record as record_request;
