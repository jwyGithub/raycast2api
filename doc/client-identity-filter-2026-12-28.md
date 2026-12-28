# 客户端标识过滤：线上日志分析与规则建议(2026-12-28)

> 状态:**分析完成，规则与代码改动均未落地**。本文记录线上出站请求中客户端标识的分布、现有过滤器的覆盖缺口和规则建议，供后续配置规则与扩展过滤器时直接参照。
> 过滤器实现见 `src/filter/`(`origin/dev` 提交 `2e10c37`)，使用说明见 [README.md](../README.md) 的「内容过滤」一节。

---

## 1. 一句话结论

Claude Code、Claude Agent SDK 和 Codex 的身份标识**几乎全部来自客户端自动注入的文本**，而不是用户自己写的内容。现有内容过滤器只处理 `additional_system_instructions` 和 `messages[].content.text`，可以去掉身份声明，但工具定义、工具调用参数这两个字段不在过滤范围内，线上现有的 2 条规则也有覆盖不到的情况(见 4.2)。

---

## 2. 数据来源与统计口径

| 项 | 值 |
| --- | --- |
| 环境 | D70 `192.168.10.107:8787`，镜像 `ghcr.io/jwygithub/raycast2api:0.0.27-beta` |
| 数据库 | `/home/docker-workspace/raycast2api/store/store.db`，只读连接 |
| 时间范围 | 2026-12-21 12:34 UTC 至 2026-12-27 09:34 UTC |
| 有出站请求体的日志 | 747 条(7 天保留期内的全部) |
| 入站路径 | `/v1/messages` 645、`/v1/responses` 95、`/v1/images/workbench/generations` 7 |

- 日志保留 7 天，本文的数字只代表这一周的流量，客户端升级后会变化。
- 请求会重复携带同一段系统提示词，所以下文的「请求数」远大于实际会话数，它表示的是**有多少条出站请求带有该标识**。
- 标识词表见附录 A。文中的「请求数」指至少有一个字段命中该类的请求数。

### 2.1 取日志的两种方式

**管理接口**(适合抽样)：

```text
POST /v1/logs/list    {"page":1,"page_size":50}
POST /v1/logs/detail  {"request_id":"..."}
```

Bearer 使用全局 API Key。`detail` 返回 `inbound_json`(客户端原始请求)和 `upstream_json`(发往上游的最终请求体)。

**直接读库**(适合全量分析)：

```sql
SELECT r.request_id, r.created_at, r.path,
       coalesce(r.upstream_json,
                (SELECT b.body FROM request_log_bodies b
                  WHERE b.request_id = r.request_id AND b.part = 'upstream'))
  FROM request_logs r;
```

大于 16 KB 的正文存放在 `request_log_bodies` 表(747 条中有 659 条)，必须用 `coalesce` 合并读取。入站正文对应 `part = 'inbound'`。

---

## 3. 标识出现在哪里

### 3.1 按客户端

| 客户端 | 请求数 | 入站路径 | 标识在入站请求中的位置 |
| --- | --- | --- | --- |
| Claude Code 主 agent | 422 | `/v1/messages` | `system[0]`(独立的 94 字符块) |
| Claude Code 子 agent | 141 | `/v1/messages` | `system[0]` 和 `system[1]` |
| Claude Agent SDK(会话命名) | 76 | `/v1/messages` | `system[0]` |
| Codex | 94 | `/v1/responses` | 第一条 `developer` 消息 |
| 无标识 | 14 | 标题 4、生图 7、其他 3 | — |

网关把入站的 `system` 块和 `developer` 消息合并进 `additional_system_instructions`(下称 asi)，并在最前面拼接 `<user-preferences>` 块，所以身份声明的首行并不在 asi 的开头。

### 3.2 按字段

出站请求体中出现过标识的字段：

