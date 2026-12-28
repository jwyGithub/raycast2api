use crate::{
    error::GatewayError,
    filter::{CreateRule, Rule, UpdateRule},
    server::state::SharedState,
};
use axum::{Json, extract::State};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct IdRequest {
    id: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OrderRequest {
    ids: Vec<i64>,
}

type Rules = Result<Json<Vec<Rule>>, GatewayError>;

pub(super) async fn list(State(state): State<SharedState>) -> Rules {
    state.filters.list().map(Json)
}

pub(super) async fn create(
    State(state): State<SharedState>,
    Json(input): Json<CreateRule>,
) -> Rules {
    state.filters.create(input).map(Json)
}

pub(super) async fn update(
    State(state): State<SharedState>,
    Json(input): Json<UpdateRule>,
) -> Rules {
    state.filters.update(input).map(Json)
}

pub(super) async fn delete(
    State(state): State<SharedState>,
    Json(input): Json<IdRequest>,
) -> Rules {
    state.filters.delete(input.id).map(Json)
}

pub(super) async fn reorder(
    State(state): State<SharedState>,
    Json(input): Json<OrderRequest>,
) -> Rules {
    state.filters.reorder(&input.ids).map(Json)
}
