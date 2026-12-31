# raycast2api 架构与请求流程

本文对应 2026-12-31 的工作树。按请求排查问题时，先从下表找到处理器，再沿请求和响应两个方向定位。重构前的问题、变更依据和测试结果见[架构评审与修复记录](./architecture-review-2026-12-31.md)。

## 1. 支持的入口路径

[路由入口](../src/server/mod.rs) 将[推理接口](../src/server/handlers/inference/mod.rs)与[管理接口](../src/server/handlers/management/mod.rs)挂到 `/v1`。协议由路由决定。推理接口接受全局 API Key 或获准的托管 Key。

| 方法与路径 | 处理器 | 主要行为 |
|---|---|---|
| `POST /v1/chat/completions` | [chat.rs](../src/server/handlers/inference/chat.rs) | Chat Completions 的 JSON 或 SSE |
| `POST /v1/messages` | [messages.rs](../src/server/handlers/inference/messages.rs) | Anthropic Messages 的 JSON 或 SSE |
| `POST /v1/responses` | [responses.rs](../src/server/handlers/inference/responses.rs) | Responses 的 JSON 或 SSE，支持显式压缩与长历史自动压缩 |
| `POST /v1/messages/count_tokens` | [messages.rs](../src/server/handlers/inference/messages.rs) | 用历史用量和请求大小在本地估算输入量，无需发起生成 |
| `GET /v1/models` | [models.rs](../src/server/handlers/inference/models.rs) | 查询模型目录，按托管 Key 的权限筛选 |
| `POST /v1/images/generations` | [images.rs](../src/server/handlers/inference/images.rs) | 校验模型和权限，收集生成结果，以 JSON 返回 Base64 图片 |

管理路由接受控制台会话或全局 API Key。`/v1/images/workbench/generations` 属于管理路由，和 Images 共用[生图执行](../src/server/image_generation.rs)，由[工作台处理器](../src/server/handlers/management/imagegen.rs)发送进度与图片事件。`/v1/login`、`/v1/session` 和 `/v1/logout` 单独挂载。`/health` 和 `/ready` 允许匿名探测，控制台静态资源由 [page.rs](../src/server/page.rs) 提供。

## 2. 总体架构

项目只有一个 Cargo 包。[二进制入口](../src/main.rs) 调用 [app](../src/app/mod.rs)，先校验配置、绑定端口，再创建数据库连接和共享状态。启动恢复会把上次遗留的未完成统计标为中断。后台任务负责清理日志和刷新额度。服务退出时停止后台任务，等待已提交的日志写完。

[库入口](../src/lib.rs) 组织 HTTP、业务服务和存储模块。下图的箭头表示请求如何执行。图中的编号沿用协议模块注释，便于对照调用位置。

```mermaid
flowchart TB
    HTTP["① 路由与鉴权"] --> Context["请求上下文与日志采集"]
    Context --> Chat["② 对话协议解析"]
    Chat --> Request["③ CanonicalRequest"]
    Request --> Pipeline["模型解析、准入与按需压缩"]
    Pipeline --> Builder["④ Raycast 对话请求构造"]
    Builder --> Dispatch["账号调度与附件处理"]
    Dispatch --> Client["上游客户端"]
    Context --> Images["Images 与管理工作台"]
    Images --> Generate["生图执行与图片转存"]
    Generate --> Client
    Context --> Models["模型查询"]
    Models --> Catalog["模型目录与刷新"]
    Context --> Count["本地输入量估算"]
    Count --> Cache["历史用量缓存"]
    Context --> Admin["其他管理操作"]
    Admin --> Stores["各业务模块的存储与服务"]
```

## 3. 请求方向转换流程

1. [鉴权](../src/server/middleware/auth.rs) 区分推理和管理请求，并将托管 Key 身份交给后续处理。[请求上下文](../src/server/middleware/request_context.rs) 为三个对话接口和 Images 申请全局并发名额。工作台复用请求 ID 和统计上下文，不占推理接口的全局名额。[日志采集](../src/server/middleware/request_logging.rs) 在上下文建立后读取入站正文，本地计数只记录耗时。
2. [协议适配器](../src/protocol/mod.rs) 统一 Messages 的 `system`、Responses 的 `instructions` 和 `input`、Chat Completions 的 `messages` 等输入。对话请求保留来源协议、是否流式、消息、工具和生成参数，见 [CanonicalRequest](../src/core/request.rs)。
3. [推理流程](../src/server/pipeline.rs) 固定内容过滤快照，经 [AppState](../src/server/state.rs) 解析别名和目标模型，再检查托管 Key 的权限、额度与并发。[模型目录](../src/model/catalog.rs) 管理本地缓存、刷新锁、失败退避和 Redis 副本。刷新得到空列表时保留上一份可用目录。
4. Responses 在需要时通过 [plan.rs](../src/server/compact/plan.rs) 选择历史截断点、生成摘要并重建请求。[cache.rs](../src/server/compact/cache.rs) 复用匹配前缀的用量和摘要。摘要标记归 [core](../src/core/constants.rs) 管理，压缩与[会话标题](../src/raycast/title.rs)都能识别回放的摘要。
5. [请求构造器](../src/raycast/builder.rs) 根据模型能力转换消息、工具调用与工具结果。[调度器](../src/account/dispatcher.rs) 选择账号和出口，调用[附件处理](../src/account/dispatcher/attachments.rs)，负责换号和重试。对话可跳过上传失败的图片，生图参考图失败会返回错误。

## 4. 响应方向转换流程

对话上游返回 SSE。客户端的 `stream` 决定网关如何交付结果。下图描述普通对话的正常结束路径。

