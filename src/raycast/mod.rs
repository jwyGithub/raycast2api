//! Components ④ & ⑦ plus the upstream transport — the **only** Raycast-coupled
//! layer. Everything specific to talking to Raycast's backend lives here: the
//! request [`builder`], the SSE [`parser`], the wire types, the signed
//! [`client`], the low-level SSE byte decoder, and first-payload stream
//! [`peek`] (the request signature lives in the top-level
//! [`crate::signature`] module). Swapping the upstream provider is a change
//! confined to this module; `core` and the client protocols never see it.
//!
//! How requests leave the process also belongs to this layer: the two outbound
//! HTTP pipelines (`upstream`), the console-managed account proxies
//! ([`proxies`]) and the request-body replacement rules (`body_rules`).

pub(crate) mod body_rules;
pub mod builder;
pub(crate) mod capabilities;
pub mod client;
pub mod endpoints;
pub mod parser;
pub mod peek;
pub mod proxies;
pub mod sse;
pub mod stream;
pub mod title;
pub(crate) mod upstream;
pub mod wire;

mod transport;

pub(crate) mod generation;
pub(crate) mod image;

/// The two outbound HTTP pipelines every upstream request travels on.
pub use upstream::Transport;
