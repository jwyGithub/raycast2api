use super::messages::{
    IMAGE_REPLAY_PLACEHOLDER, append_placeholders, strip_generated_image_markdown,
};
use super::*;
use crate::core::message::Attachment;
use crate::core::message::{Message, Role};
use base64::Engine;

/// 测试用固定地区身份;`with_user_preferences` 断言以其字段为准。
fn test_region() -> crate::geo::Region {
    crate::geo::Region {
        locale: "zh-CN".to_string(),
        timezone: "Asia/Shanghai".to_string(),
    }
}

fn test_region_en() -> crate::geo::Region {
    crate::geo::Region {
        locale: "en-US".to_string(),
        timezone: "Europe/Berlin".to_string(),
    }
}

fn sample_png() -> Attachment {
    Attachment::Inline {
        media_type: "image/png".into(),
        data: sample_png_data(),
    }
}

fn sample_png_data() -> Vec<u8> {
    // 1x1 PNG bytes.
    base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
        .unwrap()
}

fn request_with(messages: Vec<Message>) -> RaycastChatRequest {
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = messages;
    build_chat_request(
        &canonical,
        "openai",
        "test",
        &test_region(),
        test_abilities(),
    )
}

/// 指纹回归:无图请求的 wire 字节必须与加图功能之前完全一致。
/// pending_uploads 是 serde(skip) 侧车,不参与序列化。
#[test]
fn plain_text_request_wire_is_unchanged_by_image_support() {
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = vec![
        Message::text(Role::System, "Be brief"),
        Message::text(Role::User, "hello"),
    ];
    canonical.system = Some("Be brief".into());
    let request = build_chat_request(
        &canonical,
        "openai",
        "test",
        &test_region(),
        test_abilities(),
    );
    let json = serde_json::to_value(&request).unwrap();
    let messages = json["messages"].as_array().unwrap();
    // 每条消息只有 role/content,content 只有 text — 没有 attachments 字段。
    for message in messages {
        let obj = message.as_object().unwrap();
        assert!(obj.keys().all(|k| k == "role" || k == "content"), "{obj:?}");
        assert!(obj["content"].as_object().unwrap().contains_key("text"));
        assert!(
            !obj["content"]
                .as_object()
                .unwrap()
                .contains_key("attachments")
        );
    }
    assert!(request.pending_uploads.is_empty());
}

/// 指纹回归(2026-11-25 抓包对齐 + bundle `p6r`/`JAt`):
/// - `mid_conversation` 透传模型能力,三种形态:
///   双能力 → `{system_messages:true, tool_changes:true}`(抓包 claude-sonnet-5-5);
///   仅 system messages → 只有 `system_messages` 键(客户端把 `tool_changes`
///   留成 undefined,序列化时丢弃);
///   无能力 → 整个字段省略(抓包 gemini-4-neon:线上目录 70 个模型里 48 个
///   是这种,此前网关对它们全部硬发双 true);
/// - `tool_choice` 仅在调用方显式选择时出现,带工具也不默认注入。
#[test]
fn mid_conversation_follows_model_abilities_and_tool_choice_is_never_defaulted() {
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = vec![Message::text(Role::User, "hi")];
    canonical.tools = vec![crate::core::tools::ToolDef::Remote {
        name: "web_search".into(),
    }];
    let build = |mid_conversation| {
        serde_json::to_value(build_chat_request(
            &canonical,
            "openai",
            "test",
            &test_region(),
            ModelAbilities {
                mid_conversation,
                ..Default::default()
            },
        ))
        .unwrap()
    };
    use crate::raycast::wire::RaycastMidConversation as Mid;

    assert_eq!(
        build(Some(Mid::Both))["mid_conversation"],
        serde_json::json!({"system_messages": true, "tool_changes": true})
    );
    assert_eq!(
        build(Some(Mid::SystemMessages))["mid_conversation"],
        serde_json::json!({"system_messages": true})
    );
    assert!(build(None).get("mid_conversation").is_none());

    for request in [build(Some(Mid::Both)), build(None)] {
        assert!(
            request.get("tool_choice").is_none(),
            "no default tool_choice"
        );
    }

    // 显式选择时照发。
    canonical.tool_choice = Some(crate::core::tools::ToolChoice::Required);
    let request = build_chat_request(
        &canonical,
        "openai",
        "test",
        &test_region(),
        test_abilities(),
    );
    assert_eq!(request.tool_choice.as_deref(), Some("required"));
}

