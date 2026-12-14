use super::plan::*;
use crate::{core::request::CanonicalRequest, server::state::SharedState};

pub(super) async fn plan_for_test(state: &SharedState, request: &CanonicalRequest) -> Compaction {
    match state.resolve_model(&request.model).await {
        Ok(model) => plan(&state.compact, request, &model).await,
        Err(_) => Compaction::NotNeeded,
    }
}

/// Inspect an incoming request and, when the conversation has outgrown the
/// model's context window, rewrite it into the compacted form. `send` runs a
/// model completion (used for the summarization call itself).
pub(super) async fn maybe_compact(
    state: &SharedState,
    request: CanonicalRequest,
    send: impl FnOnce(
        CanonicalRequest,
    ) -> futures_util::future::BoxFuture<
        'static,
        Result<String, crate::error::GatewayError>,
    >,
) -> Result<CanonicalRequest, crate::error::GatewayError> {
    let plan = plan_for_test(state, &request).await;
    apply(&state.compact, request, plan, send).await
}
