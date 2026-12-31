//! Raycast request [`builder`], signed [`client`], wire types and SSE decoding.
//! The [`peek`] and [`stream`] modules coordinate the first payload and subsequent
//! events. Account dispatch and model discovery also use these wire types.
//! Request signing lives in [`crate::signature`].

pub mod builder;
pub(crate) mod capabilities;
pub mod client;
mod constants;
pub mod endpoints;
pub mod parser;
pub mod peek;
mod proxy;
pub mod sse;
pub mod stream;
pub mod title;
pub(crate) mod usage;
pub mod wire;

mod transport;

pub(crate) mod generation;
pub(crate) mod image;

/// 统计信息与实际发送的正文一同传递，不参与序列化和签名。
pub(crate) struct FilteredBody {
    pub json: String,
    pub hits: Vec<crate::filter::FilterHit>,
}