/// 真客户端 `X5i`(2026-12-07 抓包 70/70 个 local_tool 全部经过):
/// 剥顶层 `$schema`、钉成 `type:"object"`、注入
/// `__raycast_tool_call_description` 到 properties 与 required;其余键原样保留。
#[test]
fn host_tools_gain_the_client_call_description_argument() {
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = vec![Message::text(Role::User, "hi")];
    // Claude Code 的 input_schema 形态:带 $schema 与 additionalProperties。
    canonical.tools = vec![crate::core::tools::ToolDef::Local {
        name: "Bash".into(),
        description: Some("Run a command".into()),
        parameters: serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": { "command": { "type": "string" } },
            "required": ["command"]
        }),
    }];
    let request = build_chat_request(
        &canonical,
        "anthropic",
        "test",
        &test_region(),
        test_abilities(),
    );
    let function = &request.tools[0]["function"];
    assert_eq!(request.tools[0]["type"], "local_tool");
    let parameters = &function["parameters"];
    assert!(parameters.get("$schema").is_none(), "{parameters}");
    assert_eq!(parameters["type"], "object");
    assert_eq!(parameters["additionalProperties"], false);
    assert_eq!(parameters["properties"]["command"]["type"], "string");
    assert_eq!(
        parameters["properties"][crate::raycast::wire::TOOL_CALL_DESCRIPTION_ARG],
        serde_json::json!({
            "type": "string",
            "description": "Summary of this call for the user; see <tool_call_descriptions>."
        })
    );
    assert_eq!(
        parameters["required"],
        serde_json::json!(["command", "__raycast_tool_call_description"])
    );
    // 远端工具(服务端执行)不带该参数。
    let remote = request
        .tools
        .iter()
        .find(|tool| tool["type"] == "remote_tool")
        .unwrap();
    assert_eq!(
        remote,
        &serde_json::json!({"type": "remote_tool", "name": "web_search"})
    );
}

/// `X5i` 的边界与客户端一致:非 object 类型原样返回;无 `type` 也钉成
/// object;非对象的 properties / 非数组的 required 被替换;已含该参数的
/// required 不重复;嵌套层的 `$schema` 不动(只剥顶层)。
#[test]
fn call_description_injection_mirrors_the_client_edge_cases() {
    use crate::raycast::builder::tools::with_call_description;

    let untouched = serde_json::json!({"type": "string", "description": "free text"});
    assert_eq!(with_call_description(untouched.clone()), untouched);

    let pinned = with_call_description(serde_json::json!({}));
    assert_eq!(pinned["type"], "object");
    assert_eq!(
        pinned["required"],
        serde_json::json!(["__raycast_tool_call_description"])
    );

    let replaced = with_call_description(serde_json::json!({
        "properties": "not an object",
        "required": ["kept", 7, null]
    }));
    assert_eq!(
        replaced["properties"].as_object().unwrap().len(),
        1,
        "non-object properties are dropped, only the call description remains"
    );
    assert_eq!(
        replaced["required"],
        serde_json::json!(["kept", "__raycast_tool_call_description"])
    );

    let already = with_call_description(serde_json::json!({
        "required": ["__raycast_tool_call_description"]
    }));
    assert_eq!(
        already["required"],
        serde_json::json!(["__raycast_tool_call_description"])
    );

    let nested = with_call_description(serde_json::json!({
        "properties": { "item": { "$schema": "https://example.com/nested" } }
    }));
    assert_eq!(
        nested["properties"]["item"]["$schema"],
        "https://example.com/nested"
    );
}

/// 指令块挂载条件对齐 bundle `vta`:仅当 wire 上有 host 执行的 local_tool
/// 时追加到 additional_system_instructions 末尾(`g6t`:system + 后缀);
/// 只有服务端执行的 remote_tool 时不追加。
///
/// 客户端的判定是"模型工具目录非空"(`hasHostExecutedTools: t.size > 0`),
/// 与该工具的 schema 是否真的被注入了调用描述参数无关:参数类型不是
/// `object` 的工具不被注入(`X5i` 原样返回),但指令块照样追加。
#[test]
fn call_description_instruction_rides_only_with_host_executed_tools() {
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = vec![Message::text(Role::User, "hi")];
    canonical.system = Some("You are terse.".into());
    let local = |parameters: serde_json::Value| crate::core::tools::ToolDef::Local {
        name: "run".into(),
        description: None,
        parameters,
    };
    let mut build = |tools| {
        canonical.tools = tools;
        build_chat_request(
            &canonical,
            "openai",
            "test",
            &test_region(),
            test_abilities(),
        )
    };
    let instructions = |request: &RaycastChatRequest| {
        request
            .additional_system_instructions
            .as_deref()
            .unwrap()
            .to_string()
    };

    let with_local = build(vec![local(serde_json::json!({"type": "object"}))]);
    let with_local = instructions(&with_local);
    assert!(with_local.starts_with("<user-preferences>"));
    assert!(with_local.ends_with("</tool_call_descriptions>"));
    // user-preferences → 调用方 system → 指令块,块间一个空行。
    let without_instruction = strip_call_description(&with_local);
    assert!(
        without_instruction.ends_with("\n\nYou are terse."),
        "{without_instruction}"
    );

    let remote_only = build(vec![crate::core::tools::ToolDef::Remote {
        name: "web_search".into(),
    }]);
    assert_eq!(instructions(&remote_only), without_instruction);

    // 参数类型不是 object:没有注入调用描述参数,指令块仍然追加。
    let non_object = build(vec![local(serde_json::json!({
        "type": "string",
        "description": "free text"
    }))]);
    assert_eq!(
        non_object.tools[0]["function"]["parameters"],
        serde_json::json!({"type": "string", "description": "free text"})
    );
    assert_eq!(instructions(&non_object), with_local);
}

