use super::*;

fn entry(brand: &str, name: &str) -> ModelEntry {
    let extra = serde_json::json!({ "provider_brand": brand, "provider_name": name })
        .as_object()
        .unwrap()
        .clone();
    ModelEntry {
        id: format!("{brand}-{name}"),
        object: "model",
        created: 0,
        owned_by: String::new(),
        extra,
    }
}

#[test]
fn providers_dedupe_by_brand_and_disambiguate_shared_labels() {
    let entries = vec![
        entry("openai", "OpenAI"),
        entry("openai", "Groq"),
        entry("meta", "Vercel"),
        entry("zai", "Vercel"),
        entry("meta", "Vercel"),
    ];
    let got: Vec<_> = providers(&entries)
        .into_iter()
        .map(|p| (p.value, p.label))
        .collect();
    assert_eq!(
        got,
        [
            ("openai".to_string(), "OpenAI / Groq".to_string()),
            ("meta".to_string(), "Vercel (meta)".to_string()),
            ("zai".to_string(), "Vercel (zai)".to_string()),
        ]
    );
}

#[tokio::test]
async fn alias_endpoints_enforce_single_mapping_and_validate_models() {
    // compact_test_state 的模型表里只有 "test-model"。
    let state = crate::server::state::compact_test_state();
    let create = |alias: &str, model_id: &str| {
        create_alias(
            State(state.clone()),
            Json(CreateAliasParams {
                alias: alias.into(),
                model_id: model_id.into(),
            }),
        )
    };
    let status = |r: Result<StatusCode, GatewayError>| match r {
        Ok(code) => code,
        Err(e) => e.status_and_message().0,
    };

    assert_eq!(
        status(create("claude-sonnet-5-5", "test-model").await),
        StatusCode::OK
    );
    // 同一别名重复添加(无论目标是否相同)→ 400,且原映射不变。
    assert_eq!(
        status(create("claude-sonnet-5-5", "test-model").await),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        state.aliases.resolve("claude-sonnet-5-5").as_deref(),
        Some("test-model")
    );
    // 重复添加同一映射 → 提示"已存在";别名已指向别的模型 → 提示先删除。
    let message = |r: Result<StatusCode, GatewayError>| r.unwrap_err().status_and_message().1;
    assert!(message(create("claude-sonnet-5-5", "test-model").await).contains("无需重复添加"));
    state.aliases.create("moved", "elsewhere").unwrap();
    assert!(message(create("moved", "test-model").await).contains("请先删除原映射"));
    state.aliases.delete("moved").unwrap();
    // 目标模型不存在 → 404，自映射或空别名 → 400。
    assert_eq!(
        status(create("other", "missing").await),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status(create("test-model", "test-model").await),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        status(create("  ", "test-model").await),
        StatusCode::BAD_REQUEST
    );

    let delete = |alias: &str| {
        delete_alias(
            State(state.clone()),
            Json(DeleteAliasParams {
                alias: alias.into(),
            }),
        )
    };
    assert_eq!(status(delete("claude-sonnet-5-5").await), StatusCode::OK);
    assert_eq!(
        status(delete("claude-sonnet-5-5").await),
        StatusCode::NOT_FOUND
    );
    // 删除后别名可以重新指向别的模型。
    assert_eq!(
        status(create("claude-sonnet-5-5", "test-model").await),
        StatusCode::OK
    );
}

#[test]
fn matches_combines_brand_and_tier_filters() {
    let mut plus = entry("openai", "OpenAI");
    plus.extra
        .insert("in_better_ai_subscription".into(), true.into());
    let mut pro = entry("openai", "OpenAI");
    pro.extra
        .insert("in_better_ai_subscription".into(), false.into());
    let missing = entry("meta", "Vercel"); // 字段缺失 → 按 Pro 处理

    assert!(matches(&plus, None, None));
    assert!(matches(&plus, None, Some(true)) && !matches(&plus, None, Some(false)));
    assert!(matches(&pro, None, Some(false)) && !matches(&pro, None, Some(true)));
    assert!(matches(&missing, None, Some(false)) && !matches(&missing, None, Some(true)));
    assert!(matches(&plus, Some("openai"), Some(true)));
    assert!(!matches(&plus, Some("meta"), Some(true)));
}
