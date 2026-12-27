//! raycast2api — an OpenAI-compatible gateway that relays to Raycast's AI
//! backend.
//!
//! The crate is organized into layers:
//!
//! **Entry point**
//! * [`app`]       — startup and shutdown: how the pieces fit together.
//!
//! **HTTP layer**
//! * [`server`]    — router, middleware, handlers, shared state, sessions.
//!
//! **Business domains**
//! * [`account`]   — the Raycast account pool: storage, dispatch, quota refresh.
//! * `key`         — managed API keys, admission and usage accounting (internal).
//! * [`model`]     — console-managed model aliases.
//! * [`statistics`] — per-call usage statistics.
//! * [`log`]       — request-log storage and the `trace_*` log macros.
//! * [`vision`]    — the image log for vision and image-generation requests.
//! * `settings`   (internal) — the console's system-settings page.
//!
//! **Upstream provider**
//! * [`raycast`]   — everything specific to talking to Raycast: the outbound
//!   HTTP pipelines, account proxies, the signed client, wire types and SSE.
//!   It records what it sends and receives through `statistics`, `log` and
//!   `vision`, and it refers to `account` to learn which proxy a request must
//!   use — while `account` refers back to it for the client. Those are the
//!   edges that point up or sideways; every other reference points down.
//! * [`signature`] — the `X-Raycast-Signature-v2` computation.
//! * [`geo`]       — egress-region probing for the outgoing request body.
//!
//! **Protocol adapters**
//! * [`protocol`]  — OpenAI Chat Completions, Anthropic Messages, OpenAI
//!   Responses and OpenAI Images.
//! * [`core`]      — the canonical, protocol- and provider-agnostic model.
//!
//! **Foundation**
//! * [`config`]    — startup parameters and the runtime [`config::RuntimeConfig`].
//! * [`error`]     — the unified [`error::GatewayError`] (OpenAI-style output).
//! * [`storage`]   — the SQLite connection, diesel schema and Redis connection.
//! * [`util`]      — small shared helpers.

pub mod account;
pub mod app;
pub mod config;
pub mod core;
pub mod error;
pub mod geo;
mod key;
pub mod log;
pub mod model;
pub mod protocol;
pub mod raycast;
pub mod server;
pub(crate) mod settings;
pub mod signature;
pub mod statistics;
pub mod storage;
pub mod util;
pub mod vision;

#[cfg(test)]
#[path = "../tests/support/redis.rs"]
mod test_redis;
#[cfg(test)]
#[path = "../tests/support/upstream.rs"]
mod test_upstream;

#[cfg(test)]
#[path = "../tests/support/image_generation.rs"]
mod test_images;