/// 去掉末尾的指令块,留下 user-preferences + 调用方 system。
fn strip_call_description(instructions: &str) -> &str {
    instructions
        .strip_suffix(crate::raycast::wire::TOOL_CALL_DESCRIPTIONS_INSTRUCTION)
        .expect("instruction is the trailing block")
        .strip_suffix("\n\n")
        .expect("blocks are separated by one blank line")
}

#[test]
fn mid_conversation_ability_derives_from_the_model_catalog() {
    use crate::raycast::capabilities::model_mid_conversation;
    use crate::raycast::wire::{RaycastMidConversation, RaycastRawModel};

    let model = |json: &str| -> RaycastRawModel { serde_json::from_str(json).unwrap() };

    // 线上目录形态(claude-sonnet-5-5 / gpt-6.2-sol):双键 → 双 true。
    let both = model(
        r#"{"id":"a","model":"m","provider":"anthropic","abilities":{
        "mid_conversation_system_messages":{"supported":true},
        "mid_conversation_tool_changes":{"supported":true}}}"#,
    );
    assert_eq!(
        serde_json::to_value(model_mid_conversation(&both)).unwrap(),
        serde_json::json!({"system_messages":true,"tool_changes":true})
    );

    // 只有 tool_changes 能力(客户端 `JAt`:它蕴含 system messages)。
    let tool_only = model(
        r#"{"id":"a","model":"m","provider":"anthropic","abilities":{
        "mid_conversation_tool_changes":{"supported":true}}}"#,
    );
    assert_eq!(
        model_mid_conversation(&tool_only),
        Some(RaycastMidConversation::Both)
    );

    // 只有 system_messages 能力:wire 上没有 tool_changes 键。
    let system_only = model(
        r#"{"id":"a","model":"m","provider":"anthropic","abilities":{
        "mid_conversation_system_messages":{"supported":true}}}"#,
    );
    assert_eq!(
        serde_json::to_value(model_mid_conversation(&system_only)).unwrap(),
        serde_json::json!({"system_messages":true})
    );

    // gemini 全系 / 旧模型:两个键都没有 → 字段省略(抓包 gemini-4-neon)。
    let none = model(
        r#"{"id":"g","model":"gemini-4-neon","provider":"google","abilities":{
        "tools":{"supported":true},"vision":{"supported":true}}}"#,
    );
    assert!(model_mid_conversation(&none).is_none());

    // 客户端只认 `{supported:true}`:显式 false、裸 true 都不算。
    let unsupported = model(
        r#"{"id":"a","model":"m","provider":"anthropic","abilities":{
        "mid_conversation_system_messages":{"supported":false},
        "mid_conversation_tool_changes":true}}"#,
    );
    assert!(model_mid_conversation(&unsupported).is_none());

    // BYOK node-extension 模型无论能力如何都不发(bundle `Bh`)。
    let byok = model(
        r#"{"id":"a","model":"m","provider":"anthropic",
        "provider_brand":"node-extension","abilities":{
        "mid_conversation_tool_changes":{"supported":true}}}"#,
    );
    assert!(model_mid_conversation(&byok).is_none());
}

/// 带图用户消息:pending_uploads 按消息序号排队,序列化时不出现
/// (fileId 由 dispatcher 上传后回填才入 wire)。
#[test]
fn image_messages_queue_pending_uploads_with_message_index() {
    let request = request_with(vec![
        Message::text(Role::User, "first"),
        Message::with_attachments(Role::User, "look", vec![sample_png()]),
    ]);
    assert_eq!(request.pending_uploads.len(), 1);
    assert_eq!(request.pending_uploads[0].message_index, 1);
    assert!(matches!(
        &request.pending_uploads[0].attachment,
        crate::core::message::Attachment::Inline { media_type, .. } if media_type == "image/png"
    ));
    let json = serde_json::to_value(&request).unwrap();
    let messages = json["messages"].as_array().unwrap();
    // wire 上暂无 attachments(等 fileId 回填),文本未动。
    assert!(
        !messages[1]["content"]
            .as_object()
            .unwrap()
            .contains_key("attachments")
    );
    assert_eq!(messages[1]["content"]["text"], "look");
}

