# raycast2api 架构与文件职责评审

2026-12-31 · `dev` · `614b9e8`

下文的行号、规模、依赖及复现结果均对应评审基线，路径从仓库根目录算起。修复后以文末的[实施记录](#实施记录)为准。

## 总体判断

建议保留单个 Cargo 包、一个库目标和一个二进制目标。当前结构支持增加协议和管理功能，测试也有较好的分层。影响长期维护的主要问题包括同一条业务规则有多个实现入口，底层模块知道上层细节，请求的生命周期分散在多个文件中。最先要做的是把行为定下来，再小步移动实现。现在拆成多个 crate 会将已有的双向引用变成迁移阻力。

评审覆盖 `src` 中 153 个 Rust 文件的目录和依赖清单，共 23,595 行。重点沿着启动、模型刷新、推理、响应流、账号刷新、代理更新、日志查询和统计结算路径读代码。行数包含注释及空行，仅用于描述规模。`src/page` 只评估模块组织和 Rust 接入方式。

## 已复现的五个问题

### 1. 高优先级 · 模型目录自动刷新会丢掉最后一份有效缓存

当进程内缓存到期、Redis 没有可用副本，上游成功返回空列表时，`src/server/state.rs:229–241` 把它作为有效结果写入本地缓存。手动刷新在 `:248–258` 把同一结果当 502，Redis 读取在 `:148–156` 也会拒绝空列表。`src/server/constants.rs:16` 的本地有效期是 300 秒。

临时测试从已有 `test-model` 的目录开始，使缓存过期，再让本机模拟上游返回空数组。目录长度变成 0，原本存在的模型随后返回 404 和 `model_not_found`。只要后续手动刷新没有成功，这份空目录就可能被当成新鲜结果使用 5 分钟。

**建议** 在自动和手动刷新共用的取数入口校验非空。自动刷新遇空走已有退避逻辑，有旧值时回退，无旧值时明确报上游失败。手动刷新维持现有错误语义。行为稳定后，把缓存、刷新锁、退避时间和 Redis 副本状态一起移至 `model/catalog.rs`，保留 `AppState` 的调用入口。现有 `tests/unit/server/model_cache_redis.rs:83–92` 只验证未写入 Redis，还应验证本地目录。

### 2. 高优先级 · 额度资料与可用状态可能只写入一半

`src/account/quota_refresh.rs:105–108、117–119、166–175` 先保存资料，再保存可用状态。`src/account/store.rs:754–778` 中冷却和可用状态更新都忽略数据库执行结果，调用方无法感知失败。

临时测试使用内存 SQLite，对 `available` 字段的更新注入失败，执行刷新成功分支中的两次写入。余额成功保存为 0，账号仍可被选中。测试直接覆盖落库步骤，没有调用真实的额度查询服务。

**建议** 让 `decide` 保持纯函数，由 `AccountStore` 在一条更新或一个事务内保存资料和相应状态，`Keep` 保持原有可用状态。返回 `Result`，区分执行失败与目标记录已消失。冷却写入也应明确报告失败。手动恢复在 `src/account/service.rs:13–27` 有强制恢复含义，是否应该覆盖已确认的零额度需另立契约，不能在移动代码时顺手改变。

### 3. 中优先级 · Messages 错误格式随失败阶段变化

`src/server/handlers/inference/messages.rs:25–41` 将解析和部分早期错误交给 `GatewayError` 默认响应，结构见 `src/error/response.rs:25–57`。非流式聚合失败走 `src/server/pipeline.rs:46–55` 的协议渲染器。`src/protocol/messages/error.rs:17–23` 明确生成顶层 `type` 为 `error` 的对象。

临时测试通过完整路由向 `/v1/messages` 和 `/v1/messages/count_tokens` 传空消息列表，两个响应都是 400，都只有嵌套的 `error` 对象。客户端依赖顶层标记时需额外兼容。

**建议** 由 Messages 的 HTTP 边界统一选择错误渲染器。把状态码、错误码和重试响应头作为共用信息保留，特别是 `Retry-After` 和 `x-should-retry`。分开测试 JSON 提取失败、语义校验失败、准入失败和上游聚合失败。SSE 响应头送出后的错误继续遵循流式协议。

### 4. 中优先级 · 代理地址修改后地区缓存沿用旧结果

`src/proxies/store.rs:329–367、444–457` 用代理 ID、revision 和超时区分客户端。`src/raycast/client.rs:102–121、162–169` 只把 ID 传给地区解析器。`src/geo/mod.rs:76–89` 因此命中旧条目，成功缓存的寿命是 10 分钟，见 `src/geo/constants.rs:9`。

两个本机模拟代理分别返回日本和美国。保持 ID、修改代理端口后，常规查询仍返回 `ja-JP`，使用相同新客户端独立查询得到 `en-US`。受影响的是地区和时区元数据，测试没有发现请求仍使用旧网络连接。

**建议** 让地区解析器拿到构造客户端时使用的同一版本，在该 ID 的缓存条目内校验版本，避免更新时另外查询导致版本不一致。保留原有并发合并和超时策略。

### 5. 中优先级 · 日志详情把查询失败归为记录不存在

`src/log/store.rs:533–544` 用 `.ok()` 抹掉所有读取错误，`src/server/handlers/management/logs.rs:45–54` 把缺失值统一映射成 404。列表接口已能单独报告数据库错误。

临时测试先写入并确认存在的记录，再将内存库中的表临时改名模拟读取失败，详情处理器返回 `NotFound`。

**建议** 让查询返回 `Result<Option<LogDetail>, _>`，仅把确实不存在的记录转成 `None`，让其余错误按内部错误处理。该方法是公开接口，若需要保持外部调用兼容，可先提供可区分错误的查询入口并迁移管理接口。

## 模块与文件职责

| 模块 | Rust 文件 / 行 | 结论与具体建议 |
|---|---:|---|
| `main.rs` | 1 / 11 | 保留。只承接异步入口、输出启动失败和退出码。|
| `lib.rs` | 1 / 51 | 收窄新增公开接口。当前 18 个顶层库模块中有 16 个公开，`app` 和集成测试确实需要跨目标使用其中一部分。以实际调用者为准，已有路径按兼容性处理。|
| `app/` | 6 / 222 | 保留 `bootstrap / jobs / serve / state`。`app/mod.rs:9–24` 先绑定端口再初始化数据库，已有启动契约保护。`app/state.rs:45–58` 与 `server/state.rs:96–102` 分别装配后台和请求客户端，建议让两者从同一份已配置客户端派生。|
| `config/` | 4 / 150 | 启动解析校验和运行时设置分开合理。`mod.rs:11–14` 重导出账号、代理和上游常量以兼容旧调用，新增代码直接引用常量所属模块。|
| `core/` | 12 / 808 | `message / request / event / response / tools / usage` 分工清楚。`attachment.rs:72、136、179、190` 同时处理网络读写相关逻辑与上传字段。保留纯解析，把 HTTP 下载和上传命名、校验移到相应的传输实现。`page.rs` 是通用分页工具，优先级低。|
| `error/` | 5 / 348 | 保留错误定义、账号错误判定、外部错误转换、状态映射和 HTTP 响应分工。协议错误体的选择应由协议入口负责。|
| `filter/` | 3 / 836 | 三文件分工基本合理。`mod.rs` 做规则编译与执行，`store.rs` 管理持久化和快照，`tools.rs` 处理工具结构及名称还原。优先解决下文的双向依赖。|
| `account/` | 9 / 2,523 | 重点调整。`wire / token_renewal / quota_refresh / file_cache` 职责明确。`dispatcher.rs:222–509` 在一次发送中混合调度和多项请求准备工作，先把 `upload_image、upload_attachments、record_reference_vision` 移至私有附件子模块。`store.rs` 保留轮询与写锁的一致性，再将迁移代码独立。|
| `model/` | 2 / 184 | `store.rs` 管理别名和缓存合理。目录刷新目前分散于 `server/state.rs`，适合在本模块新增与别名存储并列的目录实现，不要继续扩大别名存储的职责。|
| `key/` | 4 / 838 | `store.rs:71–149` 的状态、有效期和额度判定可以独立测试。持久化、并发名额和用量结算的顺序应保留。`wire.rs:128–185` 的定点数解析同时被上游用量计算复用，后续可与接口类型分开。|
| `proxies/` | 3 / 883 | `store.rs` 同时处理配置、SQL、客户端缓存和网络探测。把 `probe_url、query_exit` 等网络操作移到 `probe.rs`，保留按版本条件写回结果的逻辑。探测目标由调用端传入，消除对上游端点的反向引用。|
| `geo/` | 2 / 278 | 当前体量可保留。`mod.rs` 聚合机器地区、国家映射、查询及缓存，短期只需统一版本失效语义。|
| `protocol/` | 22 / 4,188 | 保留按客户端协议分组，再按 `wire / inbound / outbound` 划分的结构。优先拆 Responses 的流编码状态，避免协议细节进入 HTTP 处理器。|
| `raycast/` | 20 / 4,457 | `builder` 的请求、消息、回放和工具拆分值得沿用。`sse / peek / parser` 分层清晰。优先简化 `stream.rs` 的跨帧状态，再按需拆分客户端的不同业务请求。|
| `server/` | 35 / 4,749 | 路由、管理接口、推理接口、会话和健康检查的边界可保留。模型缓存、请求生命周期和生图编排是主要调整点，详见下节。|
| `storage/` | 5 / 382 | 保留 SQLite 连接、Diesel 表声明和 Redis 访问分工。迁移仍归业务模块所有。明确哪些初始化失败必须终止启动，哪些允许降级。|
| `log/` | 8 / 1,136 | `queue / context / format / trace / wire` 职责明确。`store.rs` 先修详情错误，再按需提取迁移。查询前等待已提交写入的约定应保留。|
| `statistics/` | 5 / 768 | `context / attempt / store / wire` 边界合理。`store.rs:61–138` 迁移体量较大，可单独成文件。`:178–210` 完成记录与用量入账同事务，提交后才更新缓存，必须保留。|
| `vision/` | 4 / 512 | 保留。`store.rs` 的图片去重、文件锁、最后一条引用删除需要协调。分拆时不能让 SQL 和文件操作各自决定生命周期。|
| `signature.rs` | 1 / 71 | 单一职责。现有协议一致性测试独立保留，不需要新建一层目录。|
| `util.rs` | 1 / 200 | 时间、标识符和展示辅助函数规模可控。后续按实际调用归属移动专用函数，避免继续吸纳业务规则。|
| `page/` | 非 Rust | 管理台由入口、组件和 9 个视图组成，`server/page.rs` 只负责静态资源提供。保留目前的前后端边界。|
| `tests/` | 68 / 17,328 | 14 个顶层 Rust 测试文件、49 个单元测试文件、5 个支持文件。49 个单元测试文件均有 `#[path]` 引用。适当把跨路由场景从大单测文件迁至已有契约测试，移动源文件时同步验证测试仍被发现。|

## 关键子模块怎么拆

### filter

`src/filter/mod.rs:55–126` 管编译、快照和单次执行入口，`:128–168` 管命中统计和扩展预算，`:170–253` 管替换实现。三者围绕同一套规则变化，可以继续共存。只有替换语法继续扩展时，才值得把引用解析和 `ActiveRule::replace` 一起移到私有 `replace.rs`。

`src/filter/store.rs:166–184` 在事务内生成并验证快照，提交后仍持有数据库写锁直至发布新快照。这是防止并发发布乱序的关键边界。保留这段顺序。`Rule` 同时是 Diesel 查询结果和执行输入，若持久化字段继续增加，优先让 `ActiveRule` 仅持有执行所需字段。`tests/unit/filter.rs:32、110、292、333、439、579` 已覆盖多项关键约定。

### protocol 与 raycast

| 位置 | 拆分判断 |
|---|---|
| `protocol/chat_completions` | 保持现状。`wire.rs` 接近 400 行但多为同一个协议的输入、输出和分块类型。|
| `protocol/messages` | 保持输入解析和输出渲染分离。先统一前述协议错误入口，再考虑把 `outbound.rs` 中的 SSE 状态机独立成文件。|
| `protocol/responses` | `outbound.rs` 共 862 行。`:128` 开始构造完整响应，`:255` 开始定义流帧。建议由 `outbound.rs` 保留协议入口和完整响应，私有 `stream.rs` 持有跨帧状态，复用响应对象构造。`server/handlers/inference/responses.rs:47–53` 从 SSE 最后一帧取回非流式响应，依赖帧顺序，宜改成直接使用协议层的响应对象。|
| `protocol/images` | 输入约束、返回体和传输类型足以覆盖当前单图接口，不需要强行复用对话事件的抽象。|
| `raycast/builder` | 保留 `messages / replay / request / tools`。按不同变更原因拆开，适合用作其他大文件的参考。|
| `raycast/client.rs` | 调用端先从账号记录提取发送所需的最小路由信息，减少客户端对完整数据库行的依赖。`transport.rs` 继续处理传输，模型列表规范化可以独立测试。|
| `raycast/stream.rs` | `decode_events` 从 `:127` 开始，`:250–328` 处理搜索事件关联，`:329–414` 处理终帧和迟到用量。先独立这两组状态转换，保留统一的流轮询、取消和终止点。确保终帧前发完待处理事件，且结算只发生一次。|
| `raycast/wire.rs` | 主要是上游契约类型。体积本身不足以证明要拆。后续可按模型、对话和额度类型各自的变更频率决定。|

### server

| 位置 | 拆分判断 |
|---|---|
| `mod.rs / health.rs / session.rs / page.rs` | 路由装配、健康状态、会话生命周期、静态文件各自独立。`handlers/health.rs` 只处理 HTTP 探针，和 `health.rs` 同名有合理原因。|
| `state.rs` | `AppState` 用于持有共享服务。迁移模型目录后，原有 `models、refresh_models、resolve_model` 可先作为薄入口保留，减少调用方变动。|
| `handlers/inference` | Chat、Messages、Images、模型查询基本保持薄入口。Responses 的压缩和延迟流式发送更复杂，应保留调度差异，去掉对 SSE 数据结构的直接索引。`mod.rs:25–43、58–67` 的路径分类和路由注册需要一致性测试。|
| `handlers/management` | 按业务资源分文件有效。`models.rs` 的过滤和展示分组留在管理接口，目录获取和刷新下沉。`accounts.rs` 的批量导入若要求原子性，需要先确定契约，再决定是否把整个批次放进同一事务。|
| `middleware` | `request_logging.rs:59–85、129–143、185–202` 同时取得全局并发名额、建立请求上下文、记录日志、在延迟流轮询时恢复上下文。`pipeline.rs:70–75` 还需要其中的业务信息。建议让请求上下文与名额生命周期独立于日志是否开启。保留响应体结束或丢弃时释放名额的逻辑。|
| `pipeline.rs` | 保留多协议共用的准入、事件流和非流式聚合。`:97–108` 的单 Key 名额和中间件的全局名额作用域不同，重构时分别测试，避免响应头送出时提前释放。|
| `compact/` | 缓存命中与压缩计划分离得当。`plan.rs:47–50` 与 `raycast/title.rs:35–40` 对摘要前缀后的换行判定不同，应为两处统一一份有测试的文本识别约定。|
| `image_generation.rs` | 保留 Images 与工作台共享执行流程。`generate` 从 `:80` 起处理附件、请求、进度、下载及结算。先抽取单次附件准备和生成完成处理，继续在外层维护重试决策。保持生成已经开始后不重复发起的约定。|

## 依赖约束和工程质量

模块间存在以下五组直接双向引用。它们发生在同一个库目标内部，Rust 可以编译。它们的维护成本取决于各自承担的职责。

| 双向引用 | 直接依据 | 建议 |
|---|---|---|
| `account ↔ raycast` | `src/account/dispatcher.rs:18–23`、`src/raycast/client.rs:102–104` | 保留账号层调用上游，避免上游必须认识完整 `AccountRow`。|
| `server ↔ raycast` | `src/server/pipeline.rs:26–30`、`src/raycast/title.rs:40` | 共享摘要文本判定，避免上游层引用 HTTP 层的私有业务约定。|
| `proxies ↔ raycast` | `src/proxies/store.rs:470、480`、`src/raycast/client.rs:114` | 网络探测的目标由装配处指定。`src/proxies/mod.rs:13–15` 已说明期望的依赖方向。|
| `core ↔ filter` | `src/core/request.rs:53`、`src/filter/tools.rs:2、18–32` | 优先分离纯请求与运行期过滤上下文。若调整代价较大，先保留现有快照，确保压缩、重试和标题请求共享同一组规则。|
| `config ↔ raycast` | `src/config/mod.rs:11–14`、`src/raycast/client.rs:18` | 这是显式兼容导出，优先级最低，不宜直接删除。|

### 初始化与文档

- `src/account/store.rs:242`、`src/model/store.rs:62` 和 `src/statistics/store.rs:138` 对初始化失败使用 `expect`，而 `filter` 和 `proxies` 返回 `Result`。关键依赖的初始化失败宜统一传播到 `app`。请求日志在 `src/log/store.rs:202–209` 选择告警后继续，结合 `src/log/mod.rs` 的诊断日志定位，允许保留这种降级，但应让运维能区分日志不可用与没有记录。
- `README.md:241–274` 的结构清单遗漏 `key` 和 `vision`，还列出当前工作树不存在的 `deploy/`。`src/lib.rs:4–21` 的模块清单也没有覆盖现有全部功能。`src/raycast/mod.rs:1–7` 所说的替换上游只需修改该模块，和现有调用实际使用 `RaycastRawModel` 等具体类型的情况不一致。
- 严格 Rustdoc 检查发现 `src/raycast/endpoints.rs:34、51` 中两处 `Transport` 引用失效。可以改用指向 `crate::proxies::Transport` 具体变体的完整路径。`.github/workflows/docker-publish.yml` 的校验目前由版本标签触发，建议在合并前也执行基础检查。

## 实施顺序与基线验证

1. 先修复模型和账号状态的两处高优先级问题，再处理错误格式、缓存失效和日志查询。每项变更独立保留回归用例。
2. 抽离模型目录、账号附件、代理探测。按已有模块组织移动私有实现，保持路由和已发布入口稳定。
3. 对 SSE 状态转换和请求上下文进行单独重构，回归客户端中断、迟到用量、搜索结果顺序、并发名额归还和单次结算。
4. 最后更新模块文档与可见性。维护过程中按实际复用需求重新判断 crate 边界。

| 基线检查 | 结果 |
|---|---|
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --locked --all-targets -- -D warnings` | 通过 |
| `cargo test --locked -q` | 460 通过，3 忽略 |
| `cargo test --locked -q -- --ignored` | 3 个 Redis 相关测试全部通过 |
| `node --experimental-vm-modules --test tests/*.test.cjs` | 50 通过 |
| `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --document-private-items` | 失败，2 个文档链接无法解析 |
| 临时副本的 5 个新增断言测试 | 基线全部失败，分别复现上述 5 个行为。|

## 实施记录

### 第一阶段 · 已修复的行为

| 问题 | 处理方式 | 仓库内的回归测试 |
|---|---|---|
| 空模型目录覆盖缓存 | 上游取数处拒绝空列表。自动刷新回退到旧目录并退避 30 秒。冷启动首次遇空返回 502，退避期内返回 503。手动刷新可跳过退避，失败时保留原目录。 | [本地缓存与并发](../tests/unit/server/state.rs)、[Redis 副本](../tests/unit/server/model_cache_redis.rs) |
| 额度与账号状态分别写入 | 自动刷新把资料和可用性放在同一条 SQL 中更新。额度未知时保留可用状态和原因。状态更新失败及账号已删除会向调用方报告，手动恢复维持原语义。 | [写入失败与回滚](../tests/unit/account/store.rs)、[刷新决策](../tests/unit/account/quota_refresh.rs) |
| Messages 错误结构不一致 | 两个 POST 路由统一处理鉴权、JSON 和语义校验错误。生成请求的准入、全局并发和非流式聚合错误也使用顶层 `type: error`。保留已有错误码、重试提示和原 HTTP 状态。 | [路由与中间件](../tests/unit/server/handlers/inference/messages.rs)、[协议错误与重试](../tests/messages_contract.rs) |
| 代理修改后沿用旧地区 | 客户端和版本取自同一条代理记录。每个 ID 保留一个缓存槽，仅在版本匹配且未过期时复用。 | [代理地址切换与版本写回](../tests/unit/proxies/store.rs) |
| 日志详情误报 404 | 管理接口改用 `try_detail`，不存在返回 404，查询失败记录内部错误并返回 500。原有 `detail` 入口继续可用。 | [日志接口](../tests/logs_contract.rs) |

**Rust 调用方兼容性**　`AccountStore::mark_unavailable`、`set_available`、`mark_cooldown` 改为返回 `Result<(), GatewayError>`，直接调用者需处理失败。仓库内调用者已更新。原有 HTTP 路径、数据库表结构及 Redis 键格式保持不变。

### 第二阶段 · 已完成的文件拆分

| 原文件 | 拆分后的职责 | 保留的边界 |
|---|---|---|
| [server/state.rs](../src/server/state.rs) · 314 → 177 行 | [model/catalog.rs](../src/model/catalog.rs) 持有本地目录、刷新锁、失败退避及 Redis 副本状态。[model/constants.rs](../src/model/constants.rs) 管理时长。 | `AppState` 继续提供查询、手动刷新和别名解析入口。缓存命中时不执行上游请求。 |
| [account/dispatcher.rs](../src/account/dispatcher.rs) · 924 → 593 行 | [dispatcher/attachments.rs](../src/account/dispatcher/attachments.rs) 负责下载、格式校验、上传、文件 ID 缓存和图片日志。 | 保留账号选择和重试决策。聊天允许省略失败的图片，生图参考图失败继续向调用方报错。 |
| [proxies/store.rs](../src/proxies/store.rs) · 792 → 500 行 | [proxies/probe.rs](../src/proxies/probe.rs) 负责网络请求和出口解析。[raycast/proxy.rs](../src/raycast/proxy.rs) 提供默认探测目标并保留 `ProxyStore::test` 与 `test_input`。 | 存储层按版本写回探测结果。`proxies` 不再直接依赖 `raycast`，`ProxyInput` 与 `ProxyProbeResult` 的原有导出路径保留。 |

已同步 [README](../README.md)、[Redis 缓存说明](redis.md) 和模块文档，修复 [endpoints.rs](../src/raycast/endpoints.rs) 中两处 Rustdoc 变体链接。

### 第三阶段 · 流式响应与请求生命周期

| 入口 | 拆分后的职责 | 回归验证 |
|---|---|---|
| [raycast/stream.rs](../src/raycast/stream.rs) · 562 → 355 行 | [stream/state.rs](../src/raycast/stream/state.rs) 关联搜索调用、引用和原始结果，合并迟到的用量。每次重试创建独立状态。字节读取、超时、重试、图片下载和结算仍归流解码器。 | [事件顺序与重试](../tests/unit/raycast/stream.rs)、[统计与取消](../tests/unit/statistics/attempt.rs)、[重复终帧和费用](../tests/unit/key/store.rs) |
| [responses/outbound.rs](../src/protocol/responses/outbound.rs) · 862 → 322 行 | [outbound/stream.rs](../src/protocol/responses/outbound/stream.rs) 持有输出项、序列号和终帧状态。两种输出方式共用搜索项和压缩项构造。非流式压缩直接组装响应，和 SSE 终帧复用同一份响应结构。 | [HTTP 响应对比](../tests/unit/server/handlers/inference/responses.rs) 只忽略每次生成的 ID 和时间值，单独检查其格式。[协议契约](../tests/responses_contract.rs) 覆盖事件顺序和终帧。 |
| [middleware/request_logging.rs](../src/server/middleware/request_logging.rs) · 229 → 115 行 | [request_context.rs](../src/server/middleware/request_context.rs) 在鉴权后建立请求作用域，持有全局并发名额，并在延迟流轮询时恢复身份。[pipeline.rs](../src/server/pipeline.rs) 在解析模型后取得单 Key 名额。两种名额各自随响应体读完或丢弃而归还。 | [请求上下文](../tests/unit/server/middleware/request_context.rs) 单独挂载鉴权和上下文层，验证交错轮询、断开、名额归还和费用。[日志采集](../tests/unit/server/middleware/request_logging.rs) 验证独立挂载旧入口仍可记录正文。 |

**搜索顺序**　旧实现上有两条回归断言失败。原始结果先到时，引用已经齐全，正文仍会先发出。上一次搜索缺少结果时，下一次搜索的结果还可能被配给上一组引用。现在两部分到齐即按帧内顺序交付，新搜索开始前先发出上一组未配齐的引用。当前解析器只提取完成通知中的结果文本，按串行搜索关联。若上游开始交错执行多个搜索，需要可核对的调用 ID 才能可靠配对。

**终止与费用**　无用量的结束帧保留最初的结束原因，等待用量或流结束。显式错误优先，待发引用先于终止事件发出。未轮询响应或仅读取 `response.created` 后断开，会清理未绑定的预留记录。收到部分正文、尚未收到用量时断开，测试验证该次推理记为 `cancelled`。随后正常完成的一次推理只计费一次。

**兼容性**　保留 `responses::outbound::{StreamEncoder, SseFrame}` 和 `server::middleware::request_logging` 的公开路径。默认路由分别挂载上下文和日志采集，未增加日志开关、依赖、数据库迁移或新 HTTP 路由。

### 第四阶段 · 模块可见性与公开接口

对照[库入口](../src/lib.rs)、[二进制装配](../src/app/state.rs)、集成测试和库内单元测试核对调用方。以下比较只覆盖第三阶段结束至第四阶段完成之间的变更。当前路由、请求生命周期和模块职责见[架构与请求流程](./architecture.md)。

| 范围 | 处理与验证 |
|---|---|
| 库外不可达的声明 | 全目标检查发现 59 处不可达的 `pub`，其中 57 处在业务代码中，2 处在[生图测试夹具](../tests/support/image_generation.rs)中。按调用范围改为私有、父模块可见或库内可见。库启用 `unreachable_pub` 和 `unnameable_types` 告警，由严格 Clippy 检查。 |
| 日志公开类型 | `LogEntry` 和 `LogDetail` 的命中字段已公开，但库外无法直接写出元素和作用域的类型名。[log::wire](../src/log/wire.rs) 现在导出 `FilterHit` 和 `FilterScope`，过滤规则与执行器仍为内部实现。[外部契约测试](../tests/logs_contract.rs) 验证公开路径、作用域键及 JSON 往返。 |
| HTTP 内部调用 | 路由分类、推理流程与压缩计划限于 `server`，模型列表转换仅供两组处理器共用。[路由契约](../tests/unit/key/store.rs) 通过真实路由验证托管 Key 对 5 个 POST 入口和模型查询的访问，同时覆盖错误方法及相邻管理路径。 |
| 压缩摘要约定 | 将摘要前缀移至 [core/constants.rs](../src/core/constants.rs)，原有 `server::compact::SUMMARY_PREFIX` 继续可用。前缀内容未变，[标题判定](../src/raycast/title.rs) 不再直接依赖 HTTP 层。[标题回放](../tests/unit/raycast/title.rs) 和[压缩测试](../tests/unit/server/compact/mod.rs) 覆盖两处调用。 |

**兼容性核对**　以 `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --lib` 生成公开文档，比较模块、重导出、类型和成员的名称清单。原有条目没有减少，新增两种日志类型及其成员。保留 `config` 的兼容导出、`account::quota_refresh::AvailabilityDecision`、`proxies::store::{ProxyInput, ProxyProbeResult}`、Responses 流编码器和集成测试使用的 `geo::test_region`。清单比较不验证所有签名或第三方调用，第一阶段的返回值调整仍需库调用方处理。

### 修复后验证

沿用基线表中的命令。下列各阶段的格式检查、严格 Clippy、含私有项的严格 Rustdoc 和 `git diff --check` 均通过。Redis 用例默认忽略，单独执行后计入 Rust 合计。

| 验证点 | 常规 Rust | 单独执行 Redis | Rust 合计 | 前端 |
|---|---:|---:|---:|---:|
| 第二阶段完成 | 467 | 4 | 471 | 50 |
| 第三阶段完成 | 472 | 4 | 476 | 50 |
| 第四阶段完成 | 474 | 4 | 478 | 50 |

第四阶段额外检查了 `unreachable_pub`、`unnameable_types`、`private_interfaces` 与 `private_bounds`，全目标无告警。核对了 6 条推理路由的路径、方法与文档，`tests/unit/` 下 50 个 Rust 文件均能找到模块引用。

验证使用本地模拟上游、测试数据库和独立 Redis 实例，未覆盖真实上游、生产负载和多进程共享数据库。

### 后续范围

四个计划阶段已完成。评审基线中的 `proxies ↔ raycast` 和 `server ↔ raycast` 已解除直接双向引用。仍保留 `account ↔ raycast` 的账号记录、`core ↔ filter` 的请求快照及 `config ↔ raycast` 的兼容导出。继续使用单个 Cargo 包，后续按调用需求调整这些边界。

关键存储初始化时的 `expect`、诊断日志降级的可观测性以及合并前自动检查仍是独立改进项。修改初始化行为时应同时验证启动失败的退出码和已有库构造函数的兼容性。
