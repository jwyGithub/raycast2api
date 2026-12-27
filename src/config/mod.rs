//! Gateway configuration.
//!
//! It splits along one line: what is fixed for the life of the process, and
//! what the console can change while the gateway runs.
//!
//! | Module | Holds | Source | Changes at runtime |
//! | --- | --- | --- | --- |
//! | `startup` | [`StartupConfig`]: listen address, SQLite path | `HOST`, `PORT`, `ACCOUNTS_DB` | Never; read once at startup |
//! | `runtime` | [`RuntimeConfig`], in two parts (see below) | environment and the console | Only the console-managed part |
//!
//! [`RuntimeConfig`] holds two kinds of value, and only one of them changes
//! at runtime:
//!
//! | Part | Values | Source | Changes at runtime |
//! | --- | --- | --- | --- |
//! | Console credentials | `dashboard_password`, `dashboard_session_secret` | `DASHBOARD_PASSWORD`, `DASHBOARD_SESSION_SECRET` | Never; changing them needs a restart |
//! | Console-managed values | global API key, Raycast signing secret, upstream timeout, body-replacement rules | The console's system-settings page, stored in the database | Yes, through [`RuntimeConfigHandle`] |
//!
//! | Variable | Default | Meaning |
//! | --- | --- | --- |
//! | `DASHBOARD_PASSWORD` | none | Console login password; unset disables console login. |
//! | `DASHBOARD_SESSION_SECRET` | none | Signs console sessions; at least 32 bytes when a password is set. |
//! | `HOST` / `PORT` | `0.0.0.0` / `8787` | HTTP listen address. |
//! | `ACCOUNTS_DB` | `store/store.db` | Shared SQLite file. |
//!
//! The global API key, the Raycast signing secret and the upstream timeout are
//! not read from the environment. They start empty (or at the built-in
//! default) until an operator sets them on the console.
//!
//! Redis is configured separately through `REDIS_*` (see `storage::redis_store`).
//!
//! This module refers to no other domain, only to `crate::error`.

mod runtime;
mod startup;

pub use runtime::{DEFAULT_UPSTREAM_TIMEOUT_SECS, RuntimeConfig, RuntimeConfigHandle};
pub use startup::StartupConfig;
use startup::StartupValues;

/// Both configurations, read from the environment and validated.
///
/// One pass over the environment yields both, so a caller never has to read
/// the variables twice.
pub fn from_env() -> Result<(StartupConfig, RuntimeConfig), String> {
    from_env_with(&startup::read_env)
}

/// Read both configurations from a variable source, so the rules can be
/// tested without touching the process environment.
fn from_env_with(read: startup::ReadEnv<'_>) -> Result<(StartupConfig, RuntimeConfig), String> {
    let values = StartupValues::from_env_with(read)?;
    Ok((
        StartupConfig::from_startup_values(&values)?,
        RuntimeConfig::from_startup_values(&values)?,
    ))
}

#[cfg(test)]
#[path = "../../tests/unit/config/mod.rs"]
mod tests;
