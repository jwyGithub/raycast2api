//! raycast2api — a gateway for OpenAI and Anthropic clients backed by Raycast.
//!
//! The binary wires these modules together in `app`. The `filter` and `key`
//! modules are private. Request logs expose filter metadata through [`log::wire`].
//!
//! * [`account`]   — the Raycast account domain (store, import, refresh).
//! * [`config`]    — runtime [`config::Settings`] loaded from the gateway configuration file.
//! * [`core`]      — canonical requests, messages, stream events and usage.
//! * [`storage`]   — shared persistence infrastructure (SQLite connection,
//!   diesel schema, Redis connection).
//! * [`error`]     — [`error::GatewayError`], HTTP status mapping and default error responses.
//! * `filter`      — request filters and per-request snapshots.
//! * [`geo`]       — egress region lookup and caching.
//! * `key`         — managed API keys, admission and usage accounting.
//! * [`log`]       — request correlation and request-log storage.
//! * [`model`]     — cached upstream catalog and console-managed model aliases.
//! * [`signature`] — the `X-Raycast-Signature-v2` computation.
//! * [`proxies`]   — database-backed account proxies and upstream transport.
//! * [`raycast`]   — the upstream provider (async client, wire types, SSE).
//! * [`protocol`]  — the client-protocol adapters (OpenAI Chat Completions,
//!   Anthropic Messages, OpenAI Responses and OpenAI Images).
//! * [`server`]    — the HTTP layer (state, middleware, handlers, router).
//! * [`statistics`] — call attempts, usage and costs.
//! * [`vision`]    — image records and deduplicated file storage.
//! * [`util`]      — small shared helpers.

#![warn(unreachable_pub, unnameable_types)]

pub mod account;
pub mod config;
pub mod core;
pub mod error;
mod filter;
pub mod geo;
mod key;
pub mod log;
pub mod model;
pub mod protocol;
pub mod proxies;
pub mod raycast;
pub mod server;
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
