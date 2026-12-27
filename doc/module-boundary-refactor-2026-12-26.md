# 模块边界与配置归属重构方案

记录日期：2026-12-26（Asia/Shanghai）

范围：`src/` 下的模块划分、配置的定义与管理、`main.rs` 与 `server/state.rs` 的组装职责。本文基于 dev 分支上的未提交改动（配置来源从 `config.json` 迁到「环境变量 + 控制台系统设置」），行号均指该工作区状态。

文中每条结论都标注了依据类型：**〔已核实〕** 表示对照代码或依赖源码确认过；**〔建议〕** 表示尚未实施的设计。

各问题的处理状态见下面的「实施进度」。

## 决策摘要

| 编号 | 问题 | 严重度 | 处理 |
| --- | --- | --- | --- |
| A1 | 组装逻辑分散在 `main.rs` 和 `server/state.rs`，启动时的配置应用藏在 HTTP 层 | 中 | 新增 `app/` 模块集中组装 |
| A2 | `Settings` 把三种生命周期的配置放在同一个结构体里 | 中 | 拆成 `StartupConfig` 和 `RuntimeConfig` |
| A3 | `rewrite_body` 是上游请求体转换，却放在 `config.rs` | 低 | 搬到 `raycast/body_rules.rs` |
| A4 | `config.rs` 用 `pub use` 转发三个业务模块的常量，造成基础层依赖业务层 | 低 | 删除 |
| A5 | `proxies` 是「单文件 + 目录」的混合形式 | 低 | 合并为目录模块 |
| B1 | `DirectClient` 让每次取客户端多两次加锁 | 中 | 改为在发送处统一处理超时 |
| B2 | 控制台凭据缺失返回 500，签名密钥缺失返回 503 | 中 | 统一为 503 `NotConfigured` |
| B3 | 「签名密钥未设置」的判断条件在四处各写了一遍 | 低 | 收敛为 `RuntimeConfig` 上的一个方法 |
| B4 | `account` 与 `raycast` 互相依赖 | 低 | 本轮只记录，不解 |
| B5 | `raycast/title.rs` 引用 `server::compact::SUMMARY_PREFIX` | 低 | 把常量移到低层 |
| B6 | 表结构有 diesel 宏和 SQL 字符串两份定义 | 低 | 本轮只记录 |
| C1 | 仓库里有遗留的 `config.json` 和 `system.json` | 低 | 清理 |

## 实施进度

实施分支：`refactor/module-boundaries`（从 dev 的 `048ce5f` 切出，带着当时未提交的工作区改动）。改动都没有提交。

下文第 2 至 7 节记录的是**分析时**的状态，行号和目录树都指那时的工作区，不随实施更新。已经落地的部分以本节为准。

| 编号 | 问题 | 状态 |
| --- | --- | --- |
| A1 | 组装逻辑分散，启动时的配置应用藏在 HTTP 层 | 已完成 |
| A2 | `Settings` 混放不同生命周期的配置 | 已完成，切分方式与原建议不同 |
| A3 | `rewrite_body` 放在 `config.rs` | 已完成 |
| A4 | `config.rs` 的转发 | 已完成 |
| A5 | `proxies` 的形式 | 已完成，整体并入 `raycast` |
| B1 | `DirectClient` 每次取客户端加两次锁 | 已完成 |
| B2 | 「未配置」的返回码不一致 | 已完成 |
| B3 | 签名密钥的判断条件重复 | 已完成 |
| B4 | `account` 与 `raycast` 互相依赖 | 未处理，只改正了注释 |
| B5 | `raycast` 引用 `server` | 已完成 |
| B6 | 表结构有两份定义 | 未处理 |
| C1 | 遗留的 `config.json`、`system.json` | 已完成，两个文件已删除 |

### A2：`config` 的切分方式

原建议把 `Settings` 按三种生命周期拆成 `StartupConfig` 和 `RuntimeConfig`，控制台凭据归 `StartupConfig`。实施时发现控制台凭据在 `login.rs` 和 `session.rs` 里是通过运行时配置的句柄读取的，把它们归到启动配置就要为 `AppState` 另外保存一份，两个地方各有一份相同的值。

实际的切分是：

| 结构体 | 字段 | 读取方式 |
| --- | --- | --- |
| `StartupConfig` | 监听地址、SQLite 文件路径 | 只在启动时读一次 |
| `RuntimeConfig` | 控制台密码和会话密钥、全局 API Key、签名密钥、上游超时、规则替换 | 通过 `RuntimeConfigHandle` 取快照 |

`config.rs` 改成了目录模块：

| 文件 | 内容 |
| --- | --- |
| `config/mod.rs` | `from_env`：读一次环境变量，同时得到两份配置 |
| `config/startup.rs` | `StartupConfig`、`StartupValues`、环境变量解析 |
| `config/runtime.rs` | `RuntimeConfig`、`RuntimeConfigHandle` |

`config` 现在只引用 `error` 一个模块。

### A1：新增 `app` 模块

| 文件 | 职责 |
| --- | --- |
| `app/mod.rs` | `run()`：依次调用下面四步 |
| `app/bootstrap.rs` | 读环境变量、打开数据库、连接 Redis |
| `app/state.rs` | 创建 store，调用 `AppState::new` |
| `app/jobs.rs` | 两个后台任务：清理日志、刷新额度 |
| `app/serve.rs` | 绑定端口、双栈监听、退出时刷写日志 |

`main.rs` 从 207 行减到 30 行，只剩日志初始化和退出码。

只能在本 crate 内创建的几个 store（代理、系统设置、模型别名、托管 API Key）仍然在 `AppState::new` 里创建，因为契约测试在 crate 外，只能通过它拿到这几个 store。启动时应用控制台已保存配置的代码从构造函数里提了出来，成为 `state.rs` 里的 `apply_saved_settings`，文档写明了「库里有保存值时，可管理的各项完全由库里的值决定」。