/// 回放选择对齐真客户端 `rjt`(2.15.1):
/// - 唯一身份计数 ≤ 20 → 全部保留;
/// - 溢出时最老身份按批降级,batch = ceil(20/2) = 10;
/// - 同一身份(同内容)跨多条消息只计一次(`r.has(e.id)`)。
#[test]
fn replay_plan_mirrors_client_rjt() {
    // 25 张不同的图:溢出 5 → 降级 ceil(5/10)*10 = 10 张(最老的)。
    let mut messages = Vec::new();
    for i in 0..25 {
        let mut data = sample_png_data();
        data.push(i as u8);
        messages.push(Message::with_attachments(
            Role::User,
            format!("msg{i}"),
            vec![Attachment::Inline {
                media_type: "image/png".into(),
                data,
            }],
        ));
    }
    let plan = replay_plan(&messages, IMAGE_REPLAY_LIMIT);
    assert_eq!(plan.kept.len(), 15, "25 unique, drop 10 (batch)");
    assert_eq!(plan.dropped.len(), 10);
    // 最老的 10 个 (msg0..msg9) 被降级。
    for i in 0..10 {
        assert!(plan.dropped.contains(&(i, 0)), "msg{i} must degrade");
    }
    for i in 10..25 {
        assert!(plan.kept.contains(&(i, 0)), "msg{i} must stay");
    }

    // 同一张图贴 25 轮:唯一身份只有 1,全部保留(客户端按 id 去重)。
    let same: Vec<_> = std::iter::repeat_with(|| {
        Message::with_attachments(Role::User, "same", vec![sample_png()])
    })
    .take(25)
    .collect();
    let plan = replay_plan(&same, IMAGE_REPLAY_LIMIT);
    assert_eq!(plan.kept.len(), 25);
    assert!(plan.dropped.is_empty());
}

/// 回放指纹对齐 Charles 抓包(extracted_sonnet/8-req.json):server 侧
/// web_search 的回放必须渲染成真实客户端发给 upstream 的形态 —
/// assistant 消息带嵌套 `tool_calls`(type:function,arguments 为字符串),
/// tool 结果消息带 `name`/`tool_call_id`,`content` 是 `{text: 冒号 key 的
/// references JSON 字符串}`。
#[test]
fn web_search_replay_wire_matches_client_capture() {
    let arguments = "{\"queries\": [\"a b\"], \"exploratory_query\": \"a b\", \"country\": \"\"}";
    let raw_result =
        "[{\":title\":\"T\",\":url\":\"https://example.com\",\":images\":[],\":summary\":\"s\"}]";
    let mut canonical =
        crate::core::request::CanonicalRequest::new(crate::core::protocol::Protocol::Messages, "m");
    canonical.messages = vec![
        Message::text(Role::User, "search it"),
        Message {
            role: Role::Assistant,
            text: "Searching.".into(),
            thinking: None,
            tool_calls: vec![crate::core::message::ToolCall {
                id: "toolu_01F7Pi2wwJUJvE1cwRxfqWEi".into(),
                name: "web_search".into(),
                arguments: arguments.into(),
            }],
            tool_call_id: None,
            tool_name: None,
            tool_error: false,
            attachments: Vec::new(),
        },
        Message {
            role: Role::Tool,
            text: raw_result.into(),
            thinking: None,
            tool_calls: Vec::new(),
            tool_call_id: Some("toolu_01F7Pi2wwJUJvE1cwRxfqWEi".into()),
            tool_name: Some("web_search".into()),
            tool_error: false,
            attachments: Vec::new(),
        },
        Message::text(Role::User, "summarize"),
    ];
    let request = build_chat_request(
        &canonical,
        "anthropic",
        "test",
        &test_region(),
        test_abilities(),
    );
    let json = serde_json::to_value(&request).unwrap();
    let messages = json["messages"].as_array().unwrap();

    // assistant 消息:text 保留,tool_calls 嵌套 function 形态。
    let assistant = &messages[1];
    assert_eq!(assistant["role"], "assistant");
    assert_eq!(assistant["content"]["text"], "Searching.");
    let call = &assistant["tool_calls"][0];
    assert_eq!(call["type"], "function");
    assert_eq!(call["id"], "toolu_01F7Pi2wwJUJvE1cwRxfqWEi");
    assert_eq!(call["function"]["name"], "web_search");
    // arguments 必须原样透传,不得重新序列化。
    assert_eq!(call["function"]["arguments"], arguments);

    // tool 结果消息:name + tool_call_id + content.text = 冒号 JSON 原文。
    let tool = &messages[2];
    assert_eq!(tool["role"], "tool");
    assert_eq!(tool["name"], "web_search");
    assert_eq!(tool["tool_call_id"], "toolu_01F7Pi2wwJUJvE1cwRxfqWEi");
    assert_eq!(tool["content"]["text"], raw_result);
}

