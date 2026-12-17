# 生图工作台参考图(图生图)— 落地文档

日期:2026-12-17。基线:`dev` 的 `5566106`。
逆向依据:Raycast Windows 2.17.1.0 真机抓包 `charles/识图+生图.chlz`(66 个
HTTP 会话,2026-12-17 14:11–14:20,Proxyman `.chlz` 格式,解包对照目录
`charles/识图+生图-extracted/`)。

## 1. 需求与分析

### 1.1 触发

用真实客户端测试"识图 + 生图"场景:发一张图片让 AI 换背景,流程没走完。
两个疑点:① 工作台 `endpointLabels` 与上游远端图片工具未对齐;② 带图消息
丢失,模型只看到纯文本。顺带需求:把工作台从纯文生图扩成图生图。

### 1.2 抓包时间线(会话编号 = 解包文件序号)

| # | 时间 | 请求 | 关键内容 |
| --- | --- | --- | --- |
| 0–1 | 14:11:43 | GET `/ai/credits`、`/pricing` | 会话初始化 |
| 2 | 14:11:49 | POST `/api/v1/ai/files` | 注册上传:`chat_id=c5160f49…`,blob 996548B PNG,md5-base64 checksum → 返回 `signed_id` + 预签名 S3 URL |
| 3 | 14:11:50 | PUT S3 accelerate | **卡死**:`RECEIVING_REQUEST_BODY`,只发出 64739/996548 字节后停住 |
| 4 | 14:12:20 | POST `/ai/chat_completions` | `gpt-6.2-sol`;**messages 无 attachments 字段**;模型回复"请上传原图…" |
| 5 | 14:12:20 | POST `/ai/chat_completions` | `gpt-6-luna`,即 `ai_chat_title` 标题请求 |
| 11–12 | 14:13:21 | DELETE `/ai/files` | 清理废弃 chat 的残留上传(`{"chat_ids":[…]}`) |
| 13/14、17/18 | 14:14 | 重试两轮 | 全新 chat_id 重新注册 + S3 PUT,同样卡死 |
| 20 | 14:15:11 | POST `/ai/chat_completions` | 3 条消息(带助手历史)重试;**仍无 attachments**;模型:"我这边还没收到原图" |
| 26 | 14:15:35 | PUT S3 accelerate | body 花了 294 秒发完(`RECEIVED_REQUEST_BODY`),响应始终未回(抓包 14:20:30 结束) |

### 1.3 抓包结论

1. **完整流程四步**(与 [multimodal-images-2026-11-21.md](multimodal-images-2026-11-21.md) 的逆向结论一致,抓包补齐了真实顺序):
   ① `POST /ai/files` 注册(ActiveStorage 约定:md5-base64 checksum)→ ②
   预签名 PUT 到 `raycast-ai-attachments.s3-accelerate.amazonaws.com`(无
   签名头,auth 全在 query)→ ③ `chat_completions` 用户消息
   `content.attachments` 引用 fileId → ④ 模型选 remote_tool 生图,上游服务端执行。
2. **本次失败点在 ②(S3 PUT 网络问题),不在工具选取**:PUT 失败后客户端
   照发 chat_completions,但消息里剥掉了 attachments —— 模型只看到纯文本,
   自然要求"上传原图"。生图工具从未轮到上场。
3. **客户端的降级行为**:上传失败 → 剥 attachments 字段、请求照发、换全新
   chat_id 重试、旧 chat 的注册文件 DELETE 清理。与网关 chat 附件的既有
   降级策略一致(dispatcher 静默剥图 + 占位文本)。
4. **`flux-kontext` 存在于真实客户端的 remote_tool 全集**(见 §2.1),网关
   表里缺失 —— 问题 1 实锤。

## 2. 上游协议(抓包实录)

### 2.1 remote_tool 全集(抓包 20-req.json 原文)

```
dalle, gpt_image, nano_banana, nano_banana_lite,
web_search, search_images, flux, flux-kontext, stable_diffusion
```

`flux-kontext` 是图像编辑模型(Flux Kontext),"换背景"这类带参考图的请求
大概率命中它;此前网关 `IMAGE_TOOLS` 只有 6 个成员,缺它导致:
tool_call 解析认不出([parser.rs](../src/raycast/parser.rs) 的
`image_arguments` 按 `IMAGE_TOOLS` 匹配)、`pin_image_tool` 钉不住(不在表内
fail-open)、工作台下拉选不了。

