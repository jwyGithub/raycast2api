//! Components ④ & ⑦ plus the upstream transport — the **only** Raycast-coupled
//! layer. Everything specific to talking to Raycast's backend lives here: the
//! request [`builder`], the SSE [`parser`], the wire types, the signed
//! [`client`], the low-level SSE byte decoder, and first-payload stream
//! [`peek`] (the request signature lives in the top-level
//! [`crate::signature`] module). Swapping the upstream provider is a change
//! confined to this module; `core` and the client protocols never see it.

pub mod builder;
pub(crate) mod capabilities;
pub mod client;
mod constants;
pub mod endpoints;
pub mod parser;
pub mod peek;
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
