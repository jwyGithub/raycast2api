use crate::{
    error::GatewayError,
    filter::{CreateRule, FilterHit, Rule, Scope, UpdateRule},
    server::state::SharedState,
};
use axum::{Json, extract::State};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PreviewRequest {
    scope: Scope,
    text: String,
}

#[derive(Serialize)]
pub(super) struct Preview {
    text: String,
    hits: Vec<FilterHit>,
}

pub(super) async fn preview(
    State(state): State<SharedState>,
    Json(PreviewRequest { scope, mut text }): Json<PreviewRequest>,
) -> Result<Json<Preview>, GatewayError> {
    let hits = match state.filters.snapshot() {
        Some(filters) => {
            let mut run = filters.run();
            run.preview(scope, &mut text)?;
            run.finish()
        }
        None => Vec::new(),
    };
    Ok(Json(Preview { text, hits }))
}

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

#[derive(Serialize)]
pub(super) struct ListedRule {
    #[serde(flatten)]
    rule: Rule,
    hit_count: Option<i64>,
}

type Rules = Result<Json<Vec<ListedRule>>, GatewayError>;

fn with_counts(state: &SharedState, rules: Vec<Rule>) -> Json<Vec<ListedRule>> {
    if rules.is_empty() {
        return Json(Vec::new());
    }
    // 日志查询失败不影响已提交的规则修改，统计不可用时显示空值。
    let counts = state
        .log
        .filter_counts()
        .inspect_err(|e| {
            crate::trace_error!("filter", "failed to count logged hits: {}", e);
        })
        .ok();
    Json(
        rules
            .into_iter()
            .map(|rule| ListedRule {
                hit_count: counts
                    .as_ref()
                    .map(|map| map.get(&rule.id).copied().unwrap_or(0)),
                rule,
            })
            .collect(),
    )
}

pub(super) async fn list(State(state): State<SharedState>) -> Rules {
    Ok(with_counts(&state, state.filters.list()?))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RuleFile {
    rules: Vec<CreateRule>,
}

pub(super) async fn export(
    State(state): State<SharedState>,
) -> Result<Json<RuleFile>, GatewayError> {
    Ok(Json(RuleFile {
        rules: state
            .filters
            .list()?
            .into_iter()
            .map(CreateRule::from)
            .collect(),
    }))
}

pub(super) async fn import(State(state): State<SharedState>, Json(file): Json<RuleFile>) -> Rules {
    Ok(with_counts(&state, state.filters.append(file.rules)?))
}

pub(super) async fn create(
    State(state): State<SharedState>,
    Json(input): Json<CreateRule>,
) -> Rules {
    Ok(with_counts(&state, state.filters.create(input)?))
}

pub(super) async fn update(
    State(state): State<SharedState>,
    Json(input): Json<UpdateRule>,
) -> Rules {
    Ok(with_counts(&state, state.filters.update(input)?))
}

pub(super) async fn delete(
    State(state): State<SharedState>,
    Json(input): Json<IdRequest>,
) -> Rules {
    Ok(with_counts(&state, state.filters.delete(input.id)?))
}

pub(super) async fn reorder(
    State(state): State<SharedState>,
    Json(input): Json<OrderRequest>,
) -> Rules {
    Ok(with_counts(&state, state.filters.reorder(&input.ids)?))
}
