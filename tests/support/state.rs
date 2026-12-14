use super::*;

pub(crate) fn test_regions() -> Arc<crate::geo::EgressResolver> {
    Arc::new(crate::geo::EgressResolver::new(
        reqwest::Client::new(),
        crate::geo::machine_region(),
    ))
}

pub(crate) fn compact_test_state() -> SharedState {
    let db = crate::storage::db::Db::open(":memory:").unwrap();
    let accounts = Arc::new(AccountStore::new(db.clone()));
    let statistics = Arc::new(crate::statistics::store::StatisticsStore::new(db.clone()));
    let log = Arc::new(RequestLogStore::new(db.clone()));
    let settings = Arc::new(Settings {
        raycast_signature_secret: "secret".into(),
        api_key: "test-key".into(),
        dashboard_password: None,
        dashboard_session_secret: None,
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        bind_addr_dual: None,
        upstream_timeout_secs: 20,
        accounts_db: ":memory:".into(),
    });
    let client = RaycastClient::new(settings.clone(), statistics.clone());
    let vision = Arc::new(
        crate::vision::VisionStore::new(
            db.clone(),
            std::env::temp_dir().join(format!("r2a-vision-state-{}", std::process::id())),
        )
        .unwrap(),
    );
    let mut state = AppState::new(AppDeps {
        settings,
        client,
        accounts,
        log,
        statistics,
        db,
        regions: test_regions(),
        vision,
    })
    .unwrap();
    state.models_cache = RwLock::new(Some(ModelsCache {
        fetched_at: Instant::now(),
        models: vec![
            serde_json::from_value(serde_json::json!({
                "id": "test-model", "model": "test", "provider": "openai", "context": 32,
                "abilities": {
                    "tools": {"supported": true},
                    "reasoning_effort": {"supported": true, "options": ["low", "high"], "default": "high"}
                }
            }))
            .unwrap(),
        ],
    }));
    Arc::new(state)
}