启动顺序有两处变化：

- Redis 在创建 store 之前连接。配置有误时更早退出，此时还没有启动任何后台任务。
- 「恢复未完成的统计记录」失败时返回错误，不再直接 panic。

### A3、B1、B3：`raycast` 内的调整

- **`rewrite_body`** 搬到 `raycast/body_rules.rs`，从 `Settings` 的方法变成以规则列表为参数的函数。扫描算法逐字未变。
- **`DirectClient`** 不再按上游超时重建连接池。直连客户端在启动时构造一次，客户端上只固定连接超时（20 秒）；其余阶段的超时由每个请求自带，用的是当前的上游超时。账号代理的客户端仍按超时值缓存，没有改动。
- **签名密钥的判断** 收敛为 `RuntimeConfig::require_signature_secret`，四处调用同一个方法。

### B2：返回码

| 情况 | 原来 | 现在 |
| --- | --- | --- |
| 控制台密码或会话密钥未设置 | 500 | 503 `NotConfigured`，带 `x-should-retry: false` |
| 设置了密码，但 Redis 不可用 | 500 | 503 `Unavailable`，可以重试 |

`GatewayError::Config` 已经没有调用方，已删除。

### B5：`SUMMARY_PREFIX`

常量移到 `core/compact.rs`。`server/compact` 和 `raycast/title.rs` 都从 `core` 引用，`raycast` 不再引用 `server`。

### Review 发现的问题

两个 review（代码正确性、接口易用性）在实施完成后各做了一次。下面是核实后成立并已处理的发现。

**文件注册请求在直连账号上没有响应体超时（回归，已修复）。** 去掉直连客户端的读取超时之后，`upload_file` 里向 `ai/files` 注册文件的 POST 请求成了唯一一条没有任何时限的路径：`send` 只管到响应头到达，随后读取响应体没有上限。上游接受请求后如果不返回响应体，这个请求会一直挂着。这个请求原先也没有设置按请求的超时，只是靠客户端级的读取超时兜底。已给它加上总超时。

此后逐条核对了直连客户端上的 9 条请求路径。下面是第一轮核对的结果，其中「对话」和「图片生成」两行的响应体当时核对有误，第二轮 review 找到了问题，见下一节：

| 请求 | 响应头 | 响应体 |
| --- | --- | --- |
| 对话（成功） | `send` 里的总超时 | 每个数据块单独计时，首包有截止时间 |
| 对话（错误状态码） | `send` 里的总超时 | 原先没有时限，第二轮补上 |
| 图片生成 | `send` 里的总超时 | 原先没有时限，第二轮补上 |
| 标题 | 按请求的超时 | 排空响应体有单独的 5 秒上限 |
| 文件注册 | `send` 里的总超时 | 按请求的总超时（第一轮补上） |
| 文件上传 | 按请求的超时 | 同左 |
| 各类 GET | 按请求的超时 | 同左 |
| OAuth 换取令牌 | 按请求的超时 | 同左 |
| 图片生成下载 | 按请求的超时 | 同左 |

**文档与代码不符（已改正）。** `AppDeps` 和 `app/state.rs` 的说明把「哪些存储由谁创建」的规则写错了，写成了「公开类型的由调用方创建」。实际上 `AppState::new` 创建的 5 个存储里有 3 个类型是公开的，真正只能在本 crate 内创建的只有系统设置和托管 API Key 两个。同类问题还有：`config/mod.rs` 的表格把控制台密码也列成了「可在运行时更改」；`system_settings/mod.rs` 里还引用着已经不存在的 `Settings`；`RuntimeConfigHandle::update` 的说明指向了一个并不能说明问题的函数。

**测试写起来容易出错的地方（已改进）。**

- `RuntimeConfig` 现在实现了 `Default`。测试可以用 `RuntimeConfig { api_key: …, ..Default::default() }`，不必把 6 个字段全部写出来，以后给它加字段也不用逐个修改测试。这个 `Default` 是手写的，派生出来的默认值会把上游超时设成 0。
- 用结构体字面量填入的 API Key 和签名密钥，在数据库里保存过任何设置之后会被保存的值取代。这一点原来只在重构文档里说明，现在写进了 `RuntimeConfig` 的类型说明。
- `DirectClient::set` 只替换当前这一个句柄的连接池，不影响之前取走的克隆。`set` 的说明里写明了这一点。

**其他。**

- `StartupConfig::from_env` 没有调用方，已删除。`StartupValues` 只在 `config` 模块内部可见。
- Redis 连接失败时的启动错误原来写成「Redis configuration error」，会让运维人员去检查环境变量。前缀已改为「Redis error」，后面的文字本来就区分了配置无效和连接失败。
- 直连客户端的连接超时改为直接取上游超时的默认值，不再是一个恰好等于 20 的独立数字。
- 前端测试的样例数据使用了 `signature_secret` 这个键名，后端实际使用的是 `raycast_signature_secret`，已统一。

**`SettingsHandle` 已改名为 `RuntimeConfigHandle`。** Review 指出旧名字在 `Settings` 类型拆分之后已经不能准确描述它持有的内容。改名涉及 14 个源文件和测试文件，以及本节；下文各分析章节描述的是重构前的状态，其中的 `SettingsHandle` 保持原名。

### 第二轮 Review（改名之后）

改名之后又做了一轮，范围是全部未提交的改动。这一轮找到两个读取没有时限的问题，都比上面那一个严重：请求会一直挂着，而不只是缺少一个设置。

**对话请求的错误响应体没有读取时限（回归，已修复）。** 对话请求成功时响应是一个长流，所以它不能带总超时，每个数据块单独计时。但上游返回错误状态码时，读取响应体的那一步没有任何时限。上游发完响应头后如果不再发送数据，请求会一直等待。已给读取错误响应体这一步加上上游超时。超时后仍然按原来的状态码报告错误，但响应体里如果写明了等待时间，这时读不到，账号会按默认时长冷却。