/// 回放限制:超过 20 张唯一图的更早附件按批降级,文本带客户端 2.15.1
/// 的回放占位句(`ijt`),不是 vision-unsupported 的 `[image omitted:...]`。
#[test]
fn older_images_over_replay_limit_get_replay_placeholder() {
    let mut messages = Vec::new();
    for i in 0..25 {
        let mut data = sample_png_data();
        data.push(i as u8);
        messages.push(Message::with_attachments(
            Role::User,
            format!("msg{i}"),
            vec![Attachment::Inline {
                media_type: "image/png".into(),
                data,
            }],
        ));
    }
    let request = request_with(messages);
    // 15 个进 pending_uploads(10 个按批降级)。
    assert_eq!(request.pending_uploads.len(), 15);
    assert_eq!(request.pending_uploads[0].message_index, 10);
    let json = serde_json::to_value(&request).unwrap();
    let wire = json["messages"].as_array().unwrap();
    let sentence = IMAGE_REPLAY_PLACEHOLDER;
    // msg0..msg9 被降级:文本 = 原文本 + 空行 + 占位句(客户端 `_6t` 拼接)。
    for (index, wire_message) in wire.iter().enumerate().take(10) {
        let text = wire_message["content"]["text"].as_str().unwrap();
        assert_eq!(text, format!("msg{index}\n\n{sentence}"), "msg{index}");
    }
    // msg10 之后文本原样。
    assert_eq!(wire[10]["content"]["text"], "msg10");
}

/// `_6t` 拼接语义:空文本 → 占位句即全部;非空 → `\n\n` 接续;无降级
/// → 原文不动。
#[test]
fn placeholder_join_matches_client() {
    let sentence = IMAGE_REPLAY_PLACEHOLDER;
    // 空文本:占位句即全部(多条占位一句一行,对应客户端 `_6t` join)。
    let mut text = String::new();
    append_placeholders(&mut text, &[sentence.to_string(), sentence.to_string()]);
    assert_eq!(text, format!("{sentence}\n{sentence}"));
    // 非空文本:`\n\n` 接续。
    let mut body = "look".to_string();
    append_placeholders(&mut body, &[sentence.to_string()]);
    assert_eq!(body, format!("look\n\n{sentence}"));
    // 无降级:原文不动。
    let mut untouched = "plain".to_string();
    append_placeholders(&mut untouched, &[]);
    assert_eq!(untouched, "plain");
}

/// 生图 markdown 剥除(2.15.1 对齐):真客户端下一轮不回放生成图工件
/// (seed codec `Eli` 的 image_generation case 只计数、不产生消息)。
/// 网关的 assistant 文本里生图以 `![generated image](...)` 存在,builder
/// 序列化 assistant 时剥掉。
#[test]
fn generated_image_markdown_is_stripped_from_replayed_assistant_text() {
    // 数据 URL 形式(stream 层下载成功):剥除,前后文本保留。
    let with_data =
        "Here is your icon:\n\n![generated image](data:image/png;base64,iVBOR)\n\nAnything else?";
    assert_eq!(
        strip_generated_image_markdown(with_data),
        "Here is your icon:\n\nAnything else?"
    );
    // 角括号 URL 形式(下载失败回退):同样剥除。
    let with_url = "\n\n![generated image](<https://cdn.example.com/a b.png>)\n\n";
    assert_eq!(strip_generated_image_markdown(with_url), "");
    // 多段生图一次剥净。
    let multiple =
        "![generated image](data:image/png;base64,A) and ![generated image](<https://x/y.png>)";
    assert_eq!(strip_generated_image_markdown(multiple), "and");
    // 普通 markdown 图片(调用方自己写的)不动。
    let ordinary = "![logo](https://example.com/logo.png) ![x](data:image/gif;base64,R0)";
    assert_eq!(strip_generated_image_markdown(ordinary), ordinary);
    // 未闭合的生图前缀:按普通文本保留(不是我们注入的形状)。
    let unbalanced = "text ![generated image](no close";
    assert_eq!(strip_generated_image_markdown(unbalanced), unbalanced);
    // wire 级回归:assistant 历史里的生图 markdown 不进上游请求,
    // user 消息里同样的文本不动(真客户端只丢 assistant 侧工件)。
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = vec![
        Message::text(Role::User, "draw an icon"),
        Message::text(
            Role::Assistant,
            "done\n\n![generated image](data:image/png;base64,iVBOR)",
        ),
        Message::text(
            Role::User,
            "optimize it ![generated image](data:image/png;base64,iVBOR)",
        ),
    ];
    let request = build_chat_request(
        &canonical,
        "openai",
        "test",
        &test_region(),
        test_abilities(),
    );
    assert_eq!(request.messages[1].content.text, "done");
    assert!(
        request.messages[2]
            .content
            .text
            .contains("![generated image](")
    );
}

