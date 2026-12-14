//! Per-request context and upstream attempt accounting.
mod attempt;
mod context;
pub mod store;
pub mod wire;

pub(crate) use attempt::Attempt;
pub(crate) use context::{
    CallContext, CallType, REQUEST_CONTEXT, RequestContext, client_session_from_headers,
};
