<div align="center">

# raycast2api

**将 Raycast AI 接入 OpenAI / Anthropic 兼容客户端的自托管 HTTP 网关**

适用于 Claude Code、Codex 和其他兼容客户端。

[![Rust](https://img.shields.io/badge/Rust-edition%202024-orange?logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Version](https://img.shields.io/github/v/tag/jwyGithub/raycast2api?label=version&color=success)](https://github.com/jwyGithub/raycast2api/tags)
[![Docker](https://img.shields.io/badge/ghcr.io-jwygithub%2Fraycast2api-2496ED?logo=docker&logoColor=white)](https://github.com/jwyGithub/raycast2api/pkgs/container/raycast2api)
[![Docker publish](https://img.shields.io/github/actions/workflow/status/jwyGithub/raycast2api/docker-publish.yml?label=docker%20publish&logo=githubactions&logoColor=white)](https://github.com/jwyGithub/raycast2api/actions/workflows/docker-publish.yml)
[![Stars](https://img.shields.io/github/stars/jwyGithub/raycast2api?style=flat)](https://github.com/jwyGithub/raycast2api/stargazers)
[![Issues](https://img.shields.io/github/issues/jwyGithub/raycast2api)](https://github.com/jwyGithub/raycast2api/issues)

[核心功能](#核心功能) · [快速运行](#快速运行) · [请求示例](#请求示例) · [配置说明](#配置说明) · [项目架构](#项目架构) · [项目结构](#项目结构) · [开源协议](#开源协议) · [免责声明](#免责声明)

</div>

## 核心功能

* **协议兼容**：OpenAI Chat Completions、OpenAI Responses 和 Anthropic Messages 支持文本、工具调用及流式输出。OpenAI Images 支持单张 PNG 生图。
* **模型与上下文**：查询可用模型、配置模型别名，支持为 Responses 请求自动压缩长对话。
* **多账号池**：在可用账号之间轮询，支持令牌续期、限额冷却与换号重试。
* **管理控制台**：在网页中导入和管理账号，查看模型并配置模型别名，查看请求日志与调用统计。请求日志保留 7 天。

## 快速运行

### 准备配置

```bash
git clone https://github.com/jwyGithub/raycast2api.git
cd raycast2api
cp config.example.json config.json
```

编辑 `config.json`，填写必需的 `raycast_signature_secret` 和全局 `api_key`。需要网页登录时，设置 `dashboard_password` 和至少 32 字节的随机 `dashboard_session_secret`，并准备可连接的 Redis。字段和默认值见[配置说明](#配置说明)。

### Docker Compose（推荐）

启动前，将 `config.json` 中的 `host` 改为 `0.0.0.0`，保留端口 `8787`，让容器接收转发的请求。Compose 默认只将端口发布到宿主机的 `127.0.0.1:8787`。

[Docker Compose 配置](./docker-compose.yml)默认使用 `ghcr.io/jwygithub/raycast2api:latest`，连接已有的 Redis（`host.docker.internal:6379`）。如果 Redis 地址不同，修改 Compose 中的 `REDIS_HOST` 和 `REDIS_PORT`；需要认证时，在 `.env` 中设置 `REDIS_USERNAME` 和 `REDIS_PASSWORD`。

```bash
docker compose up -d
```

账号、日志和统计默认持久化到 `./store/store.db`，需确保 Compose 中 `user` 指定的用户可写入 `./store`。修改 `config.json` 后重启容器，修改 Compose 环境变量后重新执行 `docker compose up -d`。

### 源码运行

使用支持 Rust 2024 Edition 的工具链。本例假设 Redis 监听本机默认端口：

```bash
REDIS_HOST=127.0.0.1 cargo run --release
```

### 导入账号

发起推理请求前，至少导入一个可用账号。打开 `http://127.0.0.1:8787/`，用控制台密码登录后选择「导入账号」。也可用网关 API Key 调用 `POST /v1/accounts/create`，例如：

```bash
curl http://127.0.0.1:8787/v1/accounts/create \
    -H 'Authorization: Bearer <api_key>' \
    -H 'Content-Type: application/json' \
    -d '{
        "user": {"email": "you@example.com"},
        "access_token": "<access_token>",
        "refresh_token": "<refresh_token>"
    }'
```

控制台和接口均接受单个 JSON 对象或数组，按 `user.email` 识别账号。`refresh_token` 可选，用于自动续期。

## 请求示例

以下示例使用默认地址 `http://127.0.0.1:8787`。将 `<api_key>` 替换为全局 Key 或控制台创建的托管 Key，将 `<模型 ID>` 替换为模型列表返回的 `data[].id`。网关接受 `Authorization: Bearer <api_key>` 或 `x-api-key: <api_key>` 两种鉴权头。

### 查询可用模型

```bash
curl http://127.0.0.1:8787/v1/models \
    -H 'Authorization: Bearer <api_key>'
```

### OpenAI Chat Completions

```bash
curl -N http://127.0.0.1:8787/v1/chat/completions \
    -H 'Authorization: Bearer <api_key>' \
    -H 'Content-Type: application/json' \
    -d '{
        "model": "<模型 ID>",
        "messages": [{"role": "user", "content": "你好"}],
        "stream": true,
        "stream_options": {"include_usage": true}
    }'
```

### Anthropic Messages

```bash
curl http://127.0.0.1:8787/v1/messages \
    -H 'x-api-key: <api_key>' \
    -H 'Content-Type: application/json' \
    -d '{
        "model": "<模型 ID>",
        "max_tokens": 1024,
        "messages": [{"role": "user", "content": "你好"}]
    }'
```

### OpenAI Responses

```bash
curl http://127.0.0.1:8787/v1/responses \
    -H 'Authorization: Bearer <api_key>' \
    -H 'Content-Type: application/json' \
    -d '{
        "model": "<模型 ID>",
        "input": "你好",
        "reasoning": {"effort": "medium"}
    }'
```

以上三个对话接口可设置 `"stream": true`。所有推理接口的请求体上限为 16 MiB。部署时可用 `GET /health` 检查服务是否存活，用 `GET /ready` 检查是否就绪。

### OpenAI Images

从 `GET /v1/models` 返回的 `data[].abilities.image_generation.model` 选择已启用的 GPT Image 引擎，或使用指向该对话模型的网关别名。托管 Key 需要拥有对应对话模型的权限。

```bash
curl http://127.0.0.1:8787/v1/images/generations \
    -H 'Authorization: Bearer <api_key>' \
    -H 'Content-Type: application/json' \
    -d '{"model":"<生图引擎或别名>","prompt":"一只橘猫趴在窗边晒太阳"}'
```

成功响应含有秒级时间戳 `created` 和纯 Base64 的 `data[0].b64_json`，解码后即可保存为 PNG。当前支持单图非流式，`size`、`quality`、`background` 和 `moderation` 可省略或设为 `auto`。显式请求多图、流式预览、指定分辨率或其他输出格式会收到 HTTP 400，`error.param` 指出字段。图像专属 token 用量暂无上游来源。

## 内容过滤

控制台的「内容过滤」默认没有规则。新增规则后可编辑、启用、禁用、上移、下移或删除。规则保存在 SQLite，保存后对当前实例的新请求生效。每次请求及其重试使用同一份规则。

网关在发送对话、压缩摘要、标题和生图请求前，按列表顺序替换所选范围内的全部匹配项。后续规则可以继续替换前一条规则的结果。规则保留空格和换行，单次请求累计最多扩展 8 MiB。客户端请求日志仍可能包含原文。

| 作用范围 | 上游字段 |
| --- | --- |
| `instructions`（默认） | `additional_system_instructions` |
| `user` | 用户消息的 `content.text`，包括客户端放在用户消息里的自动上下文 |
| `assistant` | 助手历史消息的 `content.text` |
| `tool` | 工具返回消息的 `content.text` |
| `tool_description` | 本地工具的 `function.description`，保留自定义工具末尾的输入语法 |
| `tool_parameters` | 本地工具 `function.parameters` 中各层 Schema 的 `description`，保留字段名、必填项、枚举和默认值 |
| `tool_arguments` | 历史 `tool_calls[].function.arguments` 解析为 JSON 后的字符串值，包括嵌套对象和数组，保留键名和非字符串值 |
| `tool_name` | 本次请求声明的本地工具名及其引用，响应交给客户端前还原 |

`scopes` 可多选，至少选择一项。新规则及升级前未配置范围的规则默认仅处理附加系统指令。字面量模式（`literal`）区分大小写，替换内容原样写入。正则模式（`regex`）使用 Rust 正则语法，最长 4096 字节，编译时限制自动机大小，拒绝能匹配空串或零宽位置的表达式。

正则替换支持 `$0`（完整匹配）、`$1`、`${1}`、`$name` 和 `${name}`。例如 `ticket-(?P<id>\d+)` 替换为 `工单-${id}`，会将 `ticket-42` 改为 `工单-42`。`$$` 表示单个美元符号，未知引用保留原文，存在但未参与匹配的捕获组替换为空。

启用历史调用参数过滤后，参数中的路径、命令等字符串也可能被改写，无法解析的 JSON 会返回 HTTP 400。预览工具参数说明时输入完整的 `parameters` JSON，预览历史调用参数时输入参数 JSON。

工具名称规则会同步更新指定工具的 `tool_choice`、历史调用名、工具结果消息名和参数顶层 `query` 中的 `select:a,b` 引用。已映射的 `select:` 引用跳过参数文本替换。工具名称只在声明处计入命中，流式和非流式响应中的工具名及 `select:` 引用都会还原。改名后只允许字母、数字和 `_`、`-`、`.`、`:`，不得为空、使用保留策略名或与其他工具重名。预览只检查单个名称，实际请求会检查重名，冲突时返回 HTTP 400。

「规则预览」用所选范围的测试文本执行已保存并启用的规则。预览不会发往上游，也不写入请求日志。规则列表的 `hit_count` 汇总近 7 天请求日志中该规则 ID 的命中次数。每处匹配计一次，同一日志只统计最终保留的上游请求，标题请求独立统计。日志管理的「上游大小」后会显示非零命中次数，悬停、聚焦或点击徽标可查看按执行顺序排列的规则、模式、命中范围及次数。列表和详情的 `filter_hits` 保留命中时的规则信息，规则改名或删除不影响历史记录。

「导出规则」生成 `filter-rules.json`，只包含规则配置和启用状态，不含 ID、命中统计和时间戳。「导入规则」按文件顺序追加到末尾，整批校验通过后生效。重复导入会重复追加，导入前请确认启用状态，妥善保管可能含有敏感文本的文件。

管理接口使用控制台会话或全局 API Key，均为 POST。预览返回 `data.text` 和 `data.hits`，导出的 `data` 可直接作为导入请求体，其余接口的 `data` 是按执行顺序排列的规则数组。

| 接口 | JSON 请求体示例 |
| --- | --- |
| `/v1/filter/list` | `{}` |
| `/v1/filter/export` | `{}` |
| `/v1/filter/import` | `{"rules":[{"name":"工具说明","match_text":"old","replace_text":"new","scopes":["tool_description"],"enabled":false}]}` |
| `/v1/filter/create` | `{"name":"隐藏工单号","match_mode":"regex","scopes":["instructions","user"],"match_text":"ticket-\\d+","replace_text":"[工单]","enabled":true}` |
| `/v1/filter/preview` | `{"scope":"user","text":"查询 ticket-12 和 ticket-34"}` |
| `/v1/filter/update` | `{"id":1,"enabled":false}`，也可修改名称、模式、作用范围和匹配、替换内容 |
| `/v1/filter/reorder` | `{"ids":[2,1]}`，须包含全部规则 ID，每个仅出现一次 |
| `/v1/filter/delete` | `{"id":1}` |

`match_text` 不能为空，`replace_text` 留空表示删除匹配内容。新增时默认启用并排在末尾。

历史日志中的字段分布和规则建议见 [客户端标识过滤分析](./doc/client-identity-filter-2026-12-28.md)。文档中的规则需自行配置。

## 配置说明

网关从工作目录读取 `config.json`，参考[配置模板](./config.example.json)。Redis 单独通过环境变量配置。配置在启动时加载。

| 配置项 | 默认值 | 说明 |
| --- | --- | --- |
| `raycast_signature_secret` | 无 | 必填，Raycast 请求签名密钥。 |
| `api_key` | 必填 | 全局 Key，允许管理和推理。使用不含空白的可见 ASCII 字符，不能与已有托管 Key 相同。 |
| `dashboard_password` | 无 | 控制台登录密码。未配置时无法登录控制台。 |
| `dashboard_session_secret` | 无 | 启用控制台时必填，至少 32 字节，可用 `openssl rand -hex 32` 生成。 |
| `host` / `port` | `127.0.0.1` / `8787` | HTTP 服务只绑定一个地址，默认仅本机可访问。 |
| `accounts_db` | `store/store.db` | 账号、托管 API Key、请求日志和调用统计共用的 SQLite 文件。 |
| `upstream_timeout_secs` | `20` | 转发请求的超时秒数，须为正整数。流式响应持续有输出时，总时长可超过此值。 |

可通过环境变量 `RUST_LOG` 调整日志级别，默认 `info,tower_http=info`。

### Redis 环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `REDIS_HOST` | 无；Compose 为 `host.docker.internal` | Redis 地址。未配置时不连接 Redis，且需禁用控制台登录。 |
| `REDIS_PORT` | `6379` | Redis 端口。 |
| `REDIS_USERNAME` / `REDIS_PASSWORD` | 无 | Redis 认证凭据。 |
| `REDIS_DB` | `0` | Redis 数据库编号。 |
| `REDIS_KEY_PREFIX` | `raycast2api` | Redis 键的命名空间。 |

控制台的会话保存在 Redis，固定有效 24 小时。管理接口可用有效会话或网关 API Key 调用；推理和模型接口使用独立的 API Key 规则。仅运行 API 时，可省略 `dashboard_password` 和 `REDIS_HOST`；Compose 默认设置了后者，需一并移除或留空。配置 Redis 后，模型列表也会在 Redis 中共享缓存 24 小时（键 `<prefix>:models:v1`）；上游模型变化最长约一天后才可见，可用 `redis-cli DEL` 删除该键强制刷新，详见 [Redis 会话与缓存](./doc/redis.md)。

请勿提交 `config.json`、`.env` 或 `store/`。SQLite 文件包含账号凭据和请求内容，应限制访问。

## 项目架构

HTTP 层分别处理推理 Key 和管理会话。对话协议将上游事件转换成 SSE 或聚合 JSON。Images 与工作台共用生图执行和图片转存，对话、生图和工作台共用上游请求构建、账号连接池、SSE 分帧和图片下载。

```mermaid
flowchart LR
    Client["API 客户端"] --> HTTP["HTTP 路由与鉴权"]
    Console["管理控制台"] --> HTTP
    HTTP --> Inference["推理入口"]
    HTTP --> Management["管理入口"]
    Inference --> Protocol["协议适配与统一数据模型"]
    Protocol --> Pipeline["共享推理流程"]
    Protocol --> Images["生图执行与转存"]
    Management --> Images
    Images --> Raycast
    Pipeline --> Raycast["Raycast 客户端"]
    Raycast --> Service["Raycast AI"]
    Raycast -.-> SQLite[("SQLite：账号、日志、统计")]
    Management --> SQLite
    Management --> Redis[("Redis：会话、压缩缓存、模型列表")]
    Pipeline -.-> Redis
```

## 项目结构

```text
src/
    main.rs                       程序入口与退出码
    lib.rs                        库模块声明与公开接口边界
    app/                          启动与恢复、依赖组装、后台任务、HTTP 监听与停机
    config/                       启动配置加载与校验、运行时配置
    error/                        网关错误定义、账号状态判定、错误转换与 HTTP 响应
    storage/                      共享存储基础设施(SQLite 连接、diesel 表定义、Redis 连接)
    core/                         统一请求、响应与事件类型
    protocol/                     三个对话协议与 OpenAI Images 的输入与输出适配
    raycast/                      上游请求构造、客户端、模型能力与 SSE 解码
    signature.rs                  上游请求签名
    util.rs                       标识符与时间等共享工具
    account/                      账号存储、调度、附件上传、续期与额度刷新
    geo/                          出口地区探测与缓存
    proxies/                      代理存储与 HTTP 客户端构建
    model/                        模型目录缓存、刷新与别名存储
    key/                          托管 API Key 的准入、并发与额度管理
    filter/                       内容过滤规则存储与文本替换
    server/                       HTTP 路由、中间件、推理流程与会话
        compact/                  历史压缩计划、输入用量与摘要缓存
        handlers/
            inference/            推理与模型查询接口
            management/           登录、账号、Key、代理、模型、过滤、日志、统计与图片管理
    log/                          请求日志
    statistics/                   调用统计
    vision/                       图片记录、文件存储与去重
    page/                         内置管理控制台
        views/                    各管理面板与生图工作台
        components/               共享组件
doc/                              项目文档
tests/                            接口与行为测试
config.example.json               应用配置模板
docker-compose.yml                容器部署配置
Dockerfile                        容器镜像构建
```

### 常量管理

- 配置默认值和校验边界放在 `src/config/constants.rs`，用户覆盖值仍由 `config.json` 提供。
- 固定业务策略放在所属模块的 `constants.rs`。跨模块使用时由所属模块按需导出，只有缺少单一归属的共享规则才放在全局。
- 等待、超时和缓存周期优先用 `Duration`。数值型常量在名称中注明单位，例如 `_SECS`、`_MS`、`_BYTES`。
- 算法细节、SQL 和提示词保留在对应实现或专用文件中。修改限制时同步检查错误提示、控制台和边界测试。

## 延伸文档

[架构与请求流程](./doc/architecture.md) · [架构评审与修复记录](./doc/architecture-review-2026-12-31.md) · [Redis 会话与缓存](./doc/redis.md) · [调用统计与查询接口](./doc/statistics.md)

## 开源协议

本项目采用 [MIT License](./LICENSE) 开源。

## 免责声明

**授权说明：** 下文与 [MIT License](./LICENSE) 不一致时，软件授权范围以 MIT License 为准。

在使用此项目时均被视为已经仔细阅读并完全同意以下条款：

* 此项目仅供个人学习与交流使用，严禁用于商业以及不良用途。
* 如有发现任何商业行为以及不良用途，此项目作者有权撤销使用权。
* 使用本软件所存在的风险将完全由其本人承担，此项目作者不承担任何责任。
* 此项目注明之服务条款外，其它因不当使用本软件而导致的任何意外、疏忽、合约毁坏、诽谤、版权或其他知识产权侵犯及其所造成的任何损失，本软件作者概不负责，亦不承担任何法律责任。
* 对于因不可抗力或因黑客攻击、通讯线路中断等不能控制的原因造成的服务中断或其他缺陷，导致用户不能正常使用，此项目作者不承担任何责任，但将尽力减少因此给用户造成的损失或影响。
* 本声明未涉及的问题请参见国家有关法律法规，当本声明与国家有关法律法规冲突时，以国家法律法规为准。
* 本软件相关声明版权及其修改权、更新权和最终解释权均属此项目作者所有。