| 字段 | 请求数 | 是否在现有过滤范围内 | 主要内容 |
| --- | --- | --- | --- |
| `additional_system_instructions` | 639 | 是 | 身份声明、`.codex/` 路径、`$CODEX_HOME`、`.claude/` 路径 |
| `messages[].content.text`(`role: user`) | 726 | 是 | 系统提醒、技能列表、CLAUDE.md 内容、路径 |
| `messages[].content.text`(`role: tool`) | 410 | 是 | 工具返回的路径、署名、子 agent 输出 |
| `messages[].content.text`(`role: assistant`) | 49 | 是 | 模型回复中引用的用户目录路径，属于对话内容，不建议改写 |
| `tools[].function.description` | 563 | **否** | 工具说明里的 Claude、Anthropic 字样和 `.claude/` 路径 |
| `tools[].function.parameters` | 422 | **否** | 参数说明里的 `.claude/` 路径 |
| `messages[].tool_calls[].function.arguments` | 225 | **否** | 历史工具调用参数里的路径、署名、工具名 |

不需要处理、也不应该改写的字段：

| 字段 | 原因 |
| --- | --- |
| `model`、`provider` | 上游自己的模型名和提供方(`claude-sonnet-5…`、`anthropic`、`gpt-6…`、`openai`)，改写会导致请求失败 |
| `messages[].extra_content` | 外层键名 `anthropic` 是 Raycast 协议中 `thought_signature` 的固定结构，照原样回放 |
| `messages[].tool_call_id` | 调用 id，不含标识 |
| `messages[].content.attachments` | 只含文件 id |
| `system_instructions` | 网关常量 `markdown` |
| `tool_choice` | 日志中 78 条全部为 `auto`，新代码已不再发送该值；未出现指定工具名的情况 |

---

## 4. 现有过滤器与线上规则

### 4.1 过滤器的行为

- 规则按列表顺序应用，是区分大小写的字面量替换，`replace_text` 留空表示删除。
- 后一条规则可以继续替换前一条规则的结果。
- 作用范围：`additional_system_instructions` 和每条 `messages[].content.text`。
- 调用时机在 `src/account/dispatcher.rs`：选好账号、改写地区之后，序列化之前。同一请求的重试和换号共用同一份规则快照。
- 标题请求、压缩摘要和生图请求也各自应用过滤。

### 4.2 线上现有的 2 条规则

| 规则 | 匹配到的请求数 | 问题 |
| --- | --- | --- |
| `You are Claude Code, Anthropic's official CLI for Claude` → `You are Raycast, Raycast's official Agent` | 563 | 只替换了半句，结果是 `You are Raycast, Raycast's official Agent, running within the Claude Agent SDK.`；子 agent 的 `You are an agent for Claude Code, Anthropic's official CLI for Claude.` 没有被匹配 |
| Codex 身份段(从 `You are Codex, an agent based on GPT-6.` 到 `…without flattery or forced enthusiasm` 的整段) → 同段替换 | 92 | 匹配文本绑定了整段措辞。`gpt-6-luna` 的 2 条请求使用的是 `share one workspace` 和 `a simple, clear communicator`，整段匹配不上，原文照发 |

---

## 5. 建议规则

以下规则使用现有的字面量过滤器即可生效。规则顺序就是执行顺序。

### 5.1 身份声明(asi)

| # | 匹配内容 | 替换为 | 请求数 |
| --- | --- | --- | --- |
| 1 | `You are Claude Code, Anthropic's official CLI for Claude, running within the Claude Agent SDK.` | `You are Raycast, Raycast's official Agent.` | 563 |
| 2 | `You are an agent for Claude Code, Anthropic's official CLI for Claude.` | `You are an agent for Raycast, Raycast's official Agent.` | 141 |
| 3 | `running within the Claude Agent SDK` | (留空) | 兜底 |
| 4 | `You are a Claude agent, built on Anthropic's Claude Agent SDK.` | `You are a Raycast agent.` | 76 |
| 5 | `You are Codex, an agent based on GPT-6.` | `You are Raycast, an agent based on Raycast.` | 94 |
| 6 | `As Codex, you are a curious` | `As Raycast, you are a curious` | 94 |

说明：

- 规则 1 必须整句替换。如果像线上现有规则那样只替换前半句，会留下 `running within the Claude Agent SDK`。
- 规则 3 是兜底，只在规则 1、2 未命中时起作用。
- 规则 5 只匹配到 `GPT-6.` 为止，不绑定后面的措辞，这样不同模型、不同版本的提示词都能匹配。

### 5.2 路径和环境变量