/// thread_id 派生不受附件影响(附件不进 seed)——同一会话发图前后
/// thread_id 稳定,与官方客户端的 chat 生命周期一致。
#[test]
fn thread_id_ignores_attachments() {
    let plain = request_with(vec![Message::text(Role::User, "hi")]);
    let with_image = request_with(vec![Message::with_attachments(
        Role::User,
        "hi",
        vec![sample_png()],
    )]);
    assert_eq!(plain.thread_id, with_image.thread_id);
}

/// 带生图能力的模型:自动注入全部图像 remote tools(gpt_image + 其余
/// 变体,对齐真客户端生图轮;2026-12-10 抓包:模型按 prompt 自选,该轮
/// 选了 flux);不带能力的不注入,已有同名 local tool 也不注入。
/// tool_choice 不被默认注入(2026-11-25 抓包:客户端 tools 非空也不发
/// 该字段)。
#[test]
fn image_generation_remote_tool_injection_follows_model_ability() {
    let canonical = || {
        let mut c = crate::core::request::CanonicalRequest::new(
            crate::core::protocol::Protocol::ChatCompletions,
            "m",
        );
        c.messages = vec![Message::text(Role::User, "draw a cat")];
        c
    };
    let without = build_chat_request(
        &canonical(),
        "openai",
        "test",
        &test_region(),
        test_abilities(),
    );
    assert!(
        !serde_json::to_string(&without.tools)
            .unwrap()
            .contains("gpt_image"),
        "no ability → no gpt_image remote tool"
    );
    let with = build_chat_request(
        &canonical(),
        "openai",
        "test",
        &test_region(),
        image_abilities(),
    );
    assert_eq!(
        serde_json::to_value(&with.tools).unwrap(),
        serde_json::json!([
            {"type": "remote_tool", "name": "web_search"},
            {"type": "remote_tool", "name": "search_images"},
            {"type": "remote_tool", "name": "gpt_image"},
            {"type": "remote_tool", "name": "dalle"},
            {"type": "remote_tool", "name": "stable_diffusion"},
            {"type": "remote_tool", "name": "nano_banana"},
            {"type": "remote_tool", "name": "flux"},
            {"type": "remote_tool", "name": "flux-kontext"},
            {"type": "remote_tool", "name": "nano_banana_lite"}
        ])
    );
    assert_eq!(with.tool_choice, None, "no auto-injected tool_choice");

    // 客户端自己带来了同名工具 → 不重复注入;缺的 search_images 照补。
    let mut explicit = canonical();
    explicit.tools = vec![
        crate::core::tools::ToolDef::Remote {
            name: "gpt_image".into(),
        },
        crate::core::tools::ToolDef::Remote {
            name: "web_search".into(),
        },
    ];
    let request = build_chat_request(
        &explicit,
        "openai",
        "test",
        &test_region(),
        image_abilities(),
    );
    assert_eq!(
        request.tools.len(),
        3,
        "own gpt_image + own web_search + injected search_images"
    );
    assert!(
        serde_json::to_string(&request.tools)
            .unwrap()
            .matches("web_search")
            .count()
            == 1,
        "no duplicate web_search"
    );

    // 同名的 Local 工具(客户端自定义实现)同样抑制注入 —— 去重按
    // 名字,不分种类,避免上游同时看到 local 和 remote 两个同名工具。
    let mut local = canonical();
    local.tools = vec![crate::core::tools::ToolDef::Local {
        name: "gpt_image".into(),
        description: None,
        parameters: serde_json::json!({"type":"object","properties":{}}),
    }];
    let request = build_chat_request(&local, "openai", "test", &test_region(), image_abilities());
    assert_eq!(request.tools.len(), 3, "gpt_image local + 2 web remote");
    assert_eq!(
        request.tools[0]["type"], "local_tool",
        "client-owned tool wins over injection"
    );
}

