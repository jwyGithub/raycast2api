//! [`store`] persists call attempts and usage. [`wire`] defines the query results.
//! Request context and the lifetime of each upstream attempt stay internal.
mod attempt;
mod context;
pub mod store;
pub mod wire;

pub(crate) use attempt::Attempt;
pub(crate) use context::{
    CallContext, CallType, REQUEST_CONTEXT, RequestContext, client_session_from_headers,
};
