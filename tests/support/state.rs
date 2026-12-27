use super::*;

use crate::config::RuntimeConfig;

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
    let config = Arc::new(RuntimeConfigHandle::new(RuntimeConfig {
        raycast_signature_secret: "secret".into(),
        api_key: "test-key".into(),
        ..Default::default()
    }));
    let client = RaycastClient::new(config.clone(), statistics.clone());
    let vision = Arc::new(
        crate::vision::VisionStore::new(
            db.clone(),
            std::env::temp_dir().join(format!("r2a-vision-state-{}", std::process::id())),
        )
        .unwrap(),
    );
    let mut state = AppState::new(AppDeps {
        config,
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
