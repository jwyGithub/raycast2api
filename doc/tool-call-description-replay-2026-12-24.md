# host 工具调用描述的回放缺口(2026-12-24)

> 状态:**已知差异,未实现**。本文记录完整细节,供日后实现时直接参照。
> 相关实现与抓包依据见 [raycast-backend-protocol.md](raycast-backend-protocol.md) 第 7.3 节。
> 同类问题的已落地先例:web_search 的回放闭环([websearch-replay-roundtrip-2026-12-24.md](websearch-replay-roundtrip-2026-12-24.md))。

---

## 1. 一句话结论

网关已经让模型在每个 host 工具调用里填写 `__raycast_tool_call_description`,并在调用离开网关前把它剥掉;
但**下一轮回放这个工具调用时,没有办法把它写回 `arguments`**。真实客户端会写回。
因此从第二轮起,请求体里每个历史 host 工具调用的 `arguments` 都与真实客户端不同。

这只影响请求体形态。上游后端不校验回放调用的参数是否符合 schema,不影响功能。

## 2. 背景:真实客户端的完整链路

函数名为 `charles/raycast-backend-index.mjs`(client 2.15.1)中的混淆名。

### 2.1 请求侧:每个 host 工具的 schema 都被改写(`X5i`)

对每个 host 执行的工具(线上是 `local_tool`),客户端改写其参数 schema:

```js
let {$schema: i, ...a} = e;            // 剥掉顶层 $schema
c = {
  ...a,
  type: 'object',
  properties: {
    ...o,                              // 原有 properties
    [Gg]: {type: 'string', description: 'Summary of this call for the user; see <tool_call_descriptions>.'}
  },
  required: [...new Set([...s, Gg])]   // 追加到 required
}
// Gg = '__raycast_tool_call_description'
```

网关已实现,见 `src/raycast/builder/tools.rs` 的 `with_call_description`。

### 2.2 上游响应:模型在调用参数里回填该字段

抓包 `charles/extracted_sonnet/16-res.dat` 中,上游的 `tool_calls` 帧:

```json
{"tool_calls":[{"name":"bash","arguments":"{\"command\": \"$p = Get-ItemProperty 'HKLM:\\\\SOFTWARE\\\\Microsoft\\\\Windows NT\\\\CurrentVersion'; ...\",\"__raycast_tool_call_description\": \"读取注册表中的 Windows 产品名、版本、内部版本号和系统架构（只读）。\"}","id":"toolu_01LU8gYt8Dy85iaMMY2TY6AS"}]}
```

### 2.3 响应侧:客户端执行工具前先剥掉(`TOt`)

```js
function TOt(e) {
  let t = e[Gg], n = e[Kg];            // Kg = '__raycast_tool_call_summary'
  if (t === void 0 && n === void 0) return {input: e};
  let r = {...e};
  delete r[Gg]; delete r[Kg];          // 工具实际收到的 input 不含该字段
  ...
  if (typeof t != 'string' || t.trim().length === 0) return a;
  // 保存在调用记录上,供界面显示与下一轮回放
}
```

网关已实现等价逻辑,见 `src/raycast/parser.rs` 的 `without_call_description`。

### 2.4 下一轮请求:回放时写回

```js
tool_calls: l.toolCalls.map(e => ({
  type: 'function',
  id: e.callId,
  function: {
    name: e.toolName,
    arguments: JSON.stringify(
      isObject(e.input)
        ? {...e.input, ...(e.summary === void 0 ? {} : {[Kg]: e.summary}), ...(e.description === void 0 ? {} : {[Gg]: e.description})}
        : e.input
    )
  }
}))
```

抓包 `charles/extracted_sonnet/18-req.json` 第 8 条消息:

```json
{
  "role": "assistant",
  "content": {"text": ""},
  "tool_calls": [{
    "type": "function",
    "id": "toolu_01LU8gYt8Dy85iaMMY2TY6AS",
    "function": {
      "name": "bash",
      "arguments": "{\"command\":\"$p = Get-ItemProperty ...\",\"__raycast_tool_call_description\":\"读取注册表中的 Windows 产品名、版本、内部版本号和系统架构（只读）。\"}"
    }
  }]
}
```

**关键事实**:这段 `arguments` 与 2.2 中上游帧里的 `arguments` 字符串**逐字节相同**。

需要注意客户端为什么会得到相同的结果:它并不是保存并回放上游的原始字符串,而是重新序列化。
执行工具时,它把上游的 `arguments` 解析成对象并删掉描述字段(2.3);回放时再把这个字段追加回去,
然后 `JSON.stringify`(2.4)。JavaScript 对象保留键的插入顺序,所以其余参数的顺序与上游一致;
描述字段被追加在最后,而上游输出的字符串里它也恰好在最后,于是两者相同。

