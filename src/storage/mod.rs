//! Shared database connections and Diesel table declarations.
//! Domain stores own table initialization, queries and transactions.
//!
//! * [`db`]          — SQLite connection management.
//! * [`schema`]      — the diesel table definitions.
//! * [`redis_store`] — the optional Redis connection.

mod constants;
pub mod db;
pub mod redis_store;
pub mod schema;
