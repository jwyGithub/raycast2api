# Raycast AI 后端协议(抓包实录)

> 来源:Charles 抓包 `charles/think_tools.har`(Raycast 2.1.3.0,Windows;含 think / 非 think、多轮工具调用)。
> 本文是 ④ Raycast 请求构造器 与 ⑦ Raycast 响应解析器 的**权威依据**,替换了架构文档中的所有 `【待抓包】` 占位。

---

## 1. 接口概览

| 项 | 值 |
| --- | --- |
| Method / URL | `POST https://backend.raycast.com/api/v1/ai/chat_completions` |
| 请求体 | `application/json` |
| 响应体 | **始终** `text/event-stream`(SSE)。请求体中**没有** `stream` 字段 —— Raycast 后端**永远流式**返回 |
| 鉴权 | `Authorization: Bearer rca_<token>` |

**关键结论:后端只有一种交互形态 —— SSE 流式。** 网关无论面对流式还是非流式的客户端,都对后端发起同一种流式请求;"非流式"由网关自己把流**聚合**成完整响应后一次性返回给客户端。

### 1.1 请求头

```
:method: POST
:authority: backend.raycast.com
:path: /api/v1/ai/chat_completions
content-type: application/json
accept: application/json
authorization: Bearer rca_xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx...   # Raycast 账号 token
user-agent: Raycast/2.1.3.0 (Windows-amd64 10.0.26100.0)
origin: file://
x-raycast-deviceid: <64 位十六进制 device_id>
x-raycast-timestamp: 1788423597
x-raycast-signature-v2: <HMAC-SHA256 十六进制签名>
x-raycast-experimental: autoModels
accept-encoding: gzip, deflate, br, zstd
accept-language: zh-CN,zh;q=0.9,en;q=0.8,...
```

> ⚠️ **鉴权与签名**:`Authorization` 是 Raycast 账号 token(以 `rca_` 开头)。`x-raycast-signature-v2` + `x-raycast-timestamp` + `x-raycast-deviceid` 是 Raycast 客户端对请求做的签名。网关作为中间层,需要**透传/复用**一份有效的 Raycast token(以及必要时的 deviceid/签名)。签名算法本次抓包无法反推,实现时通常做法是让用户提供自己的 Raycast token,并复用其 deviceid/签名头。

---

## 2. 请求体结构

### 2.1 顶层字段

```jsonc
{
  "system_instructions": "You are a helpful assistant...",        // 可选,基础系统提示
  "additional_system_instructions": "<memory_system>...</...>",   // 追加系统提示(记忆/扩展/技能说明)
  "locale": "zh-CN",
  "temperature": 0,
  "current_date": "2026-09-03",
  "message_id": "822b3512-9019-42b0-81d9-8f8c1098ecf4",           // UUID,本轮用户消息 id
  "thread_id": "01M1K5M5YJKDNK4609XWEBT638",                       // 会话线程 id(ULID)
  "reasoning_effort": "low",                                       // ★ 仅 think 模型出现:low|medium|high
  "messages": [ /* 见 2.2 */ ],
  "tools": [ /* 见 2.3 */ ],
  "tool_choice": "auto",
  "source": "ai_chat",                                             // ai_chat | ai_chat_title(标题生成)
  "model": "claude-haiku-4-5-20251001-reasoning",                  // 见 2.4
  "provider": "anthropic",                                         // anthropic | openai
  "buffer_id": "accc8579-ffa2-4790-bfef-8bb54f0ad922"              // UUID
}
```

### 2.2 `messages[]` —— 消息结构

**重点:`content` 永远是对象 `{"text": "..."}`,不是裸字符串。**

| 类型 | 结构 |
| --- | --- |
| 用户消息 | `{"role":"user","content":{"text":"..."}}` |
| 助手文本 | `{"role":"assistant","content":{"text":"..."}}` |
| 助手思考 | 作为**独立的一条 assistant 消息**,`content.text` 用 `<think>...</think>` 包裹整段思考内容 |
| 助手工具调用 | `{"role":"assistant","content":{"text":""},"tool_calls":[...],"extra_content":{...}}` |
| 工具结果 | `{"role":"tool","content":{"text":"..."},"name":"<工具名>","tool_call_id":"<id>"}` |

