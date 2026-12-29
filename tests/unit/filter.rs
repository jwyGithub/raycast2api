use super::*;
use crate::test_images::{IMAGE_MODEL, ImageFixture, json_response};
use axum::http::StatusCode;
use serde_json::json;

#[test]
fn existing_filter_table_reopens_with_instruction_only_defaults() {
    use diesel::connection::SimpleConnection;
    let db = crate::storage::db::Db::open(":memory:").unwrap();
    db.lock().batch_execute(
        "CREATE TABLE filter_rules (id INTEGER PRIMARY KEY, name TEXT, match_text TEXT,
          replace_text TEXT, enabled INTEGER, sort_order INTEGER, created_at INTEGER, updated_at INTEGER);
         INSERT INTO filter_rules VALUES (1, 'sample', 'old', 'new', 1, 1, 0, 0);",
    ).unwrap();
    for _ in 0..2 {
        let filters = FilterStore::new(db.clone()).unwrap().snapshot().unwrap();
        let mut instructions = String::from("old");
        let mut user = instructions.clone();
        let hits = filters
            .apply([
                (Scope::Instructions, &mut instructions),
                (Scope::User, &mut user),
            ])
            .unwrap();
        assert_eq!(instructions, "new");
        assert_eq!(user, "old");
        assert_eq!(hits[0].count, 1);
    }
}