**生图请求的响应流没有读取时限（回归，已修复）。** 生图用的是另一个读取循环，里面没有任何计时。上游发回一部分数据后停住时，请求会一直等待，占着一个并发名额。已改为每等待一个数据块都计时，超过上游超时就按读取失败处理。与对话流不同的是，生图不设总时长上限，因为一次生图可能持续很久。

这两个问题各有一个测试：本地上游先发回响应头和一部分内容，然后停住不关连接。修复之前，一个测试在 5 秒后仍在等待，另一个一直不结束；修复之后两个都在 1 秒左右（测试里设置的上游超时）返回。

**启动时未配置凭据，日志里没有提示（已补上，第三轮重写）。** `config.json` 原来是必填的，现在没有了。三项凭据都缺少时，网关照常启动，但所有管理接口都返回 401、所有推理请求都返回 503，日志里只有「listening」一行。

最初补上的警告只有一句话，第三轮 review 对照鉴权中间件逐种情况核对后发现，它只在三项全缺时准确。只缺控制台密码时，带全局 API Key 的请求一切正常，警告却说所有请求都被拒绝；只缺 API Key 时，推理请求返回的是 401 而不是 503。README 支持的「只开接口、不开控制台」部署方式，每次启动都会看到一条误导性的警告。

现在改为按缺少的项目分别说明：没有控制台密码且没有全局 API Key 时，说明没有任何请求能通过鉴权；没有全局 API Key 时，说明推理请求和用 API Key 访问的管理接口会被拒绝；没有签名密钥时，说明推理请求会被拒绝。各项都不缺时不打印任何内容。这条警告在端口绑定成功之后才输出，端口被占用时不会先出现一行关于运行中配置的提示。

**组装状态的职责拆在两处（结构未改，文档已更正）。** `AppState::new` 创建了 5 个存储，并用数据库里保存的设置改写配置。这是因为集成测试是独立的 crate，只能通过 `AppState::new` 得到设置和托管 API Key 这两个存储。`app` 模块的文档原先说它是唯一知道各部件如何拼装的地方，与事实不符，现已改为如实说明这个分工。要调整结构，需要先决定集成测试该如何构造状态，留待后续处理。

**字段和参数仍然叫 `settings`（已改名）。** 类型改名为 `RuntimeConfig` 和 `RuntimeConfigHandle` 之后，`AppState.settings`、`AppDeps.settings` 等字段名起初没有跟着改，与保存系统设置的存储、账号自己的设置重名。现在这些字段、参数和局部变量统一叫 `config`，共改动源码 14 个文件、测试 12 个文件。账号设置接口 `/v1/accounts/settings` 没有改。

**`system_settings` 模块已改名为 `settings`。** 上一条把运行时配置的字段改成了 `config`，保存设置的那一侧随之统一为单个词：模块目录 `src/system_settings/` 改为 `src/settings/`，测试目录同样改为 `tests/unit/settings/`；类型 `SystemSettingStore` 改为 `SettingsStore`，`AppState` 上的字段改为 `state.settings`。这样两个名字各归一侧：`config` 指当前生效的运行时配置，`settings` 指控制台保存的设置值。下文各分析章节描述的是重构前的状态，其中的 `system_settings` 保持原名。

数据库表名同样改成了 `settings`（原 `system_settings`）。没有做迁移：这个版本还没有部署过，不存在需要保留旧表名的数据库文件。日志标签同样从 `system-settings` 改成了 `settings`，共四处：保存设置成功、启动时跳过不合法的保存值、读写设置表失败、规则替换会让请求体过大。日志消息里的「system settings」也随之改成了「settings」。

接口路径 `/v1/system/list`、`/v1/system/update` 是控制台页面在用的约定，保持不变。

**环境变量的解析放在 `startup.rs` 里（部分处理）。** 一次读取环境变量会同时得到启动参数和控制台凭据，两者的解析都放在 `startup.rs` 里，而这个文件的说明是「只放监听地址和 SQLite 路径」。模块说明已改成与内容一致；把解析移到单独的文件属于结构调整，留待后续处理。

**其他已处理的小问题。**

- 启动失败时，创建状态这一步的错误原来没有前缀，现在会带上「application state error」。
- `SUMMARY_PREFIX` 已经移到 `core`，但 `server::compact` 还保留了一条转发，只有两个测试文件在用。转发已删除，测试改为直接引用 `core::compact`。
- `app::run` 给额度刷新用的客户端重复设置了代理存储，而它在创建状态时已经设置过。重复的那一步已删除。
- 四处注释还说某件事由 `main` 负责，现在是 `app` 模块，已改正。
- `app/mod.rs` 的说明写了「五个步骤」，实际列了四个，已改正。
- 「只读取一次环境变量」的测试原先不检查读取次数，读两遍也能通过。现在它会统计读取次数。

**没有采纳的建议。** 有一条建议把「Redis 未连接」和「Redis 操作失败」报告成两句不同的话。登录接口的测试明确规定这两种情况都按「暂不可用，请稍后重试」报告，这是一个已有测试守护的行为，所以没有改。

### 第三轮 Review

范围是全部未提交的改动，重点是第二轮之后新增的部分：两个读取超时的修复、启动警告和三次改名。

**读取错误响应体超时后，401 不再触发 token 续期（上一轮修复引入的回归，已修复）。** 上一轮给「读取错误响应体」加超时时，超时后直接返回了一个普通的上游错误。但账号调度只凭 `TokenInvalid` 这一种错误判断 token 已失效并去续期，所以上游返回 401、响应体又没有读完时，token 不会被续期，请求直接失败。上一轮写的注释说「401 会续期 token」，与实际行为相反。现在超时后只把错误信息换成一句说明，状态码照常参与后面的判断，401 仍然会被识别为 token 失效。为此新增了一个测试，并且确认过：把有问题的写法放回去，这个测试会失败。