助手工具调用(OpenAI 风格,`arguments` 是 **JSON 字符串**):

```jsonc
{
  "role": "assistant",
  "content": {"text": ""},
  "tool_calls": [{
    "id": "toolu_017SbszW3dLjwMdQbqEUhbc3",
    "type": "function",
    "function": {
      "name": "ask_user_question",
      "arguments": "{\"question\":\"...\",\"options\":[\"...\"]}"   // 字符串,非对象
    }
  }],
  "extra_content": {                                    // 仅 think 模型:回传思考签名
    "anthropic": { "thought_signature": "ErQFCrIB..." }  // provider=openai 时为 { "openai": {...} }
  }
}
```

工具结果消息(`content.text` 内是工具返回的 JSON 字符串):

```jsonc
{
  "role": "tool",
  "content": {"text": "[{\"status\":\"completed\"},{\"text\":\"...\",\"type\":\"text\"}]"},
  "name": "ask_user_question",
  "tool_call_id": "toolu_017SbszW3dLjwMdQbqEUhbc3"
}
```

### 2.3 `tools[]` —— 工具定义

```jsonc
// 本地工具:带完整 JSON Schema
{"type":"local_tool","function":{"name":"...","description":"...","parameters":{ /* JSON Schema */ }}}
// 远程工具:只给名字(如 web_search / search_images)
{"type":"remote_tool","name":"web_search"}
```

### 2.4 `model` / `provider` / think 判定

| provider | model 示例 | think? |
| --- | --- | --- |
| `anthropic` | `claude-haiku-4-5-20251001-reasoning` | 是(`-reasoning` 后缀 + 有 `reasoning_effort`) |
| `openai` | `gpt-5.6-luna` | 否(无后缀、无 `reasoning_effort`) |

**think(思考)与非 think 的差异集中在两处:**
1. **请求**:think 模型名带 `-reasoning` 后缀,且携带 `reasoning_effort`(low/medium/high);非 think 两者都没有。
2. **响应**:think 会先流一段 `reasoning` 增量并回传 `thought_signature`;非 think 只流 `text`。

---

## 3. 响应结构(SSE)

`Content-Type: text/event-stream`。事件以空行分隔;正文事件带 `id: <递增序号>`,通知事件无 id。

### 3.1 事件类型一览

| data 内容 | 含义 |
| --- | --- |
| `{"notification_type":"provider_status","status":"operational","status_page_url":"...","text":""}` | 起始:后端/上游状态 |
| `{"notification_type":"ping","notification":"","text":""}` | 保活 ping(全程可能穿插多次) |
| `{"reasoning":"<增量>","text":""}` | **思考增量**(think 模型) |
| `{"reasoning":"","text":"","extra_content":{"anthropic":{"thought_signature":"..."}}}` | 思考结束,回传签名(provider=openai 时键为 `openai`) |
| `{"text":"<增量>"}` | **正文增量** |
| `{"finish_reason":"tool_calls","text":"","tool_calls":[...],"usage":{...}}` | 以**工具调用**收尾 |
| `{"text":"","finish_reason":"stop","usage":{...}}` | 以**普通文本**收尾 |
| `event: complete` + `data: {"complete":true}` | **流终止标记** |

### 3.2 普通文本流(think 模型)示例

```
id: 0
data: {"notification_type":"provider_status","notification":"","status":"operational","status_page_url":"https://status.claude.com","text":""}

data: {"notification":"","notification_type":"ping","text":""}

id: 1
data: {"reasoning":"用","text":""}
id: 2
data: {"reasoning":"户让","text":""}
...
id: 14
data: {"reasoning":"","text":"","extra_content":{"anthropic":{"thought_signature":"EuwICrIB..."}}}

id: 15
data: {"text":"# 分析：GLM 模型 API 测试脚本\n\n..."}
id: 16
data: {"text":"系列模型 API 的 Python 脚本..."}
...
id: 29
data: {"text":"","finish_reason":"stop","usage":{"input_tokens":5574,"output_tokens":891,"cached_tokens":0,"input_cost":0.006965,"output_cost":0.004455,"total_cost":0.01142}}

event: complete
data: {"complete":true}
```