**样本数量为 1**(调用 `toolu_01LU8gYt8Dy85iaMMY2TY6AS`)。如果上游把描述字段放在其他位置,
客户端的回放结果就会与上游帧不同。这一点没有更多的抓包可以验证。

**对网关实现的含义**:网关不能靠"解析参数、再合并描述字段"来达到逐字节一致。
本仓库的 `serde_json` 没有启用 `preserve_order`,重新序列化会把键按名称排序,
只要调用有两个以上的参数,结果就与上游帧不同。所以实现时应当保存上游帧里的原始字符串并原样回放,
而不是在回放时重新拼装。

### 2.5 不受影响的调用

服务端执行的 remote tool(`web_search`、`search_images`)的 schema 不经过 `X5i`,调用参数里没有该字段。
抓包中的 `web_search` 调用可证。

## 3. 网关现状与缺口成因

当前数据流(三条入站协议共用):

| 步骤 | 位置 | 现状 |
| --- | --- | --- |
| 上游 `tool_calls` 帧 | `src/raycast/parser.rs` 的 `events_from_data` | 经 `without_call_description` 剥掉该字段后产出 `CanonicalEvent::ToolCall` |
| 发给客户端 | 三条协议各自的 `outbound.rs` | 参数里不含该字段 |
| 客户端下一轮回传 | 三条协议各自的 `inbound.rs` | 回传的参数里自然也没有该字段 |
| 回放给上游 | `src/raycast/builder/messages.rs` 的 `build_messages` | 原样使用 `call.arguments`,所以不带该字段 |

**成因**:网关是无状态的。被剥掉的字段值要能回来,必须经过客户端的回传;
而客户端协议里没有它的位置,所以没有任何一处把它保存下来。

**为什么必须剥掉**:不剥的话它会作为未知参数进入客户端工具。MCP 工具通常把参数原样转给服务端,
校验严格的服务端会直接拒绝,工具调用失败。

## 4. 方案对比

| 方案 | 改动范围 | 覆盖 | 对下游工具的影响 | 评价 |
| --- | --- | --- | --- | --- |
| A. 不剥离 | 1 个函数 | 全部协议 | **有**:所有工具多收一个未知参数,严格的 MCP 服务端会报错 | 不建议 |
| B. 块级回传字段(推荐) | 约 6 个文件 | messages 协议 | 无 | 与 web_search 回放同一机制 |
| C. 网关侧按 `tool_call_id` 暂存 | 新增存储 | 全部协议 | 无 | 需要过期、多实例共享,且 `build_chat_request` 要改为有状态 |

线上流量参考(2026-12-24 的 `request_logs`):`/v1/messages` 1082 条,`/v1/responses` 79 条,没有 chat_completions 入站。
方案 B 覆盖主要流量。

### 方案 C 的额外代价

- 请求构造函数 `build_chat_request` 目前是纯函数,改造后要先读存储。
- 需要决定存储位置(内存或 Redis)、过期时间、多实例部署下的共享。
- tool_call_id 在不同会话间理论上可能重复,需要按会话或请求隔离。

## 5. 推荐方案 B 的实现指引

思路与 web_search 的 `raycast_arguments` 完全相同:
**在上游帧里保存原始字符串,通过块上的非标准字段交给客户端;客户端回传时读回,回放时优先使用。**

### 5.0 先验证一个前提

web_search 的回放依赖一个前提:客户端会把块上未知字段原样回传。对 `server_tool_use` 块,
流式路径把字段放在 `content_block_start` 的 `content_block` 上,该前提已被接受。

对普通 `tool_use` 块,这一点**尚未验证**。客户端 SDK 的流式累加器通常只从
`content_block_start` 和 `input_json_delta` 中取已知字段来重建块,未知字段可能被丢弃。

实现前先做这一步:用 Claude Code 连续发起两轮带工具调用的对话,查看第二轮融资请求的
`request_logs.inbound_json`,确认回传的 `tool_use` 块上是否保留了额外的字段。
- 保留了:按下面的步骤实现。
- 被丢弃:方案 B 对流式请求无效,只能退回方案 C,或接受现状。

### 5.1 保存原始字符串

`src/core/message.rs` 的 `ToolCall` 增加一个不参与序列化的字段:

```rust
#[serde(skip)]
pub raycast_arguments: Option<String>,   // 上游帧里的原始 arguments,含调用描述
```

`src/raycast/parser.rs` 的 `events_from_data` 在剥离之前保存:

```rust
let verbatim = call.arguments.clone();
events.push(CanonicalEvent::ToolCall(ToolCall {
    id: call.id,
    name: call.name,
    arguments: without_call_description(call.arguments),
    raycast_arguments: Some(verbatim),
}));
```

`ToolCall` 是用结构体字面量构造的,增加字段后这些位置都要补上:

