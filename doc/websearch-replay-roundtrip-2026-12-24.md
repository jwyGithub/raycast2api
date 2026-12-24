# web_search 回放对齐真实客户端(tool_completed 捕获 + 块对回环)

日期:2026-12-24
分支:dev
前置:[websearch-references-usage-pollution-2026-12-15.md](websearch-references-usage-pollution-2026-12-15.md)

## 问题

Charles 抓包(`charles/extracted_sonnet/8-req.json`)对比线上网关发出的上游请求,发现
`role:"tool"` 消息形态不一致:

真实客户端回放的搜索往返:

```json
{"role":"assistant","content":{"text":"..."},
 "tool_calls":[{"type":"function","id":"toolu_01F7...","function":{"name":"web_search",
   "arguments":"{\"queries\":[...],...}"}}]}
{"role":"tool","name":"web_search","tool_call_id":"toolu_01F7...",
 "content":{"text":"[{\":title\":\"...\",\":url\":\"...\",\":images\":[],\":summary\":\"...\"},...]"}}
```

网关此前发的是纯字符串 content.text;Claude Code 客户端回放的
`server_tool_use`/`web_search_tool_result` 块被 inbound 当 `Other` 丢弃 →
**数据丢失**:下一轮上游模型完全看不到上一轮搜索过、结果是什么。

## 根因链(逆向 backend/index.mjs)

一次服务端 web_search 在上游 SSE 里是三个帧:

1. `notification_type:"tool_calls"` — 调用 id(`toolu_...`)+ verbatim arguments 字符串;
2. `references` 帧 — `{references:[{title,url,images,summary}...]}`(渲染用,普通 key);
3. `notification_type:"tool_completed"` — `content` 字段**本身就是**冒号 key 的
   references JSON 字符串(`[{":title":...,":url":...,":images":[],":summary":...}]`)。

客户端序列化函数 `y6t`(offset 1595552):非字符串 tool 输出一律 `JSON.stringify`。
对 web_search,存的就是 tool_completed 的 content 原文,下一轮原样回放。

网关三处偏差:parser 丢 `tool_completed.content`(`notification_type` 全拦);
outbound 伪造 `srvtoolu_` id 与 `{query:""}`;inbound 把回显的块对当未知块丢弃。

## 修复

### 捕获侧(parser + stream)

- `RaycastSseData` 增加 `content: Option<String>`;parser 的 `Frame` 新增
  `web_search_call`(tool_calls 帧的调用 id + verbatim arguments)与
  `web_search_result`(tool_completed 的 content 字符串)。
- stream 层(`decode_events`)跨帧关联:`pending_web_call` 配给下一个 references
  事件;references 事件**暂扣**等它的 tool_completed 合并(`raw_result`)后再下发;
  终帧/流尾强制冲刷防丢;罕见乱序(tool_completed 先到)挂起配下一个 references。
- `CanonicalEvent::WebSearchReferences` 的 payload 从 `Vec<WebReference>` 升级为
  `WebSearch{references, call?, raw_result?}`;`CanonicalResponse.web_references`
  同步改为 `Vec<WebSearch>`。空标记语义不变(tool_calls 帧的空事件,usage 钳制依据)。

### 下发侧(Messages outbound)

- `server_tool_use` 块用**真实 id**(`toolu_...`)与解析后的真实 arguments
  (不再是 `srvtoolu_*` / `{query:""}` 伪造)。
- 块对携带回环字段:`raycast_arguments`(verbatim 参数串)、`raycast_content`
  (tool_completed 的 content 原文)。Claude Code 原样回显 assistant 块,字段随之
  返回。未知字段被剥掉的客户端走回退路径。
- Responses outbound 的 `web_search_call` item 的 action.query 也从真实 arguments
  提取首个 `queries` 条目(此前恒为空串)。

### 回放侧(Messages inbound)

- `ContentBlock` 新增 `ServerToolUse{id,name,input,raycast_arguments?}` 与
  `WebSearchToolResult{tool_use_id,content,raycast_content?}` 变体。