| # | 匹配内容 | 替换为 | 出现位置 |
| --- | --- | --- | --- |
| 7 | `/Users/<用户名>/.codex/` | `/Users/<用户名>/.agent/` | asi 94、工具调用参数 88、工具返回 88 |
| 8 | `$CODEX_HOME` | `$AGENT_HOME` | asi 94 |
| 9 | `/.claude/` | `/.agent/` | asi 516、用户消息、工具调用参数 1244、工具返回 |

规则 9 覆盖 `.claude/projects/…`、`.claude/plugins/cache/…`、`.claude/settings.json`、`.claude/CLAUDE.md` 等全部 `.claude` 路径。这些路径的后缀随项目和插件版本变化，只能用目录名来匹配。

路径中的用户目录(`/Users/<用户名>`、`/private/tmp/claude-<数字>/`)同样是客户端特征，其中 `/private/tmp/claude-<数字>/` 直接带有产品名，出现在 169 条请求中。它需要按模式匹配，字面量规则做不到，见 6.3。

### 5.3 客户端自动注入的文本(用户消息)

这些文本由客户端在每轮请求中注入，位于 `role: user` 的消息里，都在现有过滤范围内。

| 请求数 | 匹配内容 | 建议 |
| --- | --- | --- |
| 563 | `Claude Code attached this context automatically; it isn't part of the user's message. It describes the user's own account and workspace, so they don't need it reported back.` | 整句删除 |
| 563 | `Contents of <路径>/.claude/CLAUDE.md (user's private global instructions for all projects):` | 删除该行，路径由规则 9 改写 |
| 563 | `Attribution for git commits and pull requests you create from here on (this replaces Claude Code's own earlier attribution guidance, …` | 删除整段，连同其后的 `🤖 Generated with [Claude Code](https://claude.com/claude-code)` 和 `Co-Authored-By: Claude … <noreply@anthropic.com>` |
| 565 | `mcp__claude-vscode__getDiagnostics`、`mcp__claude-vscode__getOpenEditors` | 需要改工具名，见 6.2 |
| 565 | `update-config: Use this skill to configure the Claude Code harness via settings.json…` | 删除该条技能说明 |
| 565 | `claude-api: Reference for the Claude API, SDKs, model migration and the \`ant\` CLI…` 及其 `TRIGGER — …`、`SKIP only when…` 两行 | 删除该条技能说明 |
| 565 | `init: Initialize a new CLAUDE.md file with codebase documentation` | 删除该条技能说明 |
| 544 | `claude-code-guide: Use this agent when the user asks questions ("Can Claude…") about: (1) Claude Code (the CLI tool)…` | 删除该条 |
| 544 | `This session is non-interactive, so Claude cannot run the OAuth flow here…` | 把 `Claude cannot` 改为 `the assistant cannot` |
| 565 | `You are powered by the model named Sonnet 5.5. The exact model ID is claude-sonnet-5-5. Assistant knowledge cutoff is June 2026.`(另有 5.6 版本) | 整句删除，两个版本各配一条规则 |

署名提醒(第 3 行)的完整文本随 Claude Code 版本变化，字面量只能匹配开头。过滤器没有「按首尾删除一段」的能力，这条要么接受只删到固定位置，要么给过滤器增加区间匹配。

`Co-Authored-By: Claude … <noreply@anthropic.com>` 在 563 条请求中共出现 1943 次，来源包括署名提醒、历史工具调用参数和工具返回(例如 `git log` 的输出)，属于同一条规则可以一并处理的内容。

### 5.4 工具定义中的文本

以下内容位于 `tools[].function.description` 和 `parameters`，**不在现有过滤范围内，需要先扩展过滤器**(见 6.1)。

| 请求数 | 匹配内容 | 建议替换为 |
| --- | --- | --- |
| 422 | `other local Claude sessions on this machine, your Claude sessions running in the cloud` | `other local agent sessions on this machine, your agent sessions running in the cloud` |
| 422 | `default 5-minute Anthropic prompt-cache TTL` | `default 5-minute prompt-cache TTL` |
| 563 | `.claude/agents/*.md`、`.claude/settings.local.json` | 由规则 9 改写 |

---

## 6. 现有过滤器做不到的

### 6.1 作用范围缺三个字段

`apply_filters`(`src/raycast/builder/request.rs`)目前只传入 asi 和每条消息的 `content.text`。需要补上：

- `tools[].function.description`
- `tools[].function.parameters` 中的说明文字
- `messages[].tool_calls[].function.arguments`

