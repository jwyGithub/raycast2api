# 服务端 web_search:references 丢失与 usage 污染引发的压缩死循环

> 记录 raycast2api 网关 2026-12-15 排查的两个问题:gpt-6.2-sol 会话中上游**服务端 web_search** 的引用数据(`references`)被丢弃导致客户端看不到来源;以及上游把搜索内部 token 折进最终 usage,触发 **codex 客户端每轮重新压缩**的死循环。
> 关联提交:`33b4cde feat(stream): forward web-search references and clamp polluted usage`(dev)。
> 取证范围:client `01a278b8-21e2-7d11-8152-56da8d4ce297`,2026-12-15 16:01:19 起的日志;线上 D70 `raycast2api`(镜像 0.0.17-beta)。

---

## 1. 结论速览

- **问题 1(references 丢失)**:上游的 `web_search` 是**服务端远程执行**的工具(Raycast 后端自己跑搜索)。每次搜索完成后,SSE 流里跟一个**独立 payload**:`{"references":[{title,url,images,summary},...],"text":""}`(实测每次 15 条)。网关 `RaycastSseData` 没有该字段,serde 直接吞掉——客户端永远拿不到引用列表。
- **问题 2(compact 死循环)**:上游把 web_search **内部多轮搜索抓取的网页 token 全部折进那次 completion 的最终 usage**。实测:~20K token 的请求报 45~80 万 `input_tokens`(虚高 20~40 倍)。codex 客户端拿到虚高 usage,误判上下文爆窗,按 `responses_compaction_v2` 协议每轮发 `compaction_trigger` → 网关 summarize 一轮(~1.5K output tokens + ~3 万 credits)→ 下一轮 web_search 再次污染 → **每 2 分钟无限循环**。网关自己的 auto-compact(`estimated_tokens=383579 > threshold=172000`)也被同一污染源误触发。
- **修复**:
  1. parser 把 `references` 提升为一等事件 `CanonicalEvent::WebSearchReferences`;三协议 outbound 各自映射(Anthropic → `server_tool_use` + `web_search_tool_result` 块对;Responses → `web_search_call` item + markdown 来源;Chat Completions → markdown 来源)。
  2. `track_usage` 仅当本流**确实出现过 web_search payload** 时,把 Finish 事件的 `usage.input_tokens` 钳到请求的 wire 上限(bytes/2 × 4)内,同时钳 `cached_tokens`。干净流 usage 原样透传,继续承担 usage cache 的校准职责。
- **三方逆向支撑**:Raycast 客户端(`backend/index.mjs`)、codex.exe(`0.169.0-alpha.11.1`)、Claude Code webview bundle 各自的 web_search/compaction 协议形状均已确认,修复的渲染形状与三端原生协议对齐。

---

## 2. 现象

### 2.1 references 丢失

用户报告:上游返回的 `Searching web` 类型 references 数据没有处理,客户端未显示正确信息。日志中只有两条相关痕迹:

```
[parser]  remote tool executed server-side: web_search (call_fe4cb475...)
[stream]  upstream notification: Searching web
```

每轮搜索(间隔 3~5 秒)重复一次,后续没有任何引用相关的输出。

### 2.2 compact 死循环

16:15:07 ~ 16:22:47 的请求日志呈现规律交替(**web_search 大响应 → summary 小响应**):

| 时间 | request_id | input items | 上游报 usage | 性质 |
|---|---|---|---|---|
| 16:15:15 | 01M9WCA8KDX | 64 items / 478K 字符 | input=947,501 | web_search 轮 |
| 16:15:45 | 01M9WCB6EA7 | 67 items,**compaction_trigger** | input=109,929 | codex 压缩(summarize) |
| 16:16:12 | 01M9WCC08WXJ | 11 items / 81K 字符 | input=585,105 | web_search 轮 |
| 16:17:07 | 01M9WCDP432 | 14 items,**compaction_trigger** | input=6,067 | codex 压缩 |
| 16:17:27 | 01M9WCE9NHH | 11 items / 80K 字符 | input=73,510 | web_search 轮 |
| 16:17:38 | 01M9WCEMMGA8 | 13 items / 98K 字符 | input=649,646 | web_search 轮 |
| 16:18:13 | 01M9WCFPHP6 | 16 items,**compaction_trigger** | input=11,026 | codex 压缩 |
| … | … | 每 ~2 分钟一轮 | … | 循环 10+ 次 |