```mermaid
flowchart LR
    Up["上游 SSE"] --> Decode["⑦ 分帧、解析与事件排序"]
    Decode --> Events["⑥ CanonicalEvent"]
    Events -->|流式| Encoder["⑤ 协议流编码器"]
    Events -->|非流式| Aggregate["⑥ CanonicalResponse"]
    Aggregate --> Render["⑤ 协议 JSON 渲染"]
    Encoder --> SSE["客户端 SSE"]
    Render --> JSON["客户端 JSON"]
```

[stream.rs](../src/raycast/stream.rs) 处理上游读流、超时、重试和结束。[stream/state.rs](../src/raycast/stream/state.rs) 只保留单次尝试的搜索结果、引用与结束状态。结束原因先到时可继续接收迟到的用量。搜索请求按顺序关联，交错执行多个搜索仍需可靠的调用 ID。

| 客户端 | 流式交付 | 非流式交付 |
|---|---|---|
| [Chat Completions](../src/protocol/chat_completions/outbound.rs) | `choices[].delta`，最后发送 `[DONE]` | `choices[].message` |
| [Messages](../src/protocol/messages/outbound.rs) | `message_start`、内容块、`message_delta`、`message_stop` | 消息内容块与 `stop_reason` |
| [Responses](../src/protocol/responses/outbound.rs) | [流编码器](../src/protocol/responses/outbound/stream.rs) 管理输出项、序号和终帧。可在压缩前发送 `response.created` | 直接构造响应对象，压缩结果与流式终帧复用同一结构 |

- **用量**　Messages 在 `message_start` 先给出零值，最终以 `message_delta.usage` 为准。普通输入、缓存读取和缓存写入相加得到总输入。OpenAI 协议保留输入总量。[缓存写入量推算](./raycast-backend-protocol.md#34-usage-字段)只影响展示，压缩使用总输入，Key 按上游费用结算。
- **错误**　[GatewayError](../src/error/mod.rs) 统一状态映射和重试提示。[Messages 错误渲染](../src/protocol/messages/error.rs) 处理该协议的错误体。响应开始后，流编码器按各自协议发送错误事件。
- **结束和取消**　全局名额与托管 Key 名额跟随响应体，在读完或丢弃时归还。[调用尝试](../src/statistics/attempt.rs) 追踪完成、失败或取消。诊断日志的写入与费用结算分开处理。

## 5. 模块职责与公开边界

| 边界 | 维护约定 |
|---|---|
| 库调用方 | 二进制的 [app/state.rs](../src/app/state.rs) 和 `tests/*.rs` 集成测试都从库外导入接口。保留 `config` 的兼容导出、账号额度决策、代理请求与探测结果、`server::compact::SUMMARY_PREFIX` 以及 Responses 的 `StreamEncoder` 和 `SseFrame` 路径。 |
| HTTP 层内部 | [推理路由分类](../src/server/handlers/inference/mod.rs)、推理流程和压缩计划限于 `server`。管理接口与推理接口共享模型列表转换，代理管理的请求体和处理器只供该路由组使用。 |
| 跨模块业务 | `key` 与 `filter` 是库内模块。[日志类型](../src/log/wire.rs) 公开 `FilterHit` 和 `FilterScope`，调用方可读取命中次数与位置，无需接触规则存储或执行过程。 |
| 单元测试 | `tests/unit/` 和部分 `tests/support/` 文件通过 `#[cfg(test)]` 挂到受测模块。集成测试依赖的 `geo::test_region` 保持公开，库内生图夹具只在测试构建中可见。 |

[账号存储](../src/account/store.rs) 负责账号状态，额度刷新和凭据续期分别由 [quota_refresh.rs](../src/account/quota_refresh.rs) 和 [token_renewal.rs](../src/account/token_renewal.rs) 执行。[代理](../src/proxies/mod.rs) 管理客户端和出口配置，[探测](../src/proxies/probe.rs) 与[存储](../src/proxies/store.rs)分开。[地区缓存](../src/geo/mod.rs) 在配置版本变化时失效。上游客户端仍使用账号记录，模型解析仍使用上游模型类型，改动这些类型时需同步核对调用方。

[存储基础设施](../src/storage/mod.rs) 提供 SQLite 连接、表声明与 Redis 连接。各业务模块负责建表、查询与事务。[图片存储](../src/vision/store.rs) 在 SQLite 中保存元数据，文件按内容去重，默认位于账号数据库旁的 `vision/`。配置控制台密码时启动需要 Redis。模型目录、用量和摘要缓存可使用本地副本。

## 6. 变更验证与参考

- 调整公开路径时，同时编译二进制和集成测试。库开启 `unreachable_pub` 与 `unnameable_types` 检查。用 `cargo clippy --locked --all-targets -- -D warnings` 检查目标，再用严格 Rustdoc 分别生成公开文档和含私有项的文档。
- 修改推理路由时，同步检查路径、方法、鉴权、日志与响应格式。对应测试见 [Key 权限](../tests/unit/key/store.rs)、[会话边界](../tests/dashboard_contract.rs)和[请求生命周期](../tests/unit/server/middleware/request_context.rs)。完整验证命令见[评审记录](./architecture-review-2026-12-31.md#实施顺序与基线验证)。
- 运行与协议细节见 [Redis 会话与缓存](./redis.md)、[统计与结算](./statistics.md)、[上游协议记录](./raycast-backend-protocol.md)和[对话时序示例](./sequence-diagrams.md)。早期设计取舍见 [2026-11-12 优化记录](./architecture-optimization-2026-11-12.md)。