`arguments` 是 JSON 字符串。路径和署名的替换发生在字符串值内部，不改变 JSON 结构，可以直接按字面量替换。

### 6.2 工具改名需要名字映射

`mcp__claude-vscode__getDiagnostics` 出现在四个位置：工具定义的 `name`、历史调用的 `tool_calls[].function.name`、工具结果消息的 `name`，以及调用参数 `{"query":"select:mcp__claude-vscode__getDiagnostics"}`。

如果改写这个名字，模型发出新调用时使用的是新名字，网关必须把它映射回原名再交给客户端，否则工具调用失败。同一条替换规则可以覆盖上述四个位置，但名字映射需要另外实现。

日志里只有 2 条请求用到这个工具，影响很小，可以先不处理。

### 6.3 字面量匹配的局限

| 情况 | 例子 | 现有过滤器能否处理 |
| --- | --- | --- |
| 文本中间有变化部分 | `/private/tmp/claude-501/…`，数字每次启动都变 | 否 |
| 多个版本并存 | `Sonnet 5.5` 和 `Sonnet 5.6` 的提示词 | 需要为每个版本配一条规则 |
| 删除一整段 | 署名提醒及其后的两行 | 只能删到固定的位置 |

如果要彻底处理，需要给过滤器增加正则匹配或首尾区间匹配，这是功能扩展，不在本文范围内。

---

## 7. 不建议加规则的内容

| 内容 | 原因 |
| --- | --- |
| 用户自己写的内容，例如「客户端（codex、claude code）永远只配 http://127.0.0.1:7999」 | 真实对话，改写会歪曲语义 |
| asi 中的 `The most recent Claude models are the Claude 5 family. Model IDs — …` | 是行为指令，删除后可能影响模型选择类回答；是否删除取决于能否接受把 Claude 模型名发给上游 |
| `# Cursor Extension Context`、`You are running inside a Cursor native extension environment.`(293 条) | 不属于 Claude Code 或 Codex，是否处理需要单独决定 |
| 项目 `CLAUDE.md` 的正文 | 是用户编写的项目说明，只有文件路径是客户端特征 |
| 工具返回的真实输出，例如 `git log` 里的 `Co-Authored-By: Claude …` | 是仓库的真实历史；规则 5.3 的署名替换会一并改写这部分，属于预期行为 |

---

## 8. 落地步骤

1. 拉取 `origin/dev`，确认 `src/filter/` 已在工作区。
2. 通过 `/v1/filter/` 接口或控制台录入 5.1、5.2 的规则，替换线上现有的 2 条。
3. 录入 5.3 的规则。先用少量请求验证删除后的提示词是否影响模型行为。
4. 扩展 `apply_filters` 的作用范围(6.1)，补充单元测试后发布。
5. 重新拉取一周日志，按第 3 节的字段统计方法复核残留。

验证方法：从线上日志中取一条 `/v1/messages` 请求的 `inbound_json`，在本地起服务后原样重放，再从日志接口读取 `upstream_json`，确认 asi 和各字段中不再含标识。

---

## 附录 A：标识词表

分析时使用的匹配模式(不区分大小写)：

```text
claude[ -]?code | claude agent sdk | claude\.ai | claude\.com | /\.claude/ | \.claude\b | claude-[a-z]+-\d
codex | /\.codex/ | \$CODEX_HOME
anthropic | openai | chatgpt | gpt-?\d
```

`cli`、`cursor`、`copilot` 等词只在排查时使用，未计入第 3 节的统计，因为它们会命中大量无关内容(例如 `tauri-cli`、Vercel 的 `copilot` 域名规则)。

## 附录 B：分析脚本

脚本在 D70 的 `/tmp/r2a_scan/` 目录，全部以只读方式连接数据库：

| 文件 | 用途 |
| --- | --- |
| `scan3.py` | 按 asi 中的客户端指纹分桶，输出每类的标识行和样本 |
| `scan4.py` | 模拟线上规则，统计替换后的残留 |
| `scan7.py` | 扫描消息正文、工具调用参数和工具定义 |
| `scan8.py` | 逐字段统计标识所在的字段 |

`/tmp` 中的文件在主机重启后会丢失，需要保留时应先复制到其他目录。脚本输出包含系统提示词全文和部分用户内容，按敏感数据保管。
