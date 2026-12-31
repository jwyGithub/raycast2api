//! [`store`] 持久化模型别名。内部目录管理缓存、并发刷新和失败退避，
//! 由 [`crate::server::state::AppState`] 提供模型查询、刷新与解析入口。

pub(crate) mod catalog;
mod constants;
pub mod store;