### 3.3 工具调用收尾示例

工具调用**不逐字符流式**,而是在一个终结事件里整包给出(`arguments` 为 JSON 字符串):

```
id: 1
data: {"text":"我可以帮你添加 glm-5.1 模型的测试。请问..."}

id: 2
data: {"finish_reason":"tool_calls","text":"","tool_calls":[{"name":"ask_user_question","arguments":"{\"question\": \"glm-5.1 模型测试采用什么方案？\", \"options\": [\"...\"]}","id":"toolu_017SbszW3dLjwMdQbqEUhbc3"}],"usage":{"input_tokens":6453,"output_tokens":209,"cached_tokens":0,"input_cost":0.0080655,"output_cost":0.001045,"total_cost":0.0091105}}

event: complete
data: {"complete":true}
```

> 注:SSE 流里的 tool_call 结构是 `{name, arguments, id}`(扁平);而写回**请求** `messages[].tool_calls` 时是 `{id, type:"function", function:{name, arguments}}`(OpenAI 嵌套式)。网关回程需做这层结构转换。

### 3.4 `usage` 字段

```jsonc
"usage": {
  "input_tokens": 5574,
  "output_tokens": 891,
  "cached_tokens": 0,      // 命中缓存的输入 token
  "input_cost": 0.006965,  // 美元
  "output_cost": 0.004455,
  "total_cost": 0.01142
}
```