- `src/` 中:`src/protocol/chat_completions/inbound.rs`、`src/protocol/messages/inbound.rs`(两处)、
  `src/protocol/responses/inbound.rs`(两处)、`src/raycast/parser.rs` 的 `web_search_metadata`,其余填 `None`;
  只有 `events_from_data` 填原始字符串。
- `tests/` 中另有约 20 处:`tests/chat_completions_contract.rs`、`tests/messages_contract.rs`、
  `tests/request_building.rs`、`tests/responses_contract.rs`、`tests/unit/raycast/builder.rs`、
  `tests/unit/raycast/stream.rs`、`tests/unit/server/compact/mod.rs`、
  `tests/unit/server/handlers/inference/responses.rs`,一律填 `None`。

更好的做法是同时增加一个构造函数 `ToolCall::new(id, name, arguments)`,并让上面这些位置改用它,
这样以后再给 `ToolCall` 增加字段时就不需要逐处修改。

### 5.2 发给客户端(messages 协议)

字段名沿用 `raycast_arguments`,与 `server_tool_use` 块保持一致。放在 `input` 之外,不会进入工具参数。

**非流式**:`src/protocol/messages/wire.rs` 的 `OutputBlock::ToolUse` 增加字段
(带 `#[serde(skip_serializing_if = "Option::is_none")]`),
`src/protocol/messages/outbound.rs` 的 `message_response` 填入。

**流式**:`src/protocol/messages/outbound.rs` 中处理 `CanonicalEvent::ToolCall` 的分支,
在 `content_block_start` 的 `content_block` 对象上加入该字段,
写法参照同文件中 `server_tool_use` 的处理。

### 5.3 读回客户端回传

`src/protocol/messages/wire.rs` 的 `ContentBlock::ToolUse` 增加
`#[serde(default)] raycast_arguments: Option<String>`;
`src/protocol/messages/inbound.rs` 在构造 `ToolCall` 时带入。

### 5.4 回放时优先使用

`src/raycast/builder/messages.rs` 的 `build_messages`:

```rust
RaycastRequestToolCall::function(
    call.id.clone(),
    call.name.clone(),
    call.raycast_arguments.clone().unwrap_or_else(|| call.arguments.clone()),
)
```

客户端丢弃了该字段时 `raycast_arguments` 为 `None`,自动退回现状,不需要额外分支。

### 5.5 responses 与 chat_completions 协议

这两个协议没有可靠的回传位置。codex 很可能在重新序列化时丢掉未知字段,这一点没有验证。
建议先只做 messages 协议,这两个协议保持现状。

### 5.6 需要补的测试

参照 `tests/unit/raycast/builder.rs` 的 `web_search_replay_wire_matches_client_capture`
和 `tests/messages_contract.rs` 的 `echoed_web_search_blocks_replay_as_tool_round_trip`:

1. 解析:上游帧带该字段时,`arguments` 不含该字段,`raycast_arguments` 是原始字符串。
2. 出站(非流式与流式):`tool_use` 块上带有 `raycast_arguments`。
3. 入站:回传的块带有该字段时,canonical 的 `raycast_arguments` 被填入。
4. 回放:wire 上的 `arguments` 与上游帧逐字节一致。
5. 回退:回传的块不带该字段时,回放结果与现在相同。
6. 现有的 `client_call_description_argument_never_leaves_the_gateway`
   (`tests/unit/raycast/parser.rs`)需要同步更新。

### 5.7 验收标准

用 Claude Code 连续进行两轮带工具调用的对话,检查第二轮请求的 `request_logs.upstream_json`:
每个历史 host 工具调用的 `arguments` 应包含 `__raycast_tool_call_description`,
且与上一轮上游帧里的字符串逐字节一致。

## 6. 未实现的相邻项

- **`__raycast_tool_call_summary`**:真实客户端在开启 `includeToolCallSummaries` 时还会注入并回放这个字段。
  该选项默认关闭,所有抓包中都没有出现,网关未实现。
- **`omitsCallDescription`**:真实客户端允许个别工具声明不注入调用描述。网关没有对应机制,
  所有 host 工具都会被注入。

## 7. 抓包与代码索引

| 内容 | 位置 |
| --- | --- |
| 上游 `tool_calls` 帧(含调用描述) | `charles/extracted_sonnet/16-res.dat` |
| 下一轮回放(逐字节一致) | `charles/extracted_sonnet/18-req.json` 第 8 条消息 |
| schema 注入与回传剥离 | `charles/raycast-backend-index.mjs` 中的 `X5i`、`TOt` |
| 网关剥离 | `src/raycast/parser.rs` 的 `without_call_description` |
| 网关回放 | `src/raycast/builder/messages.rs` 的 `build_messages` |
| 同类先例 | `src/protocol/messages/wire.rs`、`outbound.rs`、`inbound.rs` 中的 `raycast_arguments` |
