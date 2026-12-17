# Claude Code 尾部幻影 thinking 块：迟到 thought_signature 的空块残留

> 记录 raycast2api 网关 2026-12-17 排查的问题：Claude Code（VSCode 扩展）接入网关时，每个**纯文本/识图回合结束后**聊天里残留一个空的 "Thinking" 折叠条；而官方 API 直连没有此现象。
> 关联改动：`StreamEncoder` 签名门控 + parser 事件顺序调整（本提交，dev）。
> 取证范围：D70 线上 `raycast2api` 日志库（request_id 见 §3）、Claude Code 2.1.348 VSCode 扩展三端逆向（extension.js / webview/index.js / resources/native-binary/claude.exe = harness 2.1.351）、Agent SDK 0.3.351 mock 探针。

---

## 1. 结论速览

- **现象**：Claude Code 每回合结束后，最后一条 assistant 消息下方多出一个静态 "Thinking" 折叠条（不显示 "Thought for Ns"，永不消失）。
- **根因**：上游（gemini-4-neon 等）把 `thought_signature` 放在**终止帧**（`finish_reason:"STOP"`、`text:""`）的顶层 `extra_content.<provider>.thought_signature` 里。网关 parser 在**所有内容块已关闭之后**才发出 `ThoughtSignature` 事件；`StreamEncoder` 对该事件无条件 `ensure_block("thinking")` —— 在 text 块已关闭后**重新打开一个只有签名、没有内容的 thinking 块**挂在消息尾部。
- **Claude Code 侧表现**：harness 把这个 signature-only thinking 块作为独立 assistant 消息持久化到 transcript；webview 折叠条渲染逻辑 `thinkingOnly = toolCallCount===0 && hiddenRenderableCount>0` 且 `thinkingMillis===null`（无 thinking_delta 计时）→ 恰好命中静态 "Thinking" 回退分支（`yJe()`），而不是 "Thought for Ns"。
- **修复**：
  1. `StreamEncoder`：`ThoughtSignature` 仅在 **thinking 块当前打开**时作为 `signature_delta` 发出；无块打开或 text 块打开时**丢弃**（Anthropic 协议签名只能挂在 thinking 块上，独立签名帧本身就不是合法形状）。
  2. parser：同帧 `reasoning + signature` 时，`ThoughtSignature` 移到 `ReasoningDelta` **之后**（delta 先打开 thinking 块，签名才挂得上）。
  3. 丢弃无损：Raycast 后端回放**不校验** `thought_signature`（见 `doc/raycast-backend-protocol.md §2.2` 与 `raycast/builder/messages.rs` 注释，两种捕获（带/不带签名回放）均成功）。
- **为什么工具回合无残留**：工具回合的签名嵌在 `tool_calls[i].extra_content` 里，被 `RaycastSseToolCall`（只有 `id/name/arguments` 三字段）serde **静默丢弃** —— 没有签名事件就没有空块。副作用是工具回合签名也不回传，但同样因回放不校验而无影响。

---

## 2. 现象

- Claude Code（VSCode 扩展 2.1.348）经网关对话，每个**不带工具调用**的回合结束后，最后一条回复下方多出一个 "Thinking" 折叠条：
  - 无计时（官方直连显示 "Thought for Ns"，网关下显示静态 "Thinking"）；
  - 展开后内容为空（只有签名，无 thinking 文本）；
  - 回合已终结（text 已完整输出）却永远驻留。
- 工具调用回合结束后无此现象。
- gpt-6.2-sol 纯文本对话无此现象（该上游不发 `extra_content`）。

---

## 3. 取证

### 3.1 线上日志（D70 /v1/logs/detail，上游 NDJSON 帧序）