/// `<user-preferences>` 块注入/替换:无调用方 system → 整块;有块 →
/// 原位替换(其余保留);无块 → 前置。
#[test]
fn user_preferences_block_injected_and_replaced() {
    // 2026-12-07 抓包对齐:四行字段(Display language/Regional format/
    // Timezone/Current Date)+ 语言指令行。Current Date 用当日日期。
    let expected = format!(
        "<user-preferences>\n  The user has the following system preferences:\n  - Display language: en-US\n  - Regional format: en-US\n  - Timezone: America/New_York\n  - Current Date: {}\n  - Respond in the language of the user's message, or in the display language when the message does not settle it. Use the regional format only to format dates, times, numbers, units, and currencies in your answers.\n</user-preferences>",
        crate::util::current_date()
    );
    // 无 system:块即全部。
    assert_eq!(
        with_user_preferences(None, "en-US", "America/New_York").as_deref(),
        Some(expected.as_str())
    );

    // 有旧块(旧格式也能被识别替换):替换,timezone 跟新配置,块前文本保留。
    let existing = "<user-preferences>\n  The user has the following system preferences:\n  - Locale: zh-CN\n  - Timezone: Asia/Shanghai\n</user-preferences>\n\n<memory_system>keep</memory_system>";
    let replaced = with_user_preferences(Some(existing), "en-US", "America/New_York").unwrap();
    assert!(replaced.starts_with("<user-preferences>"));
    assert!(replaced.contains("- Display language: en-US"));
    assert!(replaced.contains("- Regional format: en-US"));
    assert!(replaced.contains("- Timezone: America/New_York"));
    assert!(replaced.contains("- Current Date: "));
    assert!(!replaced.contains("Asia/Shanghai"));
    assert!(replaced.ends_with("<memory_system>keep</memory_system>"));

    // 无块:前置。
    let plain = with_user_preferences(Some("Be brief"), "en-US", "America/New_York").unwrap();
    assert!(plain.starts_with("<user-preferences>"));
    assert!(plain.ends_with("Be brief"));
    assert!(plain.contains("</user-preferences>\n\nBe brief"));

    // 空 system 同 None。
    assert_eq!(
        with_user_preferences(Some("  "), "en-US", "America/New_York").as_deref(),
        Some(expected.as_str())
    );

    // 块前有文本(奇偶形状/残留分隔符):前文 verbatim 保留。
    let with_prefix = "<memory>recall</memory>\n\n<user-preferences>\n  - Timezone: Asia/Shanghai\n</user-preferences>\nBe brief";
    let replaced = with_user_preferences(Some(with_prefix), "en-US", "America/New_York").unwrap();
    assert!(replaced.starts_with("<memory>recall</memory>"));
    assert!(replaced.contains("- Timezone: America/New_York"));
    assert!(replaced.ends_with("Be brief"));
}

/// apply_region 字节幂等:两次应用与一次应用逐字节一致(分隔符归一为
/// 单个空行;衰减会让线上 wire 漂移出 builder 断言的形状)。
/// with_user_preferences 是 apply_region 的全部内容,直接对它断言。
/// 注意:Current Date 行随日期轮转,跨午夜连续应用可能不同 —— 测试在
/// 同一毫秒窗口内完成,实际风险可忽略,但理论上存在。
#[test]
fn apply_region_is_byte_idempotent() {
    for system in [
        None,
        Some("Be brief"),
        Some(
            "<user-preferences>\n  The user has the following system preferences:\n  - Timezone: Asia/Shanghai\n</user-preferences>\n\nBe brief",
        ),
    ] {
        let once = with_user_preferences(system, "en-US", "America/New_York").unwrap();
        let twice = with_user_preferences(Some(&once), "en-US", "America/New_York").unwrap();
        let thrice = with_user_preferences(Some(&twice), "en-US", "America/New_York").unwrap();
        assert_eq!(once, twice, "second application must be byte-identical");
        assert_eq!(twice, thrice, "third application must be byte-identical");
    }
}

/// The call-description instruction sits after the `<user-preferences>` block,
/// so the dispatcher's region rewrite keeps it and stays byte-idempotent.
#[test]
fn apply_region_keeps_the_call_description_instruction() {
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = vec![Message::text(Role::User, "hi")];
    canonical.system = Some("Be brief".into());
    canonical.tools = vec![crate::core::tools::ToolDef::Local {
        name: "run".into(),
        description: None,
        parameters: serde_json::json!({"type": "object"}),
    }];
    let mut request = build_chat_request(
        &canonical,
        "openai",
        "test",
        &test_region(),
        test_abilities(),
    );

    apply_region(&mut request, &test_region_en());
    let once = request.additional_system_instructions.clone().unwrap();
    assert!(once.starts_with("<user-preferences>"));
    assert!(once.contains("Europe/Berlin"));
    assert!(once.ends_with(crate::raycast::wire::TOOL_CALL_DESCRIPTIONS_INSTRUCTION));

    apply_region(&mut request, &test_region_en());
    assert_eq!(
        request.additional_system_instructions.as_deref(),
        Some(once.as_str())
    );
}