- `push_assistant` 顺序展开:server_tool_use → assistant `tool_calls`(优先
  raycast_arguments 原文);web_search_tool_result → 冲刷已积累的 assistant 消息,
  再推 `role:"tool"` 消息(text 优先 raycast_content 原文,否则从 location 块
  重建冒号 key JSON,key 顺序 `:title,:url,:images,:summary` 对齐上游)。
- 守卫:server_tool_use 无配对结果 → 从回放剔除该 call(免得上游看到悬空调用);
  孤儿结果(调用被剥)→ 丢弃 tool 消息。本地 tool_use 不受影响。

### 上游形态(builder)

零改动:`build_messages` 本来就渲染 assistant tool_calls(嵌套 function 形态)+
`{role:"tool",name,tool_call_id,content:{text}}`。回放链路补齐后,网关发出的
上游请求与 Charles 抓包的客户端形态一致(见
`tests/unit/raycast/builder.rs::web_search_replay_wire_matches_client_capture`)。

## 未覆盖

- Responses/ChatCompletions 客户端(codex 等):搜索结果仍以 markdown 形式随
  assistant 文本回放(数据在,形态非 colon JSON)——codex 的 `web_search_call`
  item 无结果字段可回环,协议不支持。
- 客户端剥掉未知字段时(回退路径)summary 丢失:location 块不携带(明确文档化,
  非意外行为)。

## 审查修复(双 agent 审查后追加)

correctness 审查抓到两个真 bug,均已修:

1. **merged 事件被 hold 步骤二次暂扣**:合并完的 references 事件插回 `events`
   后被暂扣逻辑再捞走,实际下发时机推迟到终帧冲刷,顺序错乱;流里第二次搜索
   会把第一次顶掉。修法:合并结果存局部 `merged`,暂扣步骤跑完后再下发。
2. **终帧冲刷跑在 held_finish 之前**:gemini 式"finish 无 usage → 迟到 usage"
   路径上,补发的 Finish 进 events 时冲刷已跑完,held 搜索永远到不了客户端。
   修法:冲刷挪到 held_finish 处理之后。

ergonomics 审查采纳项:

3. `server_tool_use.input` 回归 Anthropic 标准形态 `{"query": 首个 queries 条目}`
   ——verbatim 参数串只走非标准 `raycast_arguments` 字段,严格客户端不再看到
   Raycast 私有形态的标准字段。
4. 非 web_search 的 `server_tool_use`(真实 Anthropic 会话的 web_fetch 等)回放
   时丢弃,不再转发给上游。
5. 重建回退路径:title 缺失/为 null 时回退 url(对齐上游 references parser);
   悬空 doc 引用清理;空 arguments 串不序列化 `raycast_arguments` 字段。

拒绝项(有理由):

- `WebSearchReferences` 更名:机械性 break,收益纯美学,不做。
- tool_completed 携带工具名/id 时精确归属:抓包样本里 tool_completed 不带
  name/id,无从归属;用"流里确有 web_search 往返"的宽松守卫 + tool_failed
  清理兜底。

## 改动文件

| 文件 | 内容 |
| --- | --- |
| `src/core/event.rs` | `WebSearch` payload 结构体 |
| `src/core/response.rs` | `web_references: Vec<WebSearch>` |
| `src/raycast/wire.rs` | `RaycastSseData.content` |
| `src/raycast/parser.rs` | `Frame.web_search_call` / `web_search_result` 捕获 |
| `src/raycast/stream.rs` | 三帧关联 + 暂扣/冲刷 |
| `src/protocol/messages/outbound.rs` | 真实 id/args + 回环字段(流式与非流式) |
| `src/protocol/messages/wire.rs` | `OutputBlock` 回环字段;`ContentBlock` 新变体 |
| `src/protocol/messages/inbound.rs` | 块对回放还原 + 悬空守卫 + 重建 helper |
| `src/protocol/responses/outbound.rs` | action.query 提取 |
| `src/server/pipeline.rs` | payload 类型跟随 |

测试:`tests/messages_contract.rs`(回环/回退/守卫三组)、
`tests/unit/raycast/stream.rs`(三帧合并/无 tool_completed 冲刷)、
`tests/unit/raycast/parser.rs`(捕获)、
`tests/unit/raycast/builder.rs`(上游 wire 形态指纹)。