| request_id | 场景 | 帧序要点 |
|---|---|---|
| `01MA1RXS6914` | gemini 纯文本（标题生成） | 帧4 `{"text":"{\"title\":...}"}` → 帧5 **终止帧** `{"text":"","finish_reason":"STOP","extra_content":{"google":{"thought_signature":...}},"usage":{...}}` |
| `01MA1QSGWPB4` | gemini 识图 | 帧0-4 reasoning 增量 → 帧5 text → 帧6 **终止帧** 同上结构（签名 4544B） |
| `01MA1S5S8JB3` | gemini 工具回合 | tool_calls 帧 + `tool_calls[0].extra_content.google.thought_signature`（不产生残留） |
| `01MA1QA3Q4C6` | gpt-6.2-sol 生图 workbench | 帧1/17 **空内容帧**带顶层 `extra_content.openai.thought_signature`（3428B/3896B）+ tool_calls 帧同样内嵌 |
| `01M9X1RFZ8GX` | gpt-6.2-sol 纯文本 | 终止帧 `{"text":"","finish_reason":"stop","usage":{...}}`，**无 extra_content**（无问题） |

### 3.2 网关编码器行为（修复前）

`StreamEncoder::push` 对 `ThoughtSignature` 无条件 `ensure_block("thinking")`。用真实捕获回放（JS 复刻验证）：

```
gemini 识图流（修复前）：thinking@0 → text@1 → thinking@2   ← thinking@2 = 幻影块
gemini 识图流（修复后）：thinking@0 → text@1
```

### 3.3 Claude Code harness 侧（2.1.348 三端逆向）

**harness（claude.exe, Bun 编译, cli 2.1.351）**：把签名-only thinking 块原样持久化。mock 探针（Agent SDK 0.3.351 + 本地 mock 网关）实测：SSE 发 `content_block_start(thinking,thinking:"")` + `signature_delta` + `content_block_stop` 后，transcript 落盘两条 assistant 消息：

```
stored: text[len=7,sig=0]
stored: thinking[len=0,sig=67]    ← 幻影块持久化实证
```

（本机 646 个 thinking 块 0 个带签名 —— 官方 API 思考块必带签名，网关来源的块全部无签名，反向印证。）

**webview（webview/index.js）折叠条渲染链**：

- 折叠条件 `thinkingOnly = toolCallCount===0 && hiddenRenderableCount>0`（无 text/tool 块、有被折叠内容）；
- 标签选择：`thinkingStreaming ? "Thinking…" : thinkingMillis!==null ? "Thought for Ns" : "Thinking"`；
- `thinkingMillis` 累计各 thinking 块的 `durationMillis`，而 `durationMillis` 需要 `thinking_duration_ms`（result 事件）或块内有 thinking_delta 计时 —— 幻影块两者皆无 → `null` → **静态 "Thinking"**。

**extension.js（宿主）**：仅转发 SDK 流与 `get_context_usage` 等 RPC，不参与块渲染。

### 3.4 时序根因图

```
上游终止帧: {"text":"","finish_reason":"STOP","extra_content":{"google":{"thought_signature":X}}}
   ↓ parser
events = [ThoughtSignature(X), Finish(带 usage)]     ← 签名在 Finish 之前发出，但内容块早已关闭
   ↓ StreamEncoder(修复前)
ensure_block("thinking") → close(text@1) → start(thinking@2, 空块) → signature_delta → (finalize) stop
   ↓ Claude Code
text 消息 + 独立 thinking-only 消息（无计时）→ "Thinking" 折叠条永驻
```

---

## 4. 修复

### 4.1 `src/protocol/messages/outbound.rs` — StreamEncoder 签名门控

```rust
CanonicalEvent::ThoughtSignature(signature) => {
    // Deliverable only while a thinking block is open — see the
    // struct doc. A signature arriving after the thinking block
    // closed (the terminating empty payload) would otherwise
    // reopen a thinking block and append a phantom "Thinking"
    // fold to an already-finished reply; drop it instead.
    if self.open == Some("thinking") {
        vec![self.delta(json!({ "type": "signature_delta", "signature": signature }))]
    } else {
        Vec::new()
    }
}
```