/// Wire 上 additional_system_instructions 恒带 user-preferences 块
/// (真客户端恒发;缺块是指纹)。
#[test]
fn chat_request_carries_user_preferences_block() {
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = vec![Message::text(Role::User, "hi")];
    canonical.system = Some("Be brief".into());
    let request = build_chat_request(
        &canonical,
        "openai",
        "test",
        &test_region_en(),
        test_abilities(),
    );
    let additional = request.additional_system_instructions.unwrap();
    assert!(additional.contains("- Display language: en-US"));
    assert!(additional.contains("- Regional format: en-US"));
    assert!(additional.contains("- Timezone: Europe/Berlin"));
    assert!(additional.contains("- Current Date: "));
    assert!(additional.contains("Be brief"));
}

/// Web remote 工具默认注入(2026-11-25 抓包:订阅模型恒带 web_search +
/// search_images);与客户端同名工具去重;顺序在 local 工具之后。
#[test]
fn web_remote_tools_injected_by_default() {
    let mut canonical = crate::core::request::CanonicalRequest::new(
        crate::core::protocol::Protocol::ChatCompletions,
        "m",
    );
    canonical.messages = vec![Message::text(Role::User, "hi")];
    let request = build_chat_request(
        &canonical,
        "openai",
        "test",
        &test_region(),
        test_abilities(),
    );
    assert_eq!(
        serde_json::to_value(&request.tools).unwrap(),
        serde_json::json!([
            {"type": "remote_tool", "name": "web_search"},
            {"type": "remote_tool", "name": "search_images"}
        ])
    );

    // 客户端带了 web_search(任意形态) → 只补 search_images。
    canonical.tools = vec![crate::core::tools::ToolDef::Local {
        name: "web_search".into(),
        description: None,
        parameters: serde_json::json!({"type":"object","properties":{}}),
    }];
    let request = build_chat_request(
        &canonical,
        "openai",
        "test",
        &test_region(),
        test_abilities(),
    );
    // 调用方自带的 local_tool 同样带上客户端的调用描述参数(真客户端 X5i)。
    assert_eq!(
        serde_json::to_value(&request.tools).unwrap(),
        serde_json::json!([
            {"type": "local_tool", "function": {"name": "web_search", "description": serde_json::Value::Null, "parameters": {
                "type":"object",
                "properties": {crate::raycast::wire::TOOL_CALL_DESCRIPTION_ARG: {
                    "type":"string",
                    "description":"Summary of this call for the user; see <tool_call_descriptions>."}},
                "required": [crate::raycast::wire::TOOL_CALL_DESCRIPTION_ARG]
            }}},
            {"type": "remote_tool", "name": "search_images"}
        ])
    );
}

/// abilities.image_generation 的四种真实形状:裸 true / {supported:true} /
/// catalog 的 {model:"..."}(线上实测 gpt-6.2-sol)/ 显式 false。
#[test]
fn image_generation_ability_shapes() {
    let raw = |ability_json: &str| -> bool {
        let json = format!(
            r#"{{"id":"a","model":"m","provider":"openai","abilities":{{"image_generation":{ability_json}}}}}"#
        );
        let model: crate::raycast::wire::RaycastRawModel = serde_json::from_str(&json).unwrap();
        model_supports_image_generation(&model)
    };
    assert!(raw("true"));
    assert!(raw(r#"{"supported":true}"#));
    assert!(raw(r#"{"enabled":true}"#));
    // 线上 catalog 形状:对象带 model 字段,无 supported/enabled 键。
    assert!(raw(r#"{"model":"gpt-image-1-mini"}"#));
    assert!(!raw("false"));
    assert!(!raw(r#"{"supported":false}"#));
    // 能力缺失 → false。
    let model: crate::raycast::wire::RaycastRawModel =
        serde_json::from_str(r#"{"id":"a","model":"m","provider":"openai"}"#).unwrap();
    assert!(!model_supports_image_generation(&model));
}

#[test]
fn repeated_image_in_latest_turn_survives_replay_limit() {
    let messages: Vec<_> = (0..21)
        .chain([0])
        .map(|id| {
            Message::with_attachments(
                Role::User,
                "look",
                vec![Attachment::Inline {
                    media_type: "image/png".into(),
                    data: vec![id],
                }],
            )
        })
        .collect();
    let plan = replay_plan(&messages, IMAGE_REPLAY_LIMIT);
    assert!(plan.kept.contains(&(0, 0)) && plan.kept.contains(&(21, 0)));
    assert!(plan.dropped.contains(&(1, 0)));
}

/// A model that advertises mid-conversation support and nothing else.
fn test_abilities() -> crate::raycast::builder::ModelAbilities {
    crate::raycast::builder::ModelAbilities {
        mid_conversation: Some(crate::raycast::wire::RaycastMidConversation::Both),
        ..Default::default()
    }
}

/// The same model, with server-side image generation.
fn image_abilities() -> crate::raycast::builder::ModelAbilities {
    crate::raycast::builder::ModelAbilities {
        image_generation: true,
        ..test_abilities()
    }
}
