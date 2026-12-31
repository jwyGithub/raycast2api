//! Canonical conversation requests, responses and stream events.
//!
//! Inbound adapters normalize requests into [`CanonicalRequest`]. The request
//! also carries a private filter snapshot shared across retries and compaction.
//! Outbound adapters render [`CanonicalEvent`] or an aggregated [`CanonicalResponse`].

pub mod attachment;
mod constants;
pub mod event;
pub mod image;
pub mod message;
pub mod page;
pub mod protocol;
pub mod request;
pub mod response;
pub mod tools;
pub mod usage;

pub(crate) use constants::SUMMARY_PREFIX;
pub use event::CanonicalEvent;
pub use message::{Attachment, Message, Role, Thinking, ToolCall};
pub use protocol::Protocol;
pub use request::{CanonicalRequest, ReasoningEffort};
pub use response::{CanonicalResponse, FinishReason};
pub use tools::{ToolChoice, ToolDef};
pub use usage::Usage;
