use super::*;

#[tokio::test]
async fn model_aliases_resolve_and_unknown_models_are_rejected() {
    let state = compact_test_state();
    state.aliases.create("alias", "test-model").unwrap();
    state.aliases.create("bad-alias", "missing").unwrap();
    let model = state.resolve_model("alias").await.unwrap();
    assert_eq!(
        (
            model.id.as_str(),
            model.provider.as_str(),
            model.model.as_str()
        ),
        ("test-model", "openai", "test")
    );
    for model in ["missing", "bad-alias"] {
        let error = state.resolve_model(model).await.unwrap_err();
        assert_eq!(
            error.status_and_message().0,
            axum::http::StatusCode::NOT_FOUND
        );
        assert!(error.to_string().contains(model));
    }
}

#[tokio::test]
async fn model_alias_can_override_an_existing_model_id() {
    use axum::{
        Json,
        body::{Body, to_bytes},
        extract::State,
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    use crate::server::handlers::management::models::{DeleteAliasParams, delete_alias};

    let mut state = compact_test_state();
    let opus = "claude-opus-5-5";
    let sonnet = "claude-sonnet-5-5";
    let haiku = "claude-haiku-5-5";
    Arc::get_mut(&mut state).unwrap().catalog.seed(
        [opus, sonnet, haiku]
            .into_iter()
            .map(|id| {
                serde_json::from_value(serde_json::json!({
                    "id": id, "model": id, "provider": "anthropic",
                    "owned_id": format!("anthropic-{id}")
                }))
                .unwrap()
            })
            .collect(),
    );
    assert_eq!(state.resolve_model(opus).await.unwrap().model, opus);
    let app = crate::server::build_router(state.clone());
    let create = |target| {
        app.clone().oneshot(
            Request::post("/v1/models/alias/create")
                .header("authorization", "Bearer test-key")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({"alias": opus, "model_id": target}).to_string(),
                ))
                .unwrap(),
        )
    };
    assert_eq!(create(sonnet).await.unwrap().status(), StatusCode::OK);
    let conflict = create(haiku).await.unwrap();
    assert_eq!(conflict.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(conflict.into_body(), 4096).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body["message"],
        format!("映射「{opus}」已指向「{sonnet}」,请先删除原映射,再重新添加")
    );
    assert_eq!(state.resolve_model(opus).await.unwrap().model, sonnet);
    let reopened = ModelAliasStore::new(state.db.clone());
    assert_eq!(reopened.resolve(opus).as_deref(), Some(sonnet));
    delete_alias(
        State(state.clone()),
        Json(DeleteAliasParams { alias: opus.into() }),
    )
    .await
    .unwrap();
    assert_eq!(state.resolve_model(opus).await.unwrap().model, opus);

    state
        .aliases
        .create(opus, "anthropic-claude-sonnet-5-5")
        .unwrap();
    let response = create(sonnet).await.unwrap();
    assert!(response.status().is_success());
    assert_eq!(state.resolve_model(opus).await.unwrap().model, sonnet);
    let reopened = ModelAliasStore::new(state.db.clone());
    assert_eq!(reopened.resolve(opus).as_deref(), Some(sonnet));
}

#[tokio::test]
async fn failed_model_refresh_keeps_known_model_instead_of_default() {
    let mut state = compact_test_state();
    let inner = Arc::get_mut(&mut state).unwrap();
    inner.expire_models_l1();
    let model = state.resolve_model("test-model").await.unwrap();
    assert_eq!(
        (model.provider.as_str(), model.model.as_str()),
        ("openai", "test")
    );
}

#[tokio::test]
async fn model_refresh_preserves_the_last_nonempty_catalog() {
    let mut state = compact_test_state();
    // No account can reach upstream: the error surfaces and the cache survives.
    assert!(state.refresh_models().await.is_err());
    assert_eq!(state.models().await.unwrap()[0].id, "test-model");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let app = axum::Router::new()
            .route(
                "/empty",
                axum::routing::get(|| async { r#"{"models":[]}"# }),
            )
            .route(
                "/",
                axum::routing::get(|| async {
                    r#"{"models":[{"id":"new","model":"m","provider":"openai"}]}"#
                }),
            );
        axum::serve(listener, app).await.unwrap();
    });
    let inner = Arc::get_mut(&mut state).unwrap();
    inner
        .accounts
        .upsert(
            &serde_json::from_value(serde_json::json!({
                "user": {"email": "a@example.com"},
                "device_id": "1".repeat(64),
                "access_token": "tok"
            }))
            .unwrap(),
        )
        .unwrap();
    inner
        .accounts
        .set_use_status("a@example.com", "enable")
        .unwrap();
    inner.dispatcher.client.models_url = Some(format!("{url}empty"));
    assert!(matches!(
        state.refresh_models().await,
        Err(GatewayError::Upstream { status: 502, .. })
    ));
    assert_eq!(state.models().await.unwrap()[0].id, "test-model");

    // Automatic refresh treats an empty catalog as a failure and backs off.
    Arc::get_mut(&mut state).unwrap().expire_models_l1();
    assert_eq!(
        state.resolve_model("test-model").await.unwrap().id,
        "test-model"
    );

    // Manual refresh bypasses backoff and replaces the stale copy.
    Arc::get_mut(&mut state)
        .unwrap()
        .dispatcher
        .client
        .models_url = Some(url.clone());
    assert_eq!(state.models().await.unwrap()[0].id, "test-model");
    assert_eq!(state.refresh_models().await.unwrap(), 1);
    assert_eq!(state.models().await.unwrap()[0].id, "new");

    // No cached catalog on a cold start. The first failure and its backoff are distinct.
    let inner = Arc::get_mut(&mut state).unwrap();
    inner.catalog = ModelCatalog::default();
    inner.dispatcher.client.models_url = Some(format!("{url}empty"));
    for expected in [502, 503] {
        let error = state.models().await.unwrap_err();
        assert_eq!(error.status_and_message().0.as_u16(), expected);
    }
}

#[tokio::test]
async fn concurrent_catalog_reads_share_one_fetch() {
    let catalog = ModelCatalog::default();
    let calls = std::cell::Cell::new(0);
    let fetch = || async {
        calls.set(calls.get() + 1);
        tokio::task::yield_now().await;
        Ok(vec![
            serde_json::from_value(serde_json::json!({
                "id":"shared", "model":"m", "provider":"openai"
            }))
            .unwrap(),
        ])
    };
    let (first, second) =
        tokio::join!(catalog.models(None, fetch()), catalog.models(None, fetch()));
    assert_eq!(first.unwrap()[0].id, "shared");
    assert_eq!(second.unwrap()[0].id, "shared");
    assert_eq!(calls.get(), 1);
}