### 2.2 上传注册体(抓包 2-req/2-res 原文)

```jsonc
// POST /api/v1/ai/files 请求体
{"chat_id":"c5160f49-…","blob":{"filename":"fb37be0d-….png",
 "byte_size":996548,"content_type":"image/png","checksum":"xpQm5XNMJ7LBqU0TUS8dmQ=="}}

// 响应(节选)
{"id":"71131c0e-…","signed_id":"eyJ…","attachable_sgid":"eyJ…",
 "direct_upload":{"url":"https://raycast-ai-attachments.s3-accelerate.amazonaws.com/<key>?X-Amz-…",
 "headers":{"Content-Type":"image/png","Content-MD5":"…","Content-Disposition":"…"}}}
```

### 2.3 消息侧引用形状

抓包中**没有任何一条 chat_completions 带非空 `attachments`**(上传全失败)。
所以"引用"的 wire 形状仍以 bundle 逆向为准(zod schema `OTt`:
`{id, type: z('file'), displayName?, contentType?, imageSize?}`,即
`type:"file"`),本次抓包**未能补上这一格的实证** —— 列入 §7 遗留。

## 3. 网关现状(改动前)

| 层 | 文件 | 改动前现状 |
| --- | --- | --- |
| 生图输入 | `src/core/image.rs` | `ImagePrompt { model, prompt }` 纯文本 |
| 工作台协议入口 | `src/server/handlers/management/imagegen.rs` | `RunParams` 无图片字段 |
| 生图流 | `src/server/image_generation.rs` | `build_chat_request` 后直接序列化发送,无上传环节;`pending_uploads` 机制对 chat 侧专用 |
| 上传链路 | `src/account/dispatcher.rs` | `upload_attachments` 完整可用(chat 附件:下载 → 格式校验 → fileId 缓存 → `upload_file`),但私有且与 vision 记录耦合在 CallContext 上 |
| 前端 | `src/page/views/imagegen.js` | 纯文生图,无上传控件 |
| 工具表 | `src/raycast/builder/tools.rs` | `IMAGE_TOOLS` 6 成员,缺 `flux-kontext` |

关键判断:**零件全在,缺的是接线**。chat 附件的注册/PUT/缓存/ACL 绑定已经
在 dispatcher 落地多年;生图流绕过了这段。

## 4. 实现方案

### 4.1 设计原则

- **复用而非复制**:上传走 `ai/files` 注册 + 预签名 PUT + fileId 缓存的
  同一套代码路径(新 `dispatcher::upload_image`),wire 形状复用
  `RaycastAttachment`,回放机制复用 `pending_uploads`。
- **上传时机与 chat 侧同序**:账号选定之后(文件 ACL 绑定账号)、body 序
  列化之前。
- **降级策略与 chat 侧相反**:chat 附件失败静默剥图(丢图不丢任务);生图
  参考图失败按账号重试、全部失败才报错 —— 带图重绘丢图等于丢任务。

### 4.2 请求路径

```
浏览器 imagegen.js
  └─ POST /v1/images/workbench/generations {endpoint, prompt, images?: [dataURL…], model?, account?, effort?}
       └─ imagegen.rs: 逐张 resolve_data_url 解码(坏 URL → 400 前置拒绝)
            └─ ImagePrompt { model, prompt, reference_images: Vec<Attachment> }
                 └─ image_generation.rs::generate: 参考图挂 canonical user 消息
                    → build_chat_request 自动进入 pending_uploads
                     └─ (流内,选号后) dispatcher::upload_image 逐张上传
                        → RaycastAttachment::image(id) 回填 wire 消息
                         └─ serde 序列化 → chat_completions(SSE 生图事件流不变)
```

### 4.3 改动清单

