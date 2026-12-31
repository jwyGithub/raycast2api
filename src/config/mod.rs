//! [`ConfigFile`] loads startup configuration. [`Settings`] holds validated runtime values.
//! Cooldown, pool and endpoint constants remain available here for compatibility.
//! New code should import them from [`crate::account::dispatcher`], [`crate::proxies`]
//! or [`crate::raycast::endpoints`].

mod constants;
mod runtime;
mod startup;

pub(crate) use constants::MIN_DASHBOARD_SESSION_SECRET_BYTES;
pub use runtime::Settings;
pub use startup::ConfigFile;

// Public paths used by existing library callers.
pub use crate::account::dispatcher::{DEFAULT_COOLDOWN_SECS, MAX_COOLDOWN_SECS, MIN_COOLDOWN_SECS};
pub use crate::proxies::UPSTREAM_POOL_IDLE_TIMEOUT;
pub use crate::raycast::endpoints::*;