**生图流测试的保险超时没有覆盖真正会卡住的那一步（已修复）。** 测试里 5 秒的保险超时只包住了「等到响应头」，而真正会卡住的是「读完整个流」。修复一旦失效，测试会一直挂到被强制结束，而不是明确失败。现在整个请求连同读流都在超时之内。

**`settings` 模块内部仍把运行时配置叫作 `settings`（上次改名遗漏，已改名）。** `settings/items.rs` 里每个配置项的 `reset`、`value`、`set` 闭包，以及几个局部变量和 `set_rule` 的参数，都把 `RuntimeConfig` 叫作 `settings`，而同一个文件里 `saved` 才是控制台保存的设置。这些名字在 `settings` 模块里最容易误导，现已全部改为 `config`，共涉及 `items.rs`、`store.rs` 和它们的测试。这个文件里仍然叫 `settings` 的只有日志标签和测试文件的路径。

**其他已处理的小问题。**

- 三条面向操作者的文字还写着「system settings」：设置表初始化失败的错误、启动时读取保存的设置失败的错误，以及读写设置表失败时返回给客户端的提示。已统一为「settings」。
- `config/startup.rs` 的环境变量表只列了 3 个变量，实际还读取 `DASHBOARD_PASSWORD` 和 `DASHBOARD_SESSION_SECRET`，已补上。
- `AppDeps.config` 的说明把「保存过的值会取代这里填入的值」写得太含糊。现在写明了条件（设置表里保存过任何值）和后果（直接填入的全局 API Key、签名密钥、上游超时、规则替换被忽略），以及对测试的影响。

**留待处理的两条。**

- 直连请求的读取期限由每个调用点自己负责。`send` 只管到响应头，之后每一次读取响应体都要调用方自己加超时，本轮已经有两处是因为漏了这一步而出的问题。更稳妥的做法是让 `send` 统一负责响应体的期限，但这需要改它的返回类型或给它加参数，会影响所有调用方，需要单独安排。
- 后台标题请求排空响应体时固定等待 5 秒，不随控制台设置的上游超时变化。这是重构前就有的行为，只影响日志里是否记录标题请求的响应内容，不影响请求本身。