| 位置 | 改动 |
| --- | --- |
| `src/raycast/builder/tools.rs` | `IMAGE_TOOLS` 6→7,加 `"flux-kontext"`(紧跟 `flux`,对齐抓包声明顺序);自动获得解析/pin/注入三处能力 |
| `src/core/image.rs` | `ImagePrompt` 加 `reference_images: Vec<Attachment>`;Images 协议入口恒空表(不破坏 OpenAI Images 形状) |
| `src/account/dispatcher.rs` | 新 `upload_image(client, account, device_id, thread_id, image_formats, attachment, vision)`:远程 URL 按账号出口下载 → 格式校验 → fileId 缓存(命中零上传)→ `upload_file`;`vision` 为 `Some` 时按识图落盘 |
| `src/server/image_generation.rs` | `generate()`:参考图挂 canonical 消息;流内选号后逐张 `upload_image`,fileId 按 `message_index` 回填 `RaycastAttachment`;上传失败 `continue 'accounts'` |
| `src/server/handlers/management/imagegen.rs` | `RunParams.images: Vec<String>`(data URL 数组,`deny_unknown_fields` 不破坏旧客户端);解码失败 400 |
| `src/page/views/imagegen.js` | 参考图选择行:`multiple` 多选 + 逐张缩略预览 + 独立 × 移除;上限 10 张(`MAX_REFERENCE_COUNT`)、单张 5MB(`MAX_REFERENCE_BYTES`)、按上游白名单限制 PNG/JPEG/WebP/GIF;超限拒绝已选项不动;请求体 `images: [...]`,无图时不带字段 |
| 测试 | Rust:`workbench_uploads_reference_images_and_references_them_on_the_wire`(两张图端到端:注册 1 次含缓存命中、wire 2 引用、vision 2 行)+ 坏 URL 前置 400;fixture 加 `/register`/`/put` mock 与 `files_url` 覆盖。前端:多图进请求体、删单张保序、超大/非图片/超张数拒绝、无图不带字段 |

### 4.4 关键取舍

| 决策 | 理由 |
| --- | --- |
| `images` 复数数组而非单 `image` | 底层管道本来就是 `Vec`,多张零边际成本;用户需求明确含"多图融合"场景 |
| 前端 10 张上限、单张 5MB;路由不设请求体上限 | 与推理路由(`1aa93cd`)对齐,工作台路由同样 `DefaultBodyLimit::disable()` 且日志捕获用 `usize::MAX`,由前端与 handler 的张数(`MAX_REFERENCE_IMAGES = 10`)/格式校验约束 |
| 参考图按识图记 Vision 日志 | 与 chat 附件语义一致(每轮记录都能看到图);用户可在控制台回看每次生图用了什么参考图 |
| fileId 缓存键沿用 (email, thread_id, content_hash) | thread_id 由首条 user 消息派生,生图请求同 prompt 稳定;同图重绘零重传 |
| `flux-kontext` 的 label 标"图像编辑" | 提示用户该端点的适用场景;实际能力未抓包验证(§7) |
| 每次账号尝试整体重赋 attachments | 上一个账号的 fileId ACL 绑定该账号,重试叠加会让 wire 带着对本账号无效的引用(评审 H1,已修并有回归测试) |
| 上传路径 401 原地续期重试一次 | 对齐 send_chat:过期 token 不烧整个池的轮换(评审 M1,已修) |
| 不支持的媒体类型前置 400 | avif 等在解码时已知,不必等流内选号后才报;错误信息列出可选格式(评审 M2,已修) |

## 5. 验证

| 验证 | 结果 |
| --- | --- |
| `cargo test`(全量,16 个 suite) | 0 failed;新增 4 个 workbench 测试(双图端到端、重试不叠加、坏 URL 400、格式 400),builder 注入断言补 `flux-kontext` |
| `cargo clippy --all-targets` | 零警告 |
| `node --test tests/*.test.cjs`(全部面板) | 22/22;新增 endpoints 同步契约测试 |
| 交叉核对 | `endpointLabels` key 与 `IMAGE_TOOLS` 集合相等已固化为 `tests/imagegen_endpoints.test.cjs` |
| 前端语法 | vm parse 通过 |

评审记录:提交后并行跑 `rust-code-reviewer` + `rust-api-ergonomics-reviewer`
(CLAUDE.md 约定),产出 2 High / 4 Medium / 6 Low;High 与 Medium 全部修复
(`ceaa279`),Low 已修 4 项(契约测试、字面量提取、wire.rs 注释漂移、调用
上下文收敛),其余为观察项。

## 6. 与真实客户端的行为差异(诚实清单)

1. **上传时机**:客户端在用户附加图片时立即上传、fileId 存本地历史(2.15.1
   逆向);网关无状态,每次请求(缓存未命中时)现传。同图多轮在缓存命中时
   等价,首轮多一次上传。