辅助症状:

- 网关自己的 auto-compact 一次命中:`[compact] threshold reached ... estimated_tokens=383579 token_source=usage+estimate threshold=172000 window=200000`(16:23:44)——注意 8 条消息的请求,usage 却报 398,690。
- 每轮 summarize 消耗 ~1,500 output tokens(成本可见:`total_credits≈30,000/轮`)。
- 16:16:11、16:17:25 等时间点的流式输出就是 summarize 产物(固定模板的任务交接总结)。

---

## 3. 数据结构取证(线上 DB 原始 payload)

网关把每个请求的 inbound/upstream/响应流全文落进 `request_log_bodies`(SQLite)。从容器拷出 `store.db`(1.6 GB)直接查询:

### 3.1 references 的原始形状(`01M9WCA8KDX` 响应流,26 个 payload)

```
[0]  {notification_type:"tool_calls", tool_calls:[{name:"web_search", ...}]}   ← 服务端要跑搜索
[1]  {notification_type:"tool_used"}
[2]  {references:[15 entries], text:""}                                        ← 引用列表(独立 payload!)
[3]  {notification_type:"tool_completed", ...}
[4]  ping
[5-8]  第二轮搜索(同构)
...
[25] {finish_reason:"tool_calls", tool_calls:[...], usage:{input_tokens:947501, ...}}
```

单条 reference 结构:

```json
{
  "title": "Best Open Source LLM Gateways Compared (Self-Hosted) - Langfuse",
  "url": "https://langfuse.com/resources/engineering/open-source-llm-gateways",
  "images": [],
  "summary": "## Comparison\n|Gateway|License|..."   // 页面内容摘录,可为空串
}
```

要点:**每次搜索一个独立 payload、携带完整列表(15 条)**;`text` 为空;不出现在 finish 帧里;`images` 字段网关不需要。

### 3.2 codex 压缩协议的原始形状(`01M9WCDP432` inbound)

Responses `input[]` 里出现 codex 专有 item 类型:

```json
{"type":"compaction", "encrypted_content":"Another language model started to solve this problem ..."}
{"type":"compaction_trigger"}
```

- `compaction` 的 `encrypted_content` 是网关此前 summarize 的产物(`SUMMARY_PREFIX` 开头的明文交接总结,非真加密)。
- 交替模式证明:**codex 收到虚高 usage → 发 trigger → 网关返回压缩 item → codex 用压缩历史继续 → web_search 再次污染 → 再 trigger**。

### 3.3 usage 污染的量化证据

| 请求 | input 字符数 | 真实 token 量级(≈bytes/4) | 上游报的 input_tokens | 倍数 |
|---|---|---|---|---|
| 01M9WCC08 | 80,743 | ~20K | 585,105 | ~29× |
| 01M9WCEMMGA8 | 97,624 | ~24K | 649,646 | ~27× |
| 01M9WCGD5PH2 | 81,278 | ~20K | 806,680 | ~40× |
| 01M9WCA8KDX | 477,789 | ~120K | 947,501 | ~8× |

非 web_search 的干净流(如压缩请求 01M9WCDP432:8.7K 字符 → 6,067 tokens)完全正常——污染只发生在走过服务端 web_search 的流上。

---

## 4. 三方客户端逆向(渲染协议对齐)

### 4.1 Raycast 官方客户端(Windows 2.16.2,`backend/index.mjs`,9.7 MB bundle)

SSE → 事件流(找到 `X6t` 生成器函数):

```js
t.text && (yield {type:`text-delta`, delta:t.text, ...}),
t.references?.length && (yield {type:`notification`, kind:`references`, references:t.references}),
```

转发层(`case 'notification'`):

```js
i.kind === `references` && (yield {type:`content`, payload:{type:`references`, references:i.references}})
```

UI reducer(main-window bundle):

```js
case `references`: <push> {kind:`references`, references:t.references}   // 独立聊天卡片
```

另有一条 Claude 协议路径:`web_search_tool_result` content 里的 url/title 会被 `F$r` 递归抓取(深度 ≤4、最多 20 条)转成 references——**证明 references 是 Raycast 全客户端通用的展示单元**。

