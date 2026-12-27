//! 系统设置域:控制台"系统设置"页动态管理的运行时配置。
//!
//! 全局 API Key 和 Raycast 签名密钥只在这里管理(没有对应的环境变量),上游
//! 超时未设置时为内置默认值。保存的值存进 SQLite,保存后立即生效,重启后仍然
//! 有效;清空上游超时即回到默认值,必填的两项不能清空。
//!
//! "规则替换"是另外一组配置,规则由控制台增删,默认一条也没有:每条规则是
//! [请求体内容, 替换内容],发往 Raycast 的请求体在签名之前按规则序号依次替换
//! (见 `crate::raycast::body_rules`)。
//!
//! 建在 [`crate::storage`] 之上;不依赖 HTTP 层。要让
//! [`crate::config::RuntimeConfig`] 的另一个字段可以在控制台管理,只需在
//! `items::ITEMS` 登记一项:页面按 `items::groups` 的返回值渲染,存储和接口都
//! 与具体配置项无关。

mod items;
mod store;
mod wire;

pub(crate) use items::{apply, apply_saved, check_api_key, groups};
pub(crate) use store::SettingsStore;
pub(crate) use wire::{Group, Update, Value};