2. **重试语义**:客户端 S3 PUT 失败后换全新 chat_id 重试(抓包 4 轮);网关
   保留派生 thread_id,只换账号重传。fileId 缓存键含 thread_id,换账号重试
   天然各持各的 fileId,与 ACL 绑定一致。
3. **引用 wire 形状**:`{id, type:"file"}` 来自 bundle zod schema,抓包未
   提供实证(见 §2.3)。若上游实际要求 `type:"image"` 或额外字段,改
   `RaycastAttachment::image` 一处即可。
4. **多图**:真客户端抓包每条消息只见单图;4 张为网关自行设的软上限。

## 7. 遗留未知(待真机验证)

| # | 未知 | 验证方法 | 影响 |
| --- | --- | --- | --- |
| 1 | `flux-kontext` 单独钉住时上游是否接受纯文生图请求(Kontext 通常要求参考图) | 工作台选 `flux-kontext` 不带图跑一次;失败即"上游未返回图片"路径 | 现为 fail-open,不会崩;只是该端点可能不可单独用 |
| 2 | `gpt_image`/`nano_banana` 等端点对参考图的接受度与融合效果 | 带图跑一次,看 Vision 日志与请求日志的上游报错 | 若拒图,考虑按端点声明 abilities 过滤上传按钮 |
| 3 | `attachments` wire 形状实证(`type:"file"` vs `"image"`) | 真机带图抓包一次 chat_completions | 形状错会上游 4xx;改一处常量即可 |
| 4 | 上游对多张 attachments 的上限(是否也有 20 回放/更严的请求侧限制) | 带 2/4 张图分别抓包 | 超限报错会直接出现在工作台失败区 |
| 5 | 本机网络下 S3 PUT 长时间挂起的根因(本次抓包的主故障) | 与网关无关,Proxyman 侧观察;网关的上传有 `upstream_timeout` 兜底 | 若真账号同样卡 PUT,生图链路会以超时失败并按账号重试 |

## 8. 排查方法备忘

本次取证的可复用手法(与 [websearch 文档 §8](websearch-references-usage-pollution-2026-12-15.md) 互补):

1. **`.chlz` 解包**:即 zip,PowerShell `Expand-Archive` 直接解;`*-meta.json`
   的 `status`(`RECEIVING_REQUEST_BODY`/`RECEIVED_REQUEST_BODY`)+ `times`
   直接给出卡死位置与耗时;`*-res.dat` 是 SSE 原文(含 `event:` 行)。
2. **消息/附件审计**:对解包目录全局 grep `attachable_sgid`/`signed_id`/
   `raycast-ai-attachments` 即可画出"注册→PUT→引用"的完整链路;chat 请求里
   `attachments` 字段缺席即证明模型从未见到图。
3. **SSE 文本重组**:`*-res.dat` 按 `data:` 行抽 JSON 拼接 `text` 字段,即
   模型完整回复 —— 用于确认"模型看到了什么"。

## 9. 评审补遗(2026-12-17,`ceaa279`)

双评审确认、已修复的缺陷,记录在此防止回退:

- **重试叠加(原 H1)**:账号轮换重试时 `upstream.messages` 上的 attachments
  不重置,上一个账号的 fileId(ACL 绑定旧账号)被带进新账号的请求体。修复 =
  每次尝试整体重赋 `attachments = Some(ids)`;回归测试
  `workbench_retry_after_rotation_replaces_attachments_instead_of_stacking`
  在旧代码上必然失败(429 → 轮换场景,断言每次尝试恰 1 个引用)。
- **预算矛盾(原 H2)**:前端与路由上限不匹配会导致大参考图直接 413。最终与推理路由对齐:移除 `MAX_BODY_BYTES`,工作台路由改为 `DefaultBodyLimit::disable()`、日志捕获用 `usize::MAX`,前端放宽为单张 5MB、最多 10 张(后端 `MAX_REFERENCE_IMAGES = 10` 同步校验)。
- **注册计数断言(原 M1b)**:`/register` mock 原本无计数器,"缓存命中只上传
  一次"的注释形同虚设(注册跑两次断言照样全过)。修复 = fixture 暴露
  `registers: Arc<AtomicUsize>`,测试断言 `== 1`。