#[tokio::test]
async fn filter_changes_are_ordered_atomic_and_persistent() {
    let fixture = ImageFixture::new().await;
    let store = &fixture.state.filters;
    let post = |path, body| fixture.post(path, "test-key", body);
    let list = json_response(post("/v1/filter/list", json!({})).await, StatusCode::OK).await;
    assert_eq!(list["data"], json!([]));
    assert!(store.snapshot().is_none());
    for (from, to) in [(" a\n", "b"), ("b", "bb")] {
        json_response(
            post(
                "/v1/filter/create",
                json!({"match_text":from,"replace_text":to}),
            )
            .await,
            StatusCode::OK,
        )
        .await;
    }
    let apply = |filters: Snapshot| {
        let mut text = " a\n a\nA".to_string();
        filters
            .unwrap()
            .apply([(Scope::Instructions, &mut text)])
            .unwrap();
        text
    };
    let original = store.snapshot();
    assert_eq!(apply(original.clone()), "bbbbA");
    for ids in [json!([2, 2]), json!([2]), json!([2, 99])] {
        assert!(
            post("/v1/filter/reorder", json!({"ids":ids}))
                .await
                .status()
                .is_client_error()
        );
    }
    assert_eq!(apply(store.snapshot()), "bbbbA");
    assert_eq!(
        apply(
            FilterStore::new(fixture.state.db.clone())
                .unwrap()
                .snapshot()
        ),
        "bbbbA"
    );
    json_response(
        post("/v1/filter/reorder", json!({"ids":[2,1]})).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(apply(store.snapshot()), "bbA");
    assert_eq!(apply(original), "bbbbA");
    for invalid in [json!({"id":1}), json!({"id":1,"match_text":""})] {
        assert_eq!(
            post("/v1/filter/update", invalid).await.status(),
            StatusCode::BAD_REQUEST
        );
    }
    json_response(
        post("/v1/filter/update", json!({"id":1,"replace_text":""})).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(apply(store.snapshot()), "A");
    json_response(
        post("/v1/filter/update", json!({"id":1,"enabled":false})).await,
        StatusCode::OK,
    )
    .await;
    json_response(
        post("/v1/filter/delete", json!({"id":2})).await,
        StatusCode::OK,
    )
    .await;
    assert!(store.snapshot().is_none());
}

#[tokio::test]
async fn preview_uses_the_active_snapshot_and_rejects_invalid_edits_atomically() {
    let fixture = ImageFixture::new().await;
    let post = |path, body| fixture.post(path, "test-key", body);
    let create = post("/v1/filter/create", json!({"name":"版本", "match_text":r"(?i)version-\d+", "match_mode":"regex", "replace_text":"$1"})).await;
    let rule = &json_response(create, StatusCode::OK).await["data"][0];
    assert_eq!(rule["scopes"], json!(["instructions"]));
    assert_eq!(rule["hit_count"], 0);
    let fingerprint = || fixture.state.filters.snapshot().unwrap().fingerprint;
    let before = fingerprint();
    for invalid in [
        json!({"id":1, "match_text":"[", "enabled":false}),
        json!({"id":1, "match_text":"a*"}),
        json!({"id":1, "match_text":r"\b"}),
        json!({"id":1, "match_text":"a".repeat(4097)}),
        json!({"id":1, "match_mode":"unknown"}),
        json!({"id":1, "scopes":[]}),
    ] {
        assert_eq!(
            post("/v1/filter/update", invalid).await.status(),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(fingerprint(), before);
    }
    assert!(
        post("/v1/filter/update", json!({"id":1, "scopes":["bogus"]}))
            .await
            .status()
            .is_client_error()
    );
    let saved = json_response(post("/v1/filter/list", json!({})).await, StatusCode::OK).await;
    assert_eq!(saved["data"][0], *rule);
    let update = post(
        "/v1/filter/update",
        json!({"id":1, "scopes":["tool", "user"]}),
    )
    .await;
    json_response(update, StatusCode::OK).await;
    let scoped = fingerprint();
    assert_ne!(scoped, before);
    json_response(
        post("/v1/filter/update", json!({"id":1, "match_mode":"literal"})).await,
        StatusCode::OK,
    )
    .await;
    assert_ne!(fingerprint(), scoped);
    json_response(
        post("/v1/filter/update", json!({"id":1, "match_mode":"regex"})).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(fingerprint(), scoped);
    for extra in [
        json!({"match_text":"$1", "replace_text":"清理", "scopes":["user"]}),
        json!({"match_text":"清理", "enabled":false, "scopes":["user"]}),
    ] {
        json_response(post("/v1/filter/create", extra).await, StatusCode::OK).await;
    }
    let text = "Version-123\nversion-2";
    for (scope, expected, rules) in [
        ("user", "清理\n清理", 2),
        ("tool", "$1\n$1", 1),
        ("assistant", text, 0),
        ("instructions", text, 0),
    ] {
        let response = post("/v1/filter/preview", json!({"scope":scope, "text":text})).await;
        let data = &json_response(response, StatusCode::OK).await["data"];
        assert_eq!(data["text"], expected);
        let hits = data["hits"].as_array().unwrap();
        assert_eq!(hits.len(), rules);
        for (index, hit) in hits.iter().enumerate() {
            assert_eq!(hit["id"], index + 1);
            assert_eq!(hit["count"], 2);
            assert_eq!(hit["scopes"][scope], 2);
        }
    }
    assert!(fixture.posts.lock().unwrap().is_empty());
    assert_eq!(fixture.state.log.count().unwrap(), 0);
}

#[tokio::test]
async fn sent_scopes_and_historical_log_counts_match_the_final_body() {
    let fixture = ImageFixture::new().await;
    let post = |path, body| fixture.post(path, "test-key", body);
    let rule = json!({"name":"编号", "match_mode":"regex", "match_text":r"ticket-\d+", "replace_text":"已隐藏", "scopes":["instructions","user"]});
    json_response(post("/v1/filter/create", rule).await, StatusCode::OK).await;
    let response = post(
        "/v1/chat/completions",
        json!({"model":"draw", "messages":[
            {"role":"system","content":"ticket-1"},
            {"role":"user","content":"ticket-2 ticket-3"},
            {"role":"assistant","content":"ticket-4"},
            {"role":"user","content":"ticket-5"}
        ]}),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    axum::body::to_bytes(response.into_body(), 256 * 1024)
        .await
        .unwrap();
    let sent = fixture.posts.lock().unwrap().last().unwrap().clone();
    assert!(
        sent["additional_system_instructions"]
            .as_str()
            .unwrap()
            .contains("已隐藏")
    );
    assert_eq!(sent["messages"][0]["content"]["text"], "已隐藏 已隐藏");
    assert_eq!(sent["messages"][1]["content"]["text"], "ticket-4");
    assert_eq!(sent["messages"][2]["content"]["text"], "已隐藏");
    assert!(sent.get("filter_hits").is_none());
    let rules = json_response(post("/v1/filter/list", json!({})).await, StatusCode::OK).await;
    assert_eq!(rules["data"][0]["hit_count"], 4);
    json_response(
        post("/v1/filter/delete", json!({"id":1})).await,
        StatusCode::OK,
    )
    .await;
    let logs = json_response(post("/v1/logs/list", json!({})).await, StatusCode::OK).await;
    let entry = &logs["data"]["items"][0];
    let expected = json!([{"id":1, "name":"编号", "match_mode":"regex", "count":4, "scopes":{"instructions":1,"user":3}}]);
    assert_eq!(entry["filter_hits"], expected);
    let detail = json_response(
        post("/v1/logs/detail", json!({"request_id":entry["request_id"]})).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(detail["data"]["filter_hits"], expected);
}

#[tokio::test]
async fn filter_only_changes_outgoing_instruction_and_message_text() {
    let fixture = ImageFixture::new().await;
    let rule = json!({"name":"literal", "match_text":"draw", "replace_text":"draw!", "scopes":["instructions","user","assistant"]});
    json_response(
        fixture.post("/v1/filter/create", "test-key", rule).await,
        StatusCode::OK,
    )
    .await;
    let messages = json!([{"role":"user","content":"draw"},{"role":"assistant","content":"draw"},{"role":"user","content":"draw"}]);
    for (path, body) in [
        (
            "/v1/messages",
            json!({"model":"draw","max_tokens":100,"system":"draw","messages":messages}),
        ),
        (
            "/v1/responses",
            json!({"model":"draw","instructions":"draw","input":messages,"stream":true}),
        ),
        (
            "/v1/chat/completions",
            json!({"model":"draw","messages":[{"role":"system","content":"draw"},{"role":"assistant","content":"draw"},{"role":"user","content":"draw"}]}),
        ),
        (
            "/v1/images/generations",
            json!({"model":IMAGE_MODEL,"prompt":"draw"}),
        ),
    ] {
        let response = fixture.post(path, "test-key", body).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        axum::body::to_bytes(response.into_body(), 256 * 1024)
            .await
            .unwrap();
        let sent = fixture.posts.lock().unwrap();
        let request = sent.last().unwrap();
        assert!(request.get("filters").is_none());
        assert!(!request["model"].as_str().unwrap().contains('!'));
        if path != "/v1/images/generations" {
            assert!(
                request["additional_system_instructions"]
                    .as_str()
                    .unwrap()
                    .contains("draw!"),
                "{path}"
            );
        }
        for message in request["messages"].as_array().unwrap() {
            assert_eq!(message["content"]["text"], "draw!", "{path}");
        }
    }
}

#[tokio::test]
async fn import_is_atomic_and_exports_only_ordered_configuration() {
    let fixture = ImageFixture::new().await;
    let post = |path, body| fixture.post(path, "test-key", body);
    let rules = json!({"rules":[
        {"name":"a","match_text":"old", "replace_text":"new", "scopes":["user"], "match_mode":"literal", "enabled":false},
        {"name":"b","match_text":r"(?P<prefix>[a-z]+)-(\d+)","replace_text":"$2:$prefix:$$:$HOME:$0", "match_mode":"regex", "scopes":["instructions"], "enabled":true}
    ]});
    json_response(
        post("/v1/filter/import", rules.clone()).await,
        StatusCode::OK,
    )
    .await;
    let exported = json_response(post("/v1/filter/export", json!({})).await, StatusCode::OK).await;
    assert_eq!(exported["data"], rules);
    let mut invalid = rules.clone();
    invalid["rules"][1]["match_text"] = json!("(");
    assert_eq!(
        post("/v1/filter/import", invalid).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(fixture.state.filters.list().unwrap().len(), 2);
    let preview = json_response(
        post(
            "/v1/filter/preview",
            json!({"scope":"instructions","text":"abc-42"}),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(preview["data"]["text"], "42:abc:$:$HOME:abc-42");
    let result = json_response(
        post("/v1/filter/import", exported["data"].clone()).await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(result["data"][2]["id"], 3);
    assert_eq!(result["data"][3]["name"], "b");
}

#[tokio::test]
async fn tool_scopes_preserve_schema_values_and_round_trip_names() {
    let fixture = ImageFixture::new().await;
    let post = |path, body| fixture.post(path, "test-key", body);
    let replacement = "new\"line\n\\";
    let rules = json!({"rules":[
        {"match_text":"old", "replace_text":replacement, "scopes":["tool_description","tool_parameters","tool_arguments"]},
        {"match_text":"^lookup_(.+)$", "replace_text":"find_$1", "match_mode":"regex", "scopes":["tool_name"]},
        {"match_text":"(lookup|find)_task", "replace_text":"wrong", "match_mode":"regex", "scopes":["tool_arguments"]}
    ]});
    json_response(post("/v1/filter/import", rules).await, StatusCode::OK).await;
    let schema = json!({"type":"object", "required":["old"], "properties":{
        "old":{"type":"array","items":{"oneOf":[{"description":"old","enum":["old"]}]}},
        "description":{"type":"string","default":"old"}},
        "examples":[{"description":"old"}],"$defs":{"x":{"description":"old"}}});
    let args = json!({"old":[1,true,null,{"nested":"old"}],"query":"select:lookup_task, other, lookup_task "});
    let request = json!({"model":"draw", "tools":[{"type":"function","function":{
        "name":"lookup_task", "description":"old", "parameters":schema}}],
        "tool_choice":{"type":"function","function":{"name":"lookup_task"}},
        "messages":[{"role":"user","content":"old"},
            {"role":"assistant","tool_calls":[{"id":"prev","type":"function","function":{"name":"lookup_task","arguments":args.to_string()}}]},
            {"role":"tool","tool_call_id":"prev","content":"old"},
            {"role":"user","content":"echo named tool"}]});
    for stream in [false, true] {
        let mut body = request.clone();
        body["stream"] = json!(stream);
        let response = post("/v1/chat/completions", body).await;
        assert_eq!(response.status(), StatusCode::OK);
        let raw = axum::body::to_bytes(response.into_body(), 256 * 1024)
            .await
            .unwrap();
        let text = std::str::from_utf8(&raw).unwrap();
        assert!(
            text.contains("lookup_task") && !text.contains("find_task"),
            "{text}"
        );
        assert!(text.contains("select:lookup_task") && text.contains("next"));
        if !stream {
            let reply: serde_json::Value = serde_json::from_slice(&raw).unwrap();
            assert_eq!(
                reply["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
                "lookup_task"
            );
        }
    }
    let sent = fixture.posts.lock().unwrap()[0].clone();
    let function = &sent["tools"][0]["function"];
    assert_eq!(function["name"], "find_task");
    assert_eq!(function["description"], replacement);
    let params = &function["parameters"];
    assert_eq!(
        params["properties"]["old"]["items"]["oneOf"][0]["description"],
        replacement
    );
    assert_eq!(
        params["properties"]["old"]["items"]["oneOf"][0]["enum"][0],
        "old"
    );
    assert_eq!(params["examples"], schema["examples"]);
    assert_eq!(params["required"][0], "old");
    assert_eq!(params["$defs"]["x"]["description"], replacement);
    assert_eq!(sent["tool_choice"], "find_task");
    let history = &sent["messages"][1]["tool_calls"][0];
    assert_eq!(history["function"]["name"], "find_task");
    assert_eq!(history["id"], "prev");
    let parsed: serde_json::Value =
        serde_json::from_str(history["function"]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(
        parsed,
        json!({"old":[1,true,null,{"nested":replacement}],"query":"select:find_task, other, find_task "})
    );
    assert_eq!(sent["messages"][2]["name"], "find_task");
    assert_eq!(sent["messages"][2]["content"]["text"], "old");
    assert_eq!(sent["messages"][2]["tool_call_id"], "prev");
    let log = fixture.state.log.list((1, 10), None, None).unwrap();
    let hits = &log.items[0].filter_hits;
    assert_eq!(hits[0].scopes[&Scope::ToolDescription], 1);
    assert_eq!(hits[0].scopes[&Scope::ToolParameters], 2);
    assert_eq!(hits[0].scopes[&Scope::ToolArguments], 1);
    assert_eq!(hits[1].scopes[&Scope::ToolName], 1);
    assert_eq!(hits.len(), 2);
    let mut conflict = request.clone();
    conflict["tools"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"function","function":{"name":"find_task"}}));
    assert_eq!(
        post("/v1/chat/completions", conflict).await.status(),
        StatusCode::BAD_REQUEST
    );
    json_response(
        post(
            "/v1/filter/update",
            json!({"id":2,"replace_text":"web_search"}),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        post("/v1/chat/completions", request).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(fixture.posts.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn tool_names_round_trip_through_messages_and_responses() {
    let fixture = ImageFixture::new().await;
    let post = |path, body| fixture.post(path, "test-key", body);
    json_response(
        post(
            "/v1/filter/create",
            json!({
                "match_text":"lookup_task", "replace_text":"find_task", "scopes":["tool_name"]
            }),
        )
        .await,
        StatusCode::OK,
    )
    .await;
    for (path, request) in [
        (
            "/v1/messages",
            json!({
                "model":"draw", "max_tokens":100,
                "tools":[{"name":"lookup_task", "input_schema":{"type":"object"}}],
                "tool_choice":{"type":"tool", "name":"lookup_task"},
                "messages":[{"role":"user","content":"echo named tool"}]
            }),
        ),
        (
            "/v1/responses",
            json!({
                "model":"draw", "input":"echo named tool",
                "tools":[{"type":"function", "name":"lookup_task", "parameters":{"type":"object"}}],
                "tool_choice":{"type":"function", "name":"lookup_task"}
            }),
        ),
    ] {
        for stream in [false, true] {
            let mut body = request.clone();
            body["stream"] = json!(stream);
            let response = post(path, body).await;
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024)
                .await
                .unwrap();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(status, StatusCode::OK, "{path}: {text}");
            assert_eq!(
                fixture.posts.lock().unwrap().last().unwrap()["tool_choice"],
                "find_task"
            );
            assert!(
                text.contains("select:lookup_task") && !text.contains("find_task"),
                "{path}: {text}"
            );
        }
    }
}

#[tokio::test]
async fn tool_preview_preserves_grammar_and_json_structure() {
    let fixture = ImageFixture::new().await;
    let post = |path, body| fixture.post(path, "test-key", body);
    json_response(post("/v1/filter/create", json!({
        "match_mode":"regex", "match_text":"(?P<stem>old)([0-9]*)", "replace_text":"new_${stem}_${2}",
        "scopes":["tool_name","tool_description","tool_arguments","tool_parameters"]
    })).await, StatusCode::OK).await;
    for (scope, text, expected) in [
        ("tool_name", "old1", "new_old_1"),
        (
            "tool_description",
            "old2\n\nInput grammar:\nold3",
            "new_old_2\n\nInput grammar:\nold3",
        ),
        (
            "tool_parameters",
            r#"{"description":"old4","const":"old"}"#,
            r#"{"description":"new_old_4","const":"old"}"#,
        ),
        (
            "tool_arguments",
            r#"{"old":["old5",true,1234567890123456789012345]}"#,
            r#"{"old":["new_old_5",true,1234567890123456789012345]}"#,
        ),
    ] {
        let response = json_response(
            post("/v1/filter/preview", json!({"scope":scope, "text":text})).await,
            StatusCode::OK,
        )
        .await;
        let output = response["data"]["text"].as_str().unwrap();
        if text.starts_with('{') {
            let parse = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
            assert_eq!(parse(output), parse(expected));
        } else {
            assert_eq!(output, expected);
        }
        assert_eq!(response["data"]["hits"][0]["scopes"][scope], 1);
    }
    for (scope, text) in [
        ("tool_parameters", "{"),
        ("tool_arguments", "{"),
        ("tool_name", "old name"),
    ] {
        assert_eq!(
            post("/v1/filter/preview", json!({"scope":scope, "text":text}))
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
}

#[tokio::test]
async fn selection_aliases_decode_escapes_and_limit_growth() {
    let fixture = ImageFixture::new().await;
    let store = &fixture.state.filters;
    store
        .create(
            serde_json::from_value(
                json!({"match_text":"lookup", "replace_text":"x", "scopes":["tool_name"]}),
            )
            .unwrap(),
        )
        .unwrap();
    let filters = store.snapshot().unwrap();
    let mut run = filters.run();
    let aliases = run
        .tools(&mut [json!({"type":"local_tool","function":{"name":"lookup"}})])
        .unwrap();
    let mut args = r#"{"query":"\u0073elect:lookup"}"#.to_string();
    run.arguments(&mut args, &aliases).unwrap();
    assert_eq!(args, r#"{"query":"select:x"}"#);
    let mut call = crate::core::ToolCall {
        id: "a".into(),
        name: "search".into(),
        arguments: r#"{"query":"select:x,x"}"#.into(),
    };
    let mut budget = 9;
    assert!(aliases.restore(&mut call, &mut budget).is_err());
    assert_eq!(call.arguments, r#"{"query":"select:x,x"}"#);
}

#[tokio::test]
async fn filter_rejects_excess_growth_before_allocation() {
    let fixture = ImageFixture::new().await;
    let store = &fixture.state.filters;
    store
        .create(
            serde_json::from_value(json!({"match_text":"x", "replace_text":"x".repeat(4096)}))
                .unwrap(),
        )
        .unwrap();
    let filters = store.snapshot().unwrap();
    let mut text = "x".repeat(4096);
    assert!(filters.apply([(Scope::Instructions, &mut text)]).is_err());
    assert_eq!(text.len(), 4096);
    store.update(serde_json::from_value(json!({"id":1, "match_mode":"regex", "match_text":"(x+)", "replace_text":"$1".repeat(2050)})).unwrap()).unwrap();
    assert!(
        store
            .snapshot()
            .unwrap()
            .apply([(Scope::Instructions, &mut text)])
            .is_err()
    );
    assert_eq!(text.len(), 4096);
}
