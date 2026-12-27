//! 账号域:SQLite 存储的 Raycast 账号、调度与额度刷新。
//!
//! 建在 [`crate::storage::db`] 之上。调度器用 [`crate::raycast`] 的客户端发送
//! 请求;反过来,上游客户端在 `RaycastClient::for_account` 里接收本域的
//! [`store::AccountRow`] 来决定走直连还是该账号的代理。两个域因此互相依赖,
//! 尚未解开。

pub mod dispatcher;
pub mod file_cache;
pub mod quota_refresh;
pub mod store;
pub mod token_renewal;
pub mod wire;

pub mod service;
