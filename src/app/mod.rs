//! Gateway startup and shutdown.
//!
//! [`run`] is the whole life of the gateway, in four steps:
//!
//! 1. `bootstrap::bootstrap` reads the configuration, opens the database
//!    and connects to Redis.
//! 2. `state::build` creates every store and assembles the state the
//!    handlers share.
//! 3. `jobs::spawn_log_cleanup` and `jobs::spawn_quota_refresh` start the
//!    background work.
//! 4. `serve::serve` accepts requests until the process is told to stop.
//!
//! Each step returns its own error text, which `main` prints before exiting.
//! Nothing in this module is reachable while the gateway is running.
//!
//! The stores that only this crate can build are created one level down, in
//! [`crate::server::state::AppState::new`]: integration tests are a separate
//! crate and build their state through that same function, so it has to stay
//! the one entry point that assembles a state. `state::build` creates the
//! stores whose types are public and hands the rest to it.

mod bootstrap;
mod jobs;
mod serve;
mod state;

/// Start the gateway and return once it has shut down.
pub async fn run() -> Result<(), String> {
    let boot = bootstrap::bootstrap().await?;
    let bind_addr = boot.startup.bind_addr;
    let bind_addr_dual = boot.startup.bind_addr_dual;
    let built = state::build(boot)?;

    jobs::spawn_log_cleanup(built.log.clone());
    // The dispatcher's client already carries the proxy store; it was given
    // one when the state was assembled.
    jobs::spawn_quota_refresh(built.accounts.clone(), built.dispatcher.client.clone());

    serve::serve(built, bind_addr, bind_addr_dual).await
}

/// Say what cannot be used yet, once the server is accepting requests.
///
/// Nothing in the configuration is required, so the gateway starts with any
/// of it missing. Each missing item has its own effect, and they are reported
/// one at a time so that the log says what is actually wrong: a deployment
/// that serves requests with a stored API key and no console password is
/// complete, and must not be told to configure what it already has.
pub(crate) fn warn_about_missing_configuration(state: &crate::server::state::AppState) {
    let config = state.config.get();
    // The console password is not a problem when the global API key can do
    // everything the console does.
    if config.dashboard_password.is_none() && config.api_key.is_empty() {
        crate::trace_warn!(
            "startup",
            "console login is disabled: DASHBOARD_PASSWORD is not set and there is no global API key, so no request can authenticate. Set DASHBOARD_PASSWORD in the environment to log in to the console, or put a global API key in the settings table."
        );
    }
    if config.api_key.is_empty() {
        crate::trace_warn!(
            "startup",
            "inference requests and API-key access to the management routes are refused with 401 until a global API key is set on the console's system-settings page."
        );
    }
    if !config.has_signature_secret() {
        crate::trace_warn!(
            "startup",
            "inference requests are refused with 503 until the Raycast signing secret is set on the console's system-settings page: nothing is sent upstream without it."
        );
    }
}