### 验证结果

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all -- --check` | 通过 |
| `cargo clippy --locked --all-targets -- -D warnings` | 通过 |
| `cargo doc --no-deps` | 通过，0 警告 |
| Rust 库单元测试 | 320 通过，0 失败，2 忽略 |
| Rust 集成测试（13 个文件） | 161 通过，0 失败，1 忽略 |
| 前端测试（`tests/*.test.cjs`） | 38 通过，0 失败 |
| 需要 Redis 的 3 个测试 | **没有运行**，本机没有安装 `redis-server` |

库单元测试比改动前多 16 个，是这次新增的测试。集成测试和前端测试的数量与改动前一致。

`dashboard_contract.rs` 里两个登录测试的期望状态码从 500 改成了 503，对应 B2 的改动。

没有在真实的上游连接下运行过网关。


---

## 1. 本次改动的范围

配置来源从 `config.json` 改为「环境变量 + 控制台动态设置」，涉及 42 个文件，新增 1517 行、删除 304 行。〔已核实〕

### 1.1 改了什么

| 改动 | 位置 |
| --- | --- |
| `Settings::from_path` 改为 `Settings::from_env`，环境变量只剩 `DASHBOARD_PASSWORD`、`DASHBOARD_SESSION_SECRET`、`HOST`、`PORT`、`ACCOUNTS_DB` | [src/config.rs](../src/config.rs) |
| 新增 `system_settings` 域：全局 API Key、签名密钥、上游超时三项固定配置，加一组可增删的「规则替换」，存 SQLite | [src/system_settings/](../src/system_settings/) |
| `Arc<Settings>` 改为 `Arc<SettingsHandle>`，读方每次 `settings.get()` 取快照 | 全局 |
| `RaycastClient` 新增 `DirectClient`，上游超时变化后重建连接池 | [src/raycast/client.rs](../src/raycast/client.rs) |
| 新增 `GatewayError::NotConfigured`（503） | [src/error.rs](../src/error.rs) |
| 控制台新增「系统设置」页 | [src/page/views/system.js](../src/page/views/system.js) |

### 1.2 设计得好的部分

`system_settings/items.rs` 的配置项登记表是这次改动里最值得保留的设计。每个配置项自带 `reset`（恢复默认值）、`value`（读取当前值）、`set`（校验并写入），存储和接口代码都与具体配置项无关。新增一个可管理的配置项只需要在 `ITEMS` 里加一条。〔已核实〕

本文的所有建议都不改动这个登记表。

---

## 2. 当前模块结构

### 2.1 目录树

```
src/
├── main.rs                          程序入口：读配置、建 store、连 Redis、监听
├── lib.rs                           模块声明
│
├── server/                          HTTP 层
│   ├── mod.rs                       路由表
│   ├── state.rs                     AppState：依赖汇总 + 模型缓存 + 部分组装
│   ├── pipeline.rs                  推理主流程
│   ├── session.rs                   控制台会话
│   ├── health.rs                    上游健康度
│   ├── image_generation.rs          生图执行
│   ├── page.rs                      控制台静态文件
│   ├── compact/                     auto-compact（mod.rs、cache.rs、plan.rs）
│   ├── middleware/                  auth、request_logging、response_format
│   └── handlers/
│       ├── health.rs
│       ├── inference/               chat、messages、responses、images、models
│       └── management/              accounts、proxies、api_keys、models、logs、
│                                    statistics、vision、imagegen、system、login
│
├── account/                         Raycast 账号池
│   ├── mod.rs
│   ├── store.rs                     账号表
│   ├── wire.rs
│   ├── dispatcher.rs                选号、冷却、轮换
│   ├── quota_refresh.rs             额度刷新
│   ├── token_renewal.rs             token 续期
│   ├── file_cache.rs                文件 ID 缓存
│   └── service.rs
│
├── key/                             托管 API Key（mod.rs、store.rs、wire.rs）
├── model/                           模型别名（mod.rs、store.rs）
├── statistics/                      用量统计（mod.rs、store.rs、attempt.rs、context.rs、wire.rs）
├── log/                             请求日志（mod.rs、store.rs、queue.rs、context.rs、format.rs、trace.rs、wire.rs）
├── vision/                          识图记录（mod.rs、store.rs、wire.rs）
├── system_settings/                 控制台动态配置（mod.rs、items.rs、store.rs、wire.rs）
│
├── proxies.rs                       Transport 枚举、HTTP 客户端构造   ← 与下面的目录同级
├── proxies/
│   └── store.rs                     代理表 + 测速
│
├── raycast/                         Raycast 上游协议
│   ├── mod.rs
│   ├── endpoints.rs                 URL 和 User-Agent 常量
│   ├── client.rs                    签名、发送、代理选择
│   ├── transport.rs                 重试与直连回退
│   ├── builder.rs                   请求体构造入口
│   ├── builder/                     messages、replay、request、tools
│   ├── parser.rs                    SSE 解析
│   ├── stream.rs                    流转换
│   ├── peek.rs                      首个 payload 探测
│   ├── sse.rs                       SSE 字节解码
│   ├── title.rs                     标题请求
│   ├── capabilities.rs              模型能力
│   ├── wire.rs                      上游数据结构
│   ├── generation.rs                图片生成流
│   └── image.rs                     图片下载
│
├── protocol/                        客户端协议适配（chat_completions、messages、responses、images、validate.rs）
├── core/                            协议无关的统一消息模型
│
├── config.rs                        配置                      ← 单文件
├── geo.rs                           出口地区探测              ← 单文件
├── signature.rs                     签名计算                  ← 单文件
├── error.rs                         统一错误
├── util.rs                          工具函数
│
├── storage/                         db.rs、schema.rs、redis_store.rs
│
└── page/                            控制台前端（index.html、views.js、views/、components/）
```

### 2.2 模块依赖关系

下表由脚本扫描 `crate::模块名` 引用得到，括号里是引用它的文件数。〔已核实〕

| 模块 | 依赖的业务模块 |
| --- | --- |
| `server` | `account`(3)、`config`(2)、`key`(9)、`log`(5)、`model`(3)、`protocol`(7)、`proxies`(3)、`raycast`(10)、`statistics`(6)、`system_settings`(2)、`vision`(3) |
| `account` | `raycast`(5)、`proxies`(1)、`geo`(1)、`log`(1)、`statistics`(1)、`vision`(1) |
| `raycast` | `core`(12)、`account`(1)、`config`(1)、`proxies`(1)、`statistics`(5)、`log`(4)、`geo`(1)、`vision`(1)、`server`(1) |
| `statistics` | `key`(3)、`geo`(3)、`log`(1) |
| `key` | `config`(1) |
| `system_settings` | `config`(2) |
| `proxies` | `raycast`(1) |
| `config` | `account`(1)、`proxies`(1)、`raycast`(1) |
| `protocol` | 只有 `core` 和 `error` |
| `core` | 只有 `error` 和 `util` |

理想的依赖方向是 `server → 业务域 → raycast → core → 基础设施`。不符合这个方向的边有六条：

1. `config → account / proxies / raycast`
2. `proxies → raycast`
3. `raycast → account`
4. `raycast → server`
5. `key → config`
6. `account ↔ raycast` 互为依赖

---

## 3. 问题一：配置的定义和管理分在两个模块

### 3.1 现象

`Settings` 结构体有 10 个字段，分属三种生命周期，却放在同一个结构体里。〔已核实〕

| 字段 | 生命周期 | 读取方 |
| --- | --- | --- |
| `bind_addr`、`bind_addr_dual`、`accounts_db` | 进程启动后不变 | 只有 `main.rs` |
| `dashboard_password`、`dashboard_session_secret` | 进程启动后不变 | `login.rs`、`session.rs` |
| `api_key`、`raycast_signature_secret`、`upstream_timeout_secs`、`body_rules` | 控制台可热更新 | 20 多处 |

后四项的规则分散在两个目录：

| 规则 | 所在位置 |
| --- | --- |
| 默认值 20 秒 | [config.rs:113](../src/config.rs#L113) `DEFAULT_UPSTREAM_TIMEOUT_SECS` |
| 写入启动配置 | [config.rs:211](../src/config.rs#L211) |
| 恢复默认值、校验大于零 | [items.rs:133-141](../src/system_settings/items.rs#L133-L141) |
| API Key 的格式校验 | [items.rs:170-176](../src/system_settings/items.rs#L170-L176) |
| API Key 字段的使用说明（文字） | [config.rs:88-92](../src/config.rs#L88-L92) |
| 规则替换的执行 | [config.rs:141-158](../src/config.rs#L141-L158) 及 `rewrite_json_strings` |

新增一个可热更新的配置项，要同时改 `config.rs`（加字段）和 `system_settings/items.rs`（加登记）。

### 3.2 `rewrite_body` 放错了位置

`rewrite_body` 和 `rewrite_json_strings` 负责在发往 Raycast 之前替换请求体里的字符串，约占 `config.rs` 的 100 行。它依赖 `serde_json`，包含 JSON 扫描算法和增长上限，是上游协议的转换逻辑。`config.rs` 应该只保存规则数据，不负责执行。〔已核实〕

### 3.3 `config.rs` 的三个转发

[config.rs:23-25](../src/config.rs#L23-L25)：

```rust
pub use crate::account::dispatcher::{DEFAULT_COOLDOWN_SECS, MAX_COOLDOWN_SECS, MIN_COOLDOWN_SECS};
pub use crate::proxies::UPSTREAM_POOL_IDLE_TIMEOUT;
pub use crate::raycast::endpoints::*;
```

注释写的是「供现有的库调用方使用」。在 `src/` 和 `tests/` 里搜索，没有任何地方通过 `config::` 这条路径使用这些名字。〔已核实〕

这三行让 `config` 依赖 `account`、`proxies`、`raycast` 三个模块。

### 3.4 建议

**〔建议〕** 按生命周期拆分，`config` 改为目录模块：

| 文件 | 内容 |
| --- | --- |
| `config/mod.rs` | 模块说明和对外类型 |
| `config/startup.rs` | `StartupConfig`：`bind_addr`、`bind_addr_dual`、`accounts_db`、`dashboard_password`、`dashboard_session_secret` |
| `config/env.rs` | `from_env` 和跨项校验（现有逻辑搬过来） |
| `config/runtime.rs` | `RuntimeConfig`：`api_key`、`raycast_signature_secret`、`upstream_timeout_secs`、`body_rules` |
| `config/handle.rs` | `SettingsHandle`，内部保存 `RuntimeConfig` |

`rewrite_body` 搬到 `raycast/body_rules.rs`。

拆分后 `system_settings/items.rs` 的签名从 `&mut Settings` 变为 `&mut RuntimeConfig`，登记表的结构不变。

**影响面**：约 8 个测试文件直接构造 `Settings` 字面量，拆分后需要同步修改。

---

## 4. 问题二：组装职责不清

### 4.1 `main.rs` 做了九件事

`run()` 函数共 95 行，依次是：〔已核实〕

1. 读取环境变量
2. 打开 SQLite
3. 根据 `accounts_db` 的父目录拼出 `vision/` 路径
4. 启动每小时清理日志的后台任务
5. 创建 `RaycastClient`
6. 连接 Redis，并校验「设置了控制台密码就必须有 Redis」
7. 创建出口地区解析器
8. 调用 `AppState::new`
9. 绑定端口、双栈监听、等待退出信号

其中三处边界有问题。

**业务规则写进了入口文件。** [main.rs:36-41](../src/main.rs#L36-L41) 知道 vision 的图片要放在数据库同级的 `vision/` 目录。这是 vision 域的规则。

**store 的创建位置没有规律。** 〔已核实〕

| 在 `main.rs` 创建 | 在 `AppState::new` 创建 |
| --- | --- |
| `AccountStore` | `ProxyStore` |
| `StatisticsStore` | `SystemSettingStore` |
| `RequestLogStore` | `ApiKeyStore` |
| `VisionStore` | `ModelAliasStore` |
| | `FileIdCache` |

`AppDeps` 的注释写的是「各 store 由调用方(main)持有同一个 Db 创建」，实际只做了一半。

**启动时的配置应用藏在 HTTP 层。** [state.rs:110-112](../src/server/state.rs#L110-L112)：

```rust
if !overrides.is_empty() {
    settings.replace(system_settings::apply_saved(&settings.get(), &overrides));
}
```

这是把数据库里保存的配置应用到运行时的启动步骤。它放在 `AppState` 的构造函数里，结果是：

- 行为取决于「数据库里是否有保存的值」。测试用结构体字面量填入的 API Key，在控制台保存过任何设置之后会被数据库里的值覆盖。
- `AppState::new` 既是组装函数，又会修改传入的配置。

### 4.2 `AppState` 同时承担模型缓存

[state.rs](../src/server/state.rs) 共 311 行，其中约 110 行是模型列表的两级缓存（进程内 + Redis）。缓存逻辑和依赖汇总放在同一个结构体里。

### 4.3 建议

**〔建议〕** 新增 `app/` 模块作为唯一的组装位置：

| 文件 | 职责 |
| --- | --- |
| `app/mod.rs` | `run()`：依次调用 bootstrap、build、serve |
| `app/bootstrap.rs` | 读取环境变量、打开数据库、连接 Redis、跨项校验，返回 `Bootstrap` |
| `app/jobs.rs` | 后台任务：清理日志、刷新额度 |
| `app/serve.rs` | 绑定端口、双栈监听、优雅退出 |

`main.rs` 只剩 tracing 初始化、调用 `app::run()`、根据结果设置退出码，约 25 行。

所有 store 都在 `app` 里创建，再传给 `AppState::new`。`AppState::new` 变成纯组装，不创建 store、不修改配置。启动时应用已保存配置的步骤也移到 `app` 里。

---

## 5. 问题三：性能与正确性

### 5.1 `DirectClient` 的加锁

**现象。** [client.rs:78-89](../src/raycast/client.rs#L78-L89) 每次取客户端要执行：

1. `settings.get()`：读锁、克隆 `Arc`
2. `pool.read()`：第二把读锁

每次上游请求至少调用一次，代理账号还会为直连回退再取一次。〔已核实〕

**这个结构存在的原因。** reqwest 的 `connect_timeout` 和 `read_timeout` 在构建客户端时固定。上游超时可以在控制台修改，所以要按新的超时重建客户端。

**reqwest 实际支持什么。**〔已核实，reqwest 0.12.28 源码〕

| 接口 | 作用 | 能否按请求设置 |
| --- | --- | --- |
| `ClientBuilder::connect_timeout` | 连接阶段超时 | 不能 |
| `ClientBuilder::read_timeout` | 每次读操作的超时 | 不能 |
| `ClientBuilder::timeout` | 整个请求的总超时 | 能，`RequestBuilder::timeout` 覆盖 |

现有代码在构建客户端时把三者设成同一个值，同时大部分请求又用 `tokio::time::timeout` 或 `.timeout()` 在外面包了一层。

**两种改法。**〔建议〕

| 方案 | 做法 | 取舍 |
| --- | --- | --- |
| 甲 | `connect_timeout` 固定为一个保守值（例如 10 秒），`read_timeout` 不设，总超时按请求设置 | 彻底删除 `DirectClient` 和它的锁；连接阶段的上限不再随控制台设置变化 |
| 乙 | 保留 `DirectClient`，去掉每次的 `settings.get()` | 改动小；连接池重建的机制保留 |

推荐方案甲。连接超时的意义是避免卡在建立连接上，它和「响应头等待时间」本来就不是同一个概念。

### 5.2 「未配置」的返回码不一致

同样是「控制台还没有配置」，三处返回的结果不同。〔已核实〕

| 情况 | 位置 | 返回 |
| --- | --- | --- |
| 签名密钥未设置 | [auth.rs:84](../src/server/middleware/auth.rs#L84)、[client.rs:216](../src/raycast/client.rs#L216) | 503 `NotConfigured` |
| 控制台密码未设置 | [login.rs:39](../src/server/handlers/management/login.rs#L39) | 500 `Config` |
| 控制台密码或会话密钥未设置 | [session.rs:26](../src/server/session.rs#L26) | 500 `Config` |
| 配置了密码但 Redis 不可用 | [session.rs:80](../src/server/session.rs#L80) | 500 `Config` |

前两行是同一类状态，返回码却不同。500 表示服务器内部错误，客户端会认为是故障；这里实际是「尚未完成配置」。

**〔建议〕** 三处 `GatewayError::Config` 改为 `NotConfigured`。

### 5.3 「签名密钥未设置」的重复判断

四处判断同一件事，都是各自写一遍 `.raycast_signature_secret.is_empty()`：〔已核实〕

| 位置 | 是否经过 `send()` | 作用 |
| --- | --- | --- |
| [transport.rs:33](../src/raycast/transport.rs#L33) `send()` | 是，它就是入口 | 推理、文件上传、模型列表等上游请求 |
| [auth.rs:84](../src/server/middleware/auth.rs#L84) | 否 | 推理请求在选号前拒绝，避免轮换账号 |
| [transport.rs:168](../src/raycast/transport.rs#L168) `refresh_oauth()` | 否，直接调用 `http.execute` | OAuth 续期 |
| [client.rs:416](../src/raycast/client.rs#L416) `send_title_background()` | 否，直接调用 `client.execute` | 后台标题请求 |

四处都有必要：后三处不经过 `send()`，去掉任何一处都会让未配置签名密钥时的请求发到上游。问题只在判断条件重复了四遍。

**〔建议〕** 在 `RuntimeConfig` 上提供一个「是否已配置签名密钥」的方法，以及一个返回 `NotConfigured` 错误的方法。四处改为调用同一个方法，位置不变。

---

## 6. 问题四：其他依赖方向问题

### 6.1 `account` 与 `raycast` 互相依赖

- `account/dispatcher.rs` 使用 `raycast` 的客户端、流类型（5 个文件）。
- `raycast/client.rs:158` 的 `for_account()` 接收 `account::store::AccountRow` 来决定走直连还是代理。〔已核实〕

[account/mod.rs](../src/account/mod.rs) 的注释写的是「依赖方向 `server -> account -> raycast`」，与实际不符。

**〔建议〕** 本轮不处理。解开它需要把 `for_account` 的参数从 `AccountRow` 改成一个只含 `proxy` 和 `proxy_fallback_direct` 的小结构，调度器的测试要跟着改。先改正注释。

### 6.2 `proxies` 的形式和依赖

- 目录形式是 `proxies.rs` 加 `proxies/store.rs`，与其他业务域不一致。
- `proxies/store.rs` 有三处使用 `raycast::endpoints` 的常量。〔已核实〕
- `proxies.rs` 里的 `Transport` 枚举描述的是 Raycast 客户端的两条出站管道。

**〔建议〕** 把 `proxies.rs` 的内容移到 `proxies/mod.rs`，改成标准的目录模块。`proxies` 对 `raycast::endpoints` 的依赖保留。

是否把 `proxies` 整体并入 `raycast`，取决于是否会接入第二个上游。没有这个计划时，并入更简单。

### 6.3 `raycast` 引用 `server`

[raycast/title.rs:43](../src/raycast/title.rs#L43) 使用 `crate::server::compact::SUMMARY_PREFIX` 来识别压缩摘要。〔已核实〕

这是上游协议层引用 HTTP 层。

**〔建议〕** `SUMMARY_PREFIX` 和 `SUMMARIZATION_PROMPT` 移到 `core`，`server/compact` 和 `raycast/title.rs` 都从 `core` 引用。

### 6.4 `key` 依赖 `config`

本次改动让 `ApiKeyStore::create` 接收 `&SettingsHandle`，目的是在持有数据库锁时读取全局 API Key。〔已核实〕

**〔建议〕** 改为接收 `&RuntimeConfig` 的快照。调用方在加锁前取快照传入，`key` 不再依赖 `config` 的句柄类型。

### 6.5 表结构有两份定义

`storage/schema.rs` 用 diesel 的 `table!` 宏定义表，每个 store 又各自保存一份 `CREATE TABLE` 的 SQL 字符串。`system_settings` 沿用了这个做法。〔已核实〕

**〔建议〕** 本轮不处理。这是仓库既有约定，改动涉及全部 8 个 store。

---

## 7. 遗留文件

| 文件 | 状态 | 说明 |
| --- | --- | --- |
| `config.json` | 在 `.gitignore` 里，不会被提交 | 已不再读取，内容是旧密钥。`.dockerignore` 里对应的一行已删除，本地构建镜像时会进入构建上下文的 builder 阶段，不进入运行阶段镜像 |
| `system.json` | 未被忽略，未提交 | 系统设置页的接口草稿，其中 `signature_secret` 这个键名与最终实现（`raycast_signature_secret`）不同 |

**〔建议〕** 删除 `config.json`；`system.json` 移出仓库目录或加入 `.gitignore`。删除前请确认里面没有需要保留的内容。

---

## 8. 目标结构

```
src/
├── main.rs                          tracing 初始化 + app::run() + 退出码
├── lib.rs
│
├── app/                             【新增】组装
│   ├── mod.rs                       run()
│   ├── bootstrap.rs                 读环境变量、开数据库、连 Redis、校验
│   ├── jobs.rs                      后台任务
│   └── serve.rs                     监听与退出
│
├── server/                          【精简】state.rs 只保留依赖汇总和模型缓存
│   ├── mod.rs
│   ├── state.rs
│   ├── pipeline.rs
│   ├── session.rs
│   ├── health.rs
│   ├── image_generation.rs
│   ├── page.rs
│   ├── compact/                     SUMMARY_PREFIX 移到 core 之后，从 core 引用
│   ├── middleware/
│   └── handlers/
│       ├── inference/
│       └── management/
│
├── account/                         【不变】
├── key/                             【小改】create() 接收 RuntimeConfig 快照
├── model/                           【不变】
├── statistics/                      【不变】
├── log/                             【不变】
├── vision/                          【不变】
├── system_settings/                 【小改】引用 RuntimeConfig
│
├── proxies/                         【合并】proxies.rs 的内容移入 mod.rs
│   ├── mod.rs                       Transport、HTTP 客户端构造
│   └── store.rs
│
├── raycast/                         【小改】
│   ├── mod.rs
│   ├── endpoints.rs
│   ├── body_rules.rs                【新增】rewrite_body，从 config.rs 搬来
│   ├── client.rs                    去掉 DirectClient
│   ├── transport.rs
│   ├── builder.rs
│   ├── builder/
│   ├── parser.rs
│   ├── stream.rs
│   ├── peek.rs
│   ├── sse.rs
│   ├── title.rs                     改为引用 core::SUMMARY_PREFIX
│   ├── capabilities.rs
│   ├── wire.rs
│   ├── generation.rs
│   └── image.rs
│
├── protocol/                        【不变】
├── core/                            【小改】新增 SUMMARY_PREFIX、SUMMARIZATION_PROMPT
│
├── config/                          【拆分】由 config.rs 改为目录模块
│   ├── mod.rs
│   ├── startup.rs                   StartupConfig
│   ├── env.rs                       from_env
│   ├── runtime.rs                   RuntimeConfig
│   └── handle.rs                    SettingsHandle
│
├── geo.rs                           【不变】
├── signature.rs                     【不变】
├── error.rs                         【不变】
├── util.rs                          【不变】
├── storage/                         【不变】
└── page/                            【不变】
```

**每个模块改动的原因**

| 模块 | 动作 | 对应问题 |
| --- | --- | --- |
| `app` | 新增 | 组装分散（第 4 节） |
| `config` | 拆分 | 三种生命周期混在一起（第 3 节） |
| `raycast` | 新增 `body_rules.rs`；去掉 `DirectClient` | `rewrite_body` 位置（3.2）；加锁（5.1） |
| `raycast`、`core` | `SUMMARY_PREFIX` 下移 | 反向依赖（6.3） |
| `proxies` | 合并为目录模块 | 目录形式（6.2） |
| `key` | 改 `create()` 的参数 | 对 `config` 的依赖（6.4） |
| `server` | `state.rs` 去掉组装和模型缓存以外的职责 | 组装分散（第 4 节） |
| `error` | `Config` 的三处改为 `NotConfigured` | 返回码（5.2） |
| `config`、`server`、`raycast` | 四处签名密钥判断调用同一个方法 | 重复判断（5.3） |

**改动后的依赖方向**

| 边 | 现在 | 改动后 |
| --- | --- | --- |
| `config → account / proxies / raycast` | 有 | 删除 |
| `key → config` | 依赖 `SettingsHandle` | 只依赖 `RuntimeConfig` 数据类型 |
| `raycast → server` | 有 | 删除 |
| `server → system_settings`（启动时应用配置） | 有 | 移到 `app` |
| `account ↔ raycast` | 互相依赖 | 本轮保留 |
| `proxies → raycast` | 有 | 本轮保留 |

---

## 9. 实施顺序

每一步可以独立提交。前四步改动小、风险低。

| 步骤 | 内容 | 涉及文件数 | 验证方式 |
| --- | --- | --- | --- |
| 1 | 清理 `config.json`、`system.json` | 2 | 无需测试 |
| 2 | 三处 `GatewayError::Config` 改为 `NotConfigured` | 2 | `tests/error_mapping.rs` |
| 3 | 签名密钥判断收敛为一个方法 | 4 | `tests/unit/server/middleware/auth.rs`、`tests/unit/raycast/transport.rs` |
| 4 | 删除 `config.rs` 的三个 `pub use` | 1 | 编译通过 |
| 5 | `SUMMARY_PREFIX` 移到 `core` | 4 | `tests/unit/server/compact/` |
| 6 | 合并 `proxies` 目录 | 3 | `tests/unit/proxies/store.rs` |
| 7 | 拆分 `config`，搬移 `rewrite_body` | 约 15，其中测试约 8 | `tests/unit/config.rs`、`tests/unit/system_settings/` |
| 8 | 新增 `app/`，精简 `main.rs` 和 `state.rs` | 约 6 | `tests/support/state.rs` 相关的全部测试 |
| 9 | 去掉 `DirectClient` | 约 4 | `tests/unit/raycast/client.rs`、`tests/unit/raycast/transport.rs` |

第 9 步触及每个上游请求的发送路径，需要在真实的上游连接下确认超时行为，尤其是流式响应的空闲超时。

---

## 10. 验证范围

第 2 至 7 节的结论来自阅读代码、脚本统计模块引用和查阅 reqwest 0.12.28 的源码，分析阶段没有修改文件，也没有运行测试。已经实施的部分及其测试结果见「实施进度」。

第 5.1 节的加锁开销是按代码路径推算的，没有做基准测量。`DirectClient` 的锁已经去掉，但没有测量改动前后的延迟。