Raycast 的 `cached_tokens` 只表示缓存读取量。对于 Anthropic 上游，Messages 用解析别名后的模型目录价格和实际 `input_cost` 推算缓存写入量。以美元每百万 token 为单位，普通输入单价为 `P`，缓存读取单价为 `R`。按 [Claude 默认 5 分钟缓存](https://platform.claude.com/docs/en/build-with-claude/prompt-caching) 的写入单价 `1.25 × P` 计算，每个写入 token 比普通输入多收 `P / 4`。

```text
未命中数 = input_tokens - cached_tokens
写入数 = (input_cost × 1,000,000 - cached_tokens × R - 未命中数 × P) × 4 / P
普通输入数 = 未命中数 - 写入数
```

仅接受介于 0 和未命中数之间的整数结果。费用或所需价格缺失、上游通知模型变更、搜索用量被截断或计算结果无效时，写入数按 0 返回，未命中部分保留为普通输入。上游未报告缓存时长，其他时长或混合计价无法从总费用唯一还原。

`finish_reason` 取值:`stop`(正常结束)、`tool_calls`(需要执行工具)。

### 3.5 流内错误 payload(限额拒绝)

**注意**:上游部分错误(如账号额度耗尽)**不返回 HTTP 错误状态**,而是返回 HTTP 200 + SSE 流,错误以一个独立的 `data:` payload 出现在流内。真实抓包样本(试用账号触发 25 次/小时限额):

```jsonc
{
  "error": {
    "message": "You've reached your free trial limit of 25 AI requests per hour. Upgrade to Raycast Pro to continue, or try again in 7 minutes.",
    "type": "model_rate_limit_reached_error",
    "category": "usage_limit",
    "code": "usage_limit_reached",
    "subcode": "model_usage_limited",
    "retryable": true,
    "request_id": "334ff406-5c15-417d-8645-37660f640fc0",
    "retry_after": 447,        // 秒;窗口过后自动恢复
    "http_status": 429         // 上游"本应返回"的 HTTP 状态,仅写在流内
  }
}
```

该 payload 无 `text`/`finish_reason` 字段,若解析器只认内容字段会被静默丢弃 → 客户端收到空流 + `data:[DONE]`。网关将其解析为 `CanonicalEvent::Error`(取 `http_status`,缺省 502),非流式路径返回真实 HTTP 状态 + 上游原文,流式路径按客户端协议输出错误帧(OpenAI 系 `data:{"error":{...}}`、Anthropic `event: error`、Responses `response.failed`)。

---

## 4. 对网关(raycast2api)的映射要点

### 4.1 入站(客户端协议 → Raycast 请求)

| Canonical 字段 | → Raycast 字段 |
| --- | --- |
| system 提示(Anthropic `system` / Responses `instructions` / ChatCompletions `system` 消息) | `system_instructions`(+ 可选 `additional_system_instructions`) |
| 普通消息 role+文本 | `messages[].role` + `content:{text}`(**务必包成对象**) |
| 思考历史 | 作为独立 assistant 消息,`content.text` = `<think>...</think>` |
| 助手工具调用 | `messages[].tool_calls[]`(OpenAI 嵌套式,`arguments` 转成字符串) |
| 工具结果 | `{role:"tool", content:{text}, name, tool_call_id}` |
| tools 定义 | `tools[]`(本地 `local_tool.function` / 远程 `remote_tool.name`) |
| 模型名 | 映射到 Raycast `model` + `provider`;think 需求 → 选带 `-reasoning` 的模型并补 `reasoning_effort` |
| temperature | `temperature` |
| — | 需生成:`message_id`(UUID)、`thread_id`(ULID)、`buffer_id`(UUID)、`current_date`、`locale`、`source:"ai_chat"` |

### 4.2 出站(Raycast SSE → 客户端协议)

网关统一消费 3.1 的事件,再按来源协议序列化:

| Raycast 事件 | Anthropic (`/v1/messages`) | Responses (`/v1/responses`) | ChatCompletions (`/v1/chat/completions`) |
| --- | --- | --- | --- |
| `reasoning` 增量 | `content_block_delta`(`thinking_delta`) | `response.reasoning_summary_text.delta` | `choices[].delta.reasoning_content`(扩展) |
| `text` 增量 | `content_block_delta`(`text_delta`) | `response.output_text.delta` | `choices[].delta.content` |
| `tool_calls` 终结 | `content_block_start/delta`(`input_json_delta`) | `response.function_call_arguments.delta` | `choices[].delta.tool_calls` |
| `finish_reason:stop` + usage | `message_delta`(stop_reason+usage) → `message_stop` | `response.completed` | `choices[].finish_reason` → `data:[DONE]` |
| `event: complete` | 流关闭 | 流关闭 | 流关闭 |

- **非流式客户端**:网关消费完整条 SSE(直到 `event: complete`),把 `reasoning`/`text` 拼接、tool_calls 归并、usage 汇总,再一次性序列化返回。
- **provider 无关性**:无论 `anthropic` 还是 `openai`,Raycast 出站 SSE **格式一致**(都用 `reasoning`+`text`,签名在 `extra_content.<provider>.thought_signature`),所以出站适配器无需按 provider 分支,只按**客户端来源协议**分支。
- **usage 映射** 按 §3.4 拆分 Messages 的三项输入，`output_tokens` 原样传递。OpenAI 系保留总输入和总输出，另在输入详情中报告 `cached_tokens`。

---

## 5. 未决 / 需进一步确认

1. **签名算法** `x-raycast-signature-v2`:本次抓包无法反推。实现时预期复用用户 Raycast token 及其 deviceid;若后端校验签名与 body 绑定,需要进一步逆向。
2. **模型清单**:本包仅见 `claude-haiku-4-5-20251001-reasoning`、`gpt-5.6-luna`。完整可用模型与其 `provider`/是否支持 think,需要抓 Raycast 的模型列表接口(或 `x-raycast-experimental: autoModels` 相关接口)补全。
3. **纯非 think 模型的响应**:本包中非 think 的仅为标题生成(`ai_chat_title`)调用;正式对话里非 think 模型的 `reasoning` 是否恒为空,建议再抓一条确认。
4. **错误响应体结构**:流内错误 payload 已有真实样本(见 3.5,限额拒绝);HTTP 非 2xx 状态码下的错误体结构仍待补抓。

---

## 6. 账号域接口与常量(逆向自 backend/index.mjs,2026-10-29)

> 本节是**账号相关常量的权威表**:Rust 侧集中在 `src/config.rs`,scripts/ 下的
> JS 脚本有各自的硬编码拷贝 —— 上游变更时以本表为准同步。

### 6.1 常量

| 常量 | 值 | 说明 |
| --- | --- | --- |
| OAuth client_id | `FRsHICIAlyPB_v2m4tfVqHtVUS40Ieco_da0Y6zBwgA` | 桌面客户端公开 id,PKCE S256,scope `read write` |
| OAuth token endpoint | `https://backend.raycast.com/oauth/token` | 授权码/refresh_token 共用 |
| API base | `https://backend.raycast.com/api/v1` | 所有业务接口前缀 |

### 6.2 token 刷新(rotation!)

```
POST /oauth/token
Content-Type: application/json   (form-urlencoded 亦被接受)
{"grant_type":"refresh_token","refresh_token":"<旧>","client_id":"<client_id>"}
```

- **refresh_token 一次一换**:响应携带新 refresh_token,旧的立即作废;刷新同时作废旧
  access_token。调用方**必须原子落盘新 token 对**,否则账号即死。
- 400 + `{"error":"invalid_grant"}` = refresh_token 已作废(被重新授权过/太久没用),
  账号只能重新走注册授权,不可自动恢复。
- 客户端有 15 分钟刷新去抖;新 token 需再调 `GET /me` 验证。

### 6.3 账号信息接口(均只需 `Authorization: Bearer <access_token>`)

| 接口 | 说明 | 响应关键字段 |
| --- | --- | --- |
| `GET /me` | 账号 + 订阅 | `email`、`has_pro_features`、`subscription{tier,status,trial_days_left,current_period_end,…}`;status ∈ `trialing\|active\|canceled`,tier ∈ `pro\|pro_plus\|max` |
| `GET /ai/credits` | 额度余额 | `remaining_balance_credits`、`total_balance_credits`、`remaining_balance_usd`(数字或字符串)、`next_credits_at` |
| `GET /ai/credits/details?range=today\|7d\|30d&tz=<IANA 时区>` | 用量明细 | `total_credits`、`buckets[]{amount_credits,starts_at,ends_at}`、`grants[]{kind(allowance\|top_up\|promo\|adjustment),amount_credits,remaining_credits,created_at,expires_at}` |
| `GET /me/trial_status` | 试用限额 | `trial_limits{ai_requests_per_hour,…}`、`organizations[]`;仅试用号有意义,Pro 号 404 属正常 |
| `GET /pricing` | 模型定价表 | 未接入,待成本核算需求 |
| `POST /oauth/revoke` | 吊销 token | body `{token,client_id}`;未接入 |
| `POST /ai/credits/top_up` | 充值(花钱,勿自动调用) | body `{package_id,idempotency_key}`,响应同 /ai/credits |

---

## 7. 请求体对齐补充(2026-12-24:抓包 + 客户端 bundle 逆向)

来源:Charles 抓包 `charles/extracted_sonnet`、`charles/extracted`、`charles/识图+生图-extracted`(client 2.18.1)与
`charles/raycast-backend-index.mjs`(client 2.15.1)对照线上网关出站请求体得出,四处差异均已修复;第五处(工具调用描述的回放)尚未实现,见 7.3。
下文的函数名(`p6r` / `JAt` / `X5i` / `TOt` / `vta` / `g6t`)均为 bundle 内的混淆名。

### 7.1 `mid_conversation` 按模型能力发送

客户端从 `GET /ai/models` 的 `abilities` 推导,而非固定发送:

| `abilities` | wire 上的值 |
| --- | --- |
| `mid_conversation_tool_changes.supported: true`(蕴含 system messages) | `{"system_messages":true,"tool_changes":true}` |
| 仅 `mid_conversation_system_messages.supported: true` | `{"system_messages":true}`(**没有** `tool_changes` 键) |
| 两者都没有 | **整个字段省略** |
| `provider_brand: "node-extension"`(BYOK) | **整个字段省略**,无论 abilities 如何 |

只认 `{supported: true}` 这一种形态。2026-12-24 的线上目录里 70 个模型只有 22 个带该键
(claude-sonnet-5-5/5-6、gpt-6.2-astra/sol 等);Gemini 全系与旧 Claude 模型都不发这个字段
(抓包 gemini-4-neon 可证)。对应代码:`raycast::builder::ModelAbilities::from_model`。

### 7.2 `tool_choice` 没有 `auto`

客户端只在显式配置了非默认策略时才发该字段;`auto` 在 wire 上就是**字段缺省**。
唯一 remote tool 可用时客户端会发 `"required"` 并附一条专用 system 指令,网关未模拟。
三种入站协议的 `auto`(Anthropic `{type:"auto"}`、Responses / Chat Completions `"auto"`)
在 canonical 层映射为"未设置",不再透传。对应类型:`core::tools::ToolChoice`(已无 `Auto` 变体)。 **对 lib 使用方是破坏性变更**:`core::tools::ToolChoice` 删除了公开的 `Auto` 变体,匹配该枚举或依赖其序列化输出的代码需要同步修改。同一批改动还包含另外两处:`raycast::builder::build_chat_request` 的最后一个参数由 `bool` 改为 `ModelAbilities`;`raycast::wire::RaycastMidConversation` 由带公开 `bool` 字段的结构体改为只有 `SystemMessages` 与 `Both` 两个取值的枚举。

### 7.3 host 工具的 `__raycast_tool_call_description`

客户端注册每个 host 执行的工具时都会改写其参数 schema(`X5i`):

- 剥掉顶层 `$schema`;
- 钉成 `type: "object"`;
- `properties` 加入 `"__raycast_tool_call_description": {"type":"string","description":"Summary of this call for the user; see <tool_call_descriptions>."}`;
- `required` 追加该参数名(去重)。

抓包里 70 个 local_tool 全部带该参数、全部没有 `$schema`;服务端执行的 remote_tool(如 `web_search`)
不经过这一步。参数 `type` 不是 `object` 的工具也不被改写(`X5i` 原样返回),因此不带该参数。只要 wire 上存在 host 工具,客户端就把 `<tool_call_descriptions>` 指令块追加到
`additional_system_instructions` 末尾(`vta` / `g6t`);指令全文见 `raycast::wire::TOOL_CALL_DESCRIPTIONS_INSTRUCTION`。
**成本**(粗略估计,未实测):带工具的请求因此多出指令块(约 140 token)和每个工具 schema 约 25 token 的输入;模型每次调用 host 工具
要多写约 50–100 个输出 token 的描述,这部分计费照常计入用量。该行为无条件生效,没有开关。
`__raycast_tool_call_summary` 与 `<tool_call_summaries>` 由另一个默认关闭的选项控制,抓包中未出现,网关未实现。

模型在调用参数里回填的该字段属于 Raycast 界面用摘要,客户端协议没有对应位置:上游解析器
(`raycast::parser::without_call_description`)在调用离开网关前把它剥掉,与客户端执行工具前的做法
(`TOt`)一致;其余调用的 `arguments` 保持逐字节原样。

**与真客户端的一处已知差异**:真客户端会在下一轮回放工具调用时把摘要原样写回 `arguments`,
且与上游帧里的字符串逐字节一致;网关无状态,剥掉的摘要经客户端回传时已不存在,因此回放的调用
不带该参数。可行的补齐方案、真实客户端的完整链路与分步实现指引见
[tool-call-description-replay-2026-12-24.md](tool-call-description-replay-2026-12-24.md),目前未实现。

### 7.4 核对通过的项(未改动)

顶层字段集合与形态、`messages` 各角色的结构、`extra_content.thought_signature` 的位置、
title 请求、remote_tool 的注入、`temperature` 仅在显式设置时发送,以及 system 提示并入
`additional_system_instructions`,均与抓包一致。

### 7.5 尚未对齐的项

- **内置 local tools**:真客户端总是携带 `elicitation` / `search_tools` / `load_skills`,网关只注入 remote_tool。按决定暂不实现。
- **生图场景的 tools 顺序**:真客户端顺序为 `dalle, gpt_image, nano_banana, nano_banana_lite, web_search, search_images, flux, flux-kontext, stable_diffusion`,与网关的注入顺序不同,仅顺序差异。
- **JSON 键顺序**:网关经 `json!` 构造的对象按键名排序输出(未启用 serde_json 的 `preserve_order`),与客户端的书写顺序不同;解析后的语义相同。
- **识图请求的 `content.attachments`**:抓包中没有对应样本,现有实现依据 bundle 内的 zod schema,未经实拍验证。
