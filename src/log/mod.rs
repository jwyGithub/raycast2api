//! 请求日志域:推理请求的入站请求、上游请求与上游响应的头部和正文存入 SQLite,
//! 并在 7 天后自动清理。诊断日志按提交顺序异步写入，统计和结算走各自的事务。
//! 队列满或大记录积压时提交方等待，写入失败记告警，不改变推理结果。
//! 查询和正常停机等待先前提交的记录写完，进程崩溃可能丢失尚未提交到 SQLite 的记录。
//!
//! [`mod@format`] 服务另一面 —— `tracing` 控制台输出的可读性(碎片 delta
//! 攒行、超长字段截断),与 SQLite 存储互不依赖。

mod constants;
pub mod format;
mod queue;
pub mod store;
pub mod trace;
pub mod wire;

pub mod context;