三种落点：
- thinking 块开 → `signature_delta`（合法形状）；
- text 块开 / 无块开 → 丢弃（含终止帧迟到签名、gpt 生图空帧签名）。

### 4.2 `src/raycast/parser.rs` — 同帧事件顺序

`ReasoningDelta` 先于 `ThoughtSignature` 发出：delta 先打开 thinking 块，同帧签名（gemini 生图 workbench 实测存在）才能挂上。`aggregate()` 非流式路径顺序无关（`thought_signature` 是单槽 Option）。

### 4.3 丢弃无损的依据

- `raycast/builder/messages.rs`：回放时签名仅挂在最后一turn的 assistant 消息上；Raycast 后端不校验（2026-11-12/13 两种捕获均成功）；
- 工具回合签名一直在被 serde 丢弃，工具回合连续性从未受影响 —— 反向证明上游不依赖签名回传。

### 4.4 测试

| 测试 | 覆盖 |
|---|---|
| `late_thought_signature_is_dropped_not_reopened_as_empty_block`（messages_contract） | 无块/text 块开时签名丢弃；流以纯 text 消息收尾，无尾部 thinking 块 |
| `thought_signature_rides_open_thinking_block`（messages_contract） | thinking 块开时 `signature_delta` 正常发出，text 关块继续 |
| `same_payload_reasoning_then_signature_opens_block_before_sig`（messages_contract） | 同帧对经编码器后 delta 与签名同块同 index |
| `same_payload_signature_comes_after_reasoning_delta`（unit/raycast/parser） | parser 同帧顺序：ReasoningDelta → ThoughtSignature |
| `gemini_vision_capture_replays_without_phantom_tail_thinking_block`（messages_contract） | `01MA1QSGWPB4` 帧序经 parser + 编码器端到端回放，块序为 thinking@0 → text@1，无 @2 |

全套 412 passed / 0 failed。

---

## 5. 附带发现（未修，暂缓）

**左下角 context gauge 不显示**：webview `lit()` 渲染条件为 `totalTokens/gaugeFull > contextUsageThreshold`（默认 50，VSCode 设置可调）。`gaugeFull = rawMaxTokens - 20k(autocompact buffer) - 13k(headroom)`；数据源两条：
1. `result.modelUsage[model].contextWindow` —— harness 2.1.351 **自带**（客户端注册表常量，SDK 探针实测 sonnet-5-5 = 1,000,000，与网关无关）；
2. `compactPoint = getContextUsage` RPC（`get_context_usage`, detail=summary → `{autoCompactThreshold, rawMaxTokens, totalTokens, ...}`）—— mock 探针实测正常应答；但 webview 的 `readCompactPoint` 仅在 `compactPointIsStale`（初始/compact_boundary/换模型/进程重启）时借首条带 usage 的 assistant 帧调用**一次**，失败 `catch{}` 静默且**永不重试**（`canRereadCompactPoint` 需 `compactPointIsLowered` 等前置）。

`totalTokens` 来自 `message_delta.usage` 四项和（input+cache_creation+cache_read+output），网关已正确提供。若某会话 gauge 不显示而 usage 明明超 50%，优先排查：VSCode Output → Claude Code channel 里的 `Failed to get context usage`，或 RPC 因 "getContextUsage: no turn received yet" 失败后未再触发。

---

## 6. 复现/验证工具链

- **mock 探针**（Temp/harness-probe/）：`query({prompt: asyncGenerator 保持流开, options:{pathToClaudeCodeExecutable: claude.exe, settingSources: [] 隔离用户 settings, env: ANTHROPIC_BASE_URL → mock, model: 须在 harness 注册表内}})`；流开着时 `q.getContextUsage({detail:'summary'})` 可应答；先 break 消费循环再调 RPC → "Query closed before response received"。
- **帧序回放**：任一捕获日志（`/v1/logs/detail` 的 `response_text` NDJSON）可喂给 `StreamEncoder` 逻辑复刻验证块序。