### 4.2 codex.exe(strings 提取,0.169.0-alpha.11.1)

- `ResponseItem` 枚举(internally-tagged by `type`)原生含:`web_search_call`、`compaction`、`compaction_trigger`、`context_compaction`、`image_generation_call` 等;
- `WebSearchAction`:internally-tagged,variants `search{query, queries}` / `open_page{url}` / `find_in_page{pattern}`(Search 有 2 个字段);
- 特性开关:`responses_compaction_v2`、`remote_compaction_v2`、`async_compaction`、`standalone_web_search`;
- UI 字符串:`Searching the web` / `Searched the web for '{query}'`——**空 query 会退化成 "Searching the web" 展示**,因此网关发 `"action":{"type":"search","query":""}` 是安全形状。

### 4.3 Claude Code(webview bundle,2.1.346)

- `web_search_tool_result` 出现在"无需折叠"集合里(原生渲染,不当文本处理);
- `server_tool_use`(非 advisor)走工具调用渲染管线;
- 两者即 Anthropic hosted web search 的块对协议,`web_search_tool_result.tool_use_id` 必须回答对应 `server_tool_use.id`。

---

## 5. 根因

### 5.1 references 丢失

`src/raycast/wire.rs` 的 `RaycastSseData` 是 parser 的唯一解码面,没有 `references` 字段;`events_from_data` 只处理 `reasoning/text/tool_calls/image/error/usage`。serde 对未知字段默认忽略——引用数据在**解码层**就被静默吞掉,连日志都没有(比丢弃更糟的是无痕丢弃)。

### 5.2 usage 污染 → 压缩死循环

因果链:

```
上游服务端 web_search(内部 N 轮搜索 + 抓页)
  └─ 上游把搜索内部 token 折进最终 usage
       └─ codex 拿到 input_tokens=585K(真实 ~20K)
            └─ codex 判定上下文爆窗 → 发 compaction_trigger
                 └─ 网关 summarize(正确执行,历史确实变小)
                      └─ 下一轮 web_search 再次污染 usage
                           └─ codex 再 trigger → 死循环(每轮 ~3 万 credits)
```

两个叠加因素:

1. **上游计费口径**:usage 反映的是"这次 completion 生命周期内的全部上游工作量",不是"这次请求的输入 token"。对普通工具调用(server-side exec 等)这个口径没暴露问题,因为搜索抓页的 token 量级远大于普通工具结果。
2. **网关 usage 链路无校验**:`track_usage` 把 Finish 的 usage 原样喂给 compact cache(触发网关自己的 auto-compact)并透传给客户端(触发 codex 的 auto-compact)。没有任何一层对 usage 做可信度检查。

**为什么不能全局钳**:中文/CJK 密集文本的真实 token 密度可到 ~1.5 bytes/token,而 bytes/4 估算会低估 6 倍——全局钳会把合法大请求的 usage 也砍掉,破坏 usage cache 的校准语义与统计。因此钳制必须**以污染向量为门控**(本流出现过 web_search payload 才钳),且阈值取宽松上限(bytes/2 × 4)只拦数量级虚高。

---

## 6. 修复实现

### 6.1 references 透传(canonical 层新增事件)

| 文件 | 改动 |
|---|---|
| `src/core/event.rs` | `WebReference {title, url, summary?}` + `CanonicalEvent::WebSearchReferences(Vec<WebReference>)` |
| `src/raycast/wire.rs` | `RaycastReference` + `RaycastSseData.references`(serde default) |
| `src/raycast/parser.rs` | 提取:空 URL 条目丢弃;空 title 回退为 URL;空 summary 转 None;空列表不产事件 |
| `src/raycast/stream.rs` | `web_search references: N items` 日志 |
| `src/server/pipeline.rs` | `aggregate()` 收进 `CanonicalResponse.web_references: Vec<Vec<WebReference>>`(保序,一次搜索一个内层 Vec) |

三协议 outbound 映射:

