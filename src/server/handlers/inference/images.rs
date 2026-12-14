//! POST /v1/images/generations — public OpenAI Images inference.
use crate::{
    error::GatewayError,
    key::model_not_found,
    protocol::images::wire::{GenerateRequest, ImagesResponse},
    raycast::capabilities::{gpt_image_backend, is_gpt_image_model},
    server::{
        image_generation::{self, GenerationMode},
        pipeline,
        state::SharedState,
    },
};
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    response::{IntoResponse, Response},
};

pub async fn generate(
    State(state): State<SharedState>,
    request: Result<Json<GenerateRequest>, JsonRejection>,
) -> Result<Response, GatewayError> {
    let input = match request {
        Ok(Json(request)) => request.parse()?,
        Err(error) => return Ok(super::openai_json_error(error)),
    };
    let key = pipeline::managed_key();
    let allowed = key
        .as_ref()
        .map(|id| state.api_keys.permitted_models(id))
        .transpose()?
        .flatten();
    let alias = state.aliases.resolve(&input.model);
    let target = state
        .models()
        .await?
        .into_iter()
        .find(|target| {
            let Some(backend) = gpt_image_backend(target) else {
                return false;
            };
            let matches = match &alias {
                Some(id) => {
                    &target.id == id
                        && (!is_gpt_image_model(&input.model) || input.model == backend)
                }
                None => backend == input.model,
            };
            matches
                && allowed
                    .as_ref()
                    .is_none_or(|models| models.contains(&target.id))
        })
        .ok_or_else(|| model_not_found(&input.model))?;
    let (permit, accounting) = pipeline::admit_model(&state, &target, &input.model, key)?.unzip();
    let events = image_generation::generate(
        state,
        target,
        input,
        "gpt_image".into(),
        GenerationMode::Inference(accounting),
    )?;
    let (summary, image) = image_generation::collect_image(events).await?;
    let response = Json(ImagesResponse::from_image(summary.created, &image)).into_response();
    Ok(pipeline::hold_permit(response, permit))
}

#[cfg(test)]
#[path = "../../../../tests/unit/server/handlers/inference/images.rs"]
mod tests;
