//! Gateway errors, account failure classification and HTTP status mapping.
//! The default response uses the OpenAI error envelope. Messages handlers
//! use [`crate::protocol::messages::error`] for Anthropic responses.

mod account;
mod convert;
mod mapping;
mod response;

use axum::http::StatusCode;
pub(crate) use convert::error_chain;

/// Everything that can go wrong while handling a gateway request.
#[derive(Debug)]
pub enum GatewayError {
    /// The client sent an invalid request (400).
    BadRequest(String),
    InvalidParameter {
        param: String,
        message: String,
    },
    /// Missing or invalid gateway API key (401).
    Unauthorized(String),
    /// Unknown route (404).
    NotFound(String),
    Conflict(String),
    Admission {
        status: StatusCode,
        code: &'static str,
        message: String,
    },
    UsageTrackingUnavailable,
    /// Server misconfiguration, e.g. missing credentials (500).
    Config(String),
    /// An upstream error; account authentication failures remain gateway errors.
    Upstream {
        status: u16,
        message: String,
    },
    /// The account's access_token was rejected (upstream 401). Callers use
    /// this as a semantic signal to rotate accounts / attempt a refresh,
    /// instead of destructuring `Upstream` and comparing the status field.
    TokenInvalid {
        /// Why the token is considered dead; goes into logs and the response.
        message: String,
    },
    /// No usable Raycast account in the store (503).
    NoAccount(String),
    /// Every account is rate-limited (429). Carries the cooldown ETA so the
    /// response can set `Retry-After`, which the Claude Code harness honors
    /// exactly (pausing until reset and showing "rate limited until …")
    /// instead of retrying a 503 on its own exponential backoff.
    RateLimited {
        /// Seconds until the earliest account recovers.
        retry_after_secs: i64,
        message: String,
    },
    /// Any other internal failure (500).
    Internal(String),
    /// A required service, such as the dashboard session store, is unavailable (503).
    Unavailable(String),
}

impl std::error::Error for GatewayError {}

#[cfg(test)]
#[path = "../../tests/unit/error.rs"]
mod tests;