| 协议 | 渲染 |
|---|---|
| `/v1/messages`(Anthropic) | 流式:`server_tool_use{id,name:"web_search"}` + `web_search_tool_result{tool_use_id(同一 id),content:[web_search_result_location]}` 块对;非流式:同样两个 block 进 `content[]` |
| `/v1/responses` | 流式:`web_search_call` item(added→done,`action:{type:"search",query:""}`)+ markdown 来源文本;非流式:`output[]` 里同款 item + markdown message item |
| `/v1/chat/completions` | 流式/非流式:markdown `**Sources:**` 列表(该协议无 wire 级引用形状) |

markdown 渲染(`src/protocol/mod.rs::render_references_markdown`)对第三方页面文本做了防御:title 含 `[`/`]` 转 code span,url 圆括号 percent-encode。

### 6.2 usage 钳制(门控式)

```rust
// src/server/compact/plan.rs
clamp_input_usage(input_tokens, estimate)  // input > estimate*4 → 用 estimate 替换
wire_token_ceiling(request)                 // bytes/2 上限(≈最密真实分词)
```

应用点(`src/server/pipeline.rs::track_usage`,重构为 `async_stream::stream!` 有状态流):

- 流内出现 `WebSearchReferences` 事件 → 置 `web_search_seen`(状态**跨事件**持久);
- Finish 时若 `web_search_seen`:钳 `usage.input_tokens`(超上限才动),`cached_tokens` 超出钳后值时一并压下;
- 钳后的值**写在 Finish 事件本身上**——下游三方(compact cache、客户端 usage、统计)全部看到干净数;
- 无 web_search 的流:usage 原样透传,usage cache 校准语义不变。

> 实现注记:第一版把 `web_search_seen` 放在 `.then()` 的 per-event 闭包里,每个事件都会重置,钳制实际永不执行(代码评审抓出)。教训:`then` 是逐项 map,跨事件状态必须用 `stream!`/`scan` 承载。pipeline 测试(`web_search_stream_clamps_polluted_usage_on_finish`)同时断言污染/干净两路径的产出事件与缓存值。

### 6.3 已知取舍

- 统计侧 `Attempt::observe_usage`(stream.rs:201)记录的是**原始污染值**:有意保留,便于诊断钳制命中情况(统计口径 = 上游真实工作量;客户端口径 = 修正后口径)。
- `wire_token_ceiling` 不含 base64 附件字节数——视觉+web_search 混合会话的上限偏大,可能逃逸钳制;当前未观察到该形态,留作已知限制。
- 上游 usage 虚高 8× 以内的请求(如 478K 字符那次)不会被钳(阈值 ×4);但该形态是"长历史 + 少量搜索",20K 级污染不会触发 200K 窗口的压缩,可接受。

---

## 7. 验证

- 单测/契约:395 passed / 0 failed(新增:parser references 提取、messages 块对链接断言、responses `web_search_call` 帧序、pipeline 钳制双路径),clippy `--all-targets` 零警告。
- 部署建议:线上 0.0.17-beta 需重新构建镜像;Redis 里 30 分钟 TTL 的旧 usage entry 自然过期,新写入即为干净值,无需清理。

---

## 8. 排查方法备忘

本次全链路取证用到的可复用手法:

1. **wire 日志直查**:`docker cp raycast2api:/app/store/store.db /tmp/` 后用 sqlite3/python 直接读 `request_log_bodies`(part='inbound'/'upstream')与 `request_logs.response_text`(SSE 全文,一行一个 payload)——比 terminal 日志完整得多,原始 payload 一目了然。
2. **cargo 二进制 strings**:Windows 上 Git Bash 的 `strings` 对 380 MB PE 无输出,用 PowerShell `ReadAllBytes + ASCII.GetString + Regex` 提取;Rust 枚举的 serde 错误串(`data did not match any variant of untagged enum X`)是定位反序列化形状的捷径。
3. **三方客户端逆向优先级**:先查**协议消费方**(谁渲染这个数据),再定网关的输出形状——Raycast 前端 reducer 的 `case 'references'`、codex.exe 的 ResponseItem 枚举、Claude Code 的块渲染集合,三处直接给出了三协议的目标形状,不需要猜。
4. **交替模式识别**:compact 死循环在日志里呈现"大响应/小响应"交替 + `compaction_trigger` item 复现,把每个请求的 `input[]` item 类型表 + 上游 usage 拉出来对齐时间线,因果链一目了然。
